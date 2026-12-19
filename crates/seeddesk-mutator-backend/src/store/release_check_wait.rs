use super::*;
use crate::release_check_wait::{
    DurableReleaseCheckWait, MAX_CHECK_NAME_BYTES, MAX_DETAIL_BYTES, MAX_WAITED_RUNS,
};
use anyhow::Result;

const RELEASE_CHECK_WAIT_SUFFIX: &str = ".release-check-wait-v1";

/// Derived from `MAX_WAITED_RUNS` entries at their maximum bounds, allowing
/// worst-case JSON escaping (6 bytes per escaped character) plus fixed envelope.
const MAX_RELEASE_CHECK_WAIT_BYTES: u64 =
    (MAX_WAITED_RUNS * (6 * (MAX_CHECK_NAME_BYTES + MAX_DETAIL_BYTES) + 512) + 4096) as u64;

impl ValidatedSidecar for DurableReleaseCheckWait {
    const SUFFIX: &'static str = RELEASE_CHECK_WAIT_SUFFIX;
    const MAX_BYTES: u64 = MAX_RELEASE_CHECK_WAIT_BYTES;
    const REMOVE_LABEL: &'static str = "Release Gate wait";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        format!(
            "the Release Gate wait exceeds its {MAX_RELEASE_CHECK_WAIT_BYTES} byte sidecar limit"
        )
    }
}

impl ChatStore {
    pub fn read_release_check_wait(
        &self,
        identity: &str,
    ) -> Result<Option<DurableReleaseCheckWait>> {
        self.read_validated_sidecar(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_release_check_wait(
        &self,
        identity: &str,
        record: &DurableReleaseCheckWait,
    ) -> Result<()> {
        self.publish_release_check_wait(identity, record)
            .require_durable()
    }

    pub(super) fn publish_release_check_wait(
        &self,
        identity: &str,
        record: &DurableReleaseCheckWait,
    ) -> PublicationOutcome {
        self.publish_wait_sidecar(identity, record, WaitKind::ReleaseCheck)
    }

    pub fn clear_release_check_wait(&self, identity: &str) -> Result<()> {
        self.retire_release_check_wait(identity).require_durable()
    }

    pub(super) fn retire_release_check_wait(&self, identity: &str) -> PublicationOutcome {
        self.remove_validated_sidecar_outcome::<DurableReleaseCheckWait>(identity)
            .fence_with(|| {
                #[cfg(any(test, feature = "test-support"))]
                self.inject_wait_fence_for_test(identity, WaitKind::ReleaseCheck, true)?;
                self.ensure_sidecars_durable()
            })
    }

    /// Pending Release Gate waits, so a replacement window restores their
    /// hosts after a restart even without a courtesy restart notice.
    pub fn list_release_check_waits(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(RELEASE_CHECK_WAIT_SUFFIX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landing_wait::WakeOn;
    use crate::release_check_wait::{ObservedRunState, ReleaseCheckWake, WatchedReleaseCheck};
    use crate::tests_prelude::*;

    #[test]
    fn a_release_check_wait_at_every_bound_still_records_its_outcome() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000009";
        let model = AgentModel::DURABLE
            .into_iter()
            .max_by_key(|model| serde_json::to_vec(model).unwrap().len())
            .unwrap();
        let runs: Vec<WatchedReleaseCheck> = (0..MAX_WAITED_RUNS)
            .map(|i| {
                let check = format!("c{:02x}-{}", i, "a".repeat(60));
                WatchedReleaseCheck {
                    run_id: format!("20261216T210000Z-{check}-{i:06x}"),
                    check,
                    check_name: Some("\"".repeat(MAX_CHECK_NAME_BYTES)),
                    commit: "f".repeat(40),
                    state: ObservedRunState::Interrupted,
                    detail: Some("\"".repeat(MAX_DETAIL_BYTES)),
                }
            })
            .collect();
        let wait = DurableReleaseCheckWait {
            id: "b".repeat(32),
            model,
            wake_on: WakeOn::Any,
            trigger_run_id: Some(runs[0].run_id.clone()),
            runs,
            started_unix_ms: u64::MAX - 1,
            ended_unix_ms: Some(u64::MAX),
            woke: Some(ReleaseCheckWake::Settled),
        };
        let bytes = serde_json::to_vec(&wait).unwrap().len() as u64;
        assert!(bytes > MAX_CHAT_SIDECAR_BYTES, "{bytes}");
        assert!(bytes <= MAX_RELEASE_CHECK_WAIT_BYTES, "{bytes}");
        store.write_release_check_wait(identity, &wait).unwrap();
        assert_eq!(store.read_release_check_wait(identity).unwrap(), Some(wait));
        assert_eq!(store.list_release_check_waits().unwrap(), vec![identity]);
        store.clear_release_check_wait(identity).unwrap();
        assert_eq!(store.read_release_check_wait(identity).unwrap(), None);
    }
}

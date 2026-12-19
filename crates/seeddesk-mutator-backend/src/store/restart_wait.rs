use super::*;
use crate::restart_wait::DurableRestartWait;
use anyhow::Result;

/// The sidecar a chat parked until SeedDesk restarts keeps its wait in.
const RESTART_WAIT_SUFFIX: &str = ".restart-wait-v1";

impl ValidatedSidecar for DurableRestartWait {
    const SUFFIX: &'static str = RESTART_WAIT_SUFFIX;
    const REMOVE_LABEL: &'static str = "wait for SeedDesk to restart";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "the wait for SeedDesk to restart exceeds the sidecar limit".to_owned()
    }
}

impl ChatStore {
    pub fn read_restart_wait(&self, identity: &str) -> Result<Option<DurableRestartWait>> {
        self.read_validated_sidecar(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_restart_wait(&self, identity: &str, record: &DurableRestartWait) -> Result<()> {
        self.publish_restart_wait(identity, record)
            .require_durable()
    }

    pub(super) fn publish_restart_wait(
        &self,
        identity: &str,
        record: &DurableRestartWait,
    ) -> PublicationOutcome {
        self.publish_wait_sidecar(identity, record, WaitKind::Restart)
    }

    pub fn clear_restart_wait(&self, identity: &str) -> Result<()> {
        self.retire_restart_wait(identity).require_durable()
    }

    pub(super) fn retire_restart_wait(&self, identity: &str) -> PublicationOutcome {
        self.remove_validated_sidecar_outcome::<DurableRestartWait>(identity)
            .fence_with(|| self.ensure_sidecars_durable())
    }

    /// Pending waits, so a replacement window takes their hosts up even
    /// after an unplanned session restart with no courtesy restart notice.
    pub fn list_restart_waits(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(RESTART_WAIT_SUFFIX)
    }
}

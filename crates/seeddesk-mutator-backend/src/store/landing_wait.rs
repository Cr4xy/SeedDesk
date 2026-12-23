use super::*;
use crate::landing_wait::DurableLandingWait;
use anyhow::Result;

const LANDING_WAIT_SUFFIX: &str = ".landing-wait-v1";

/// Every child report one wake may hand over at its longest, with its chat and tag, beside the
/// wait's other fields.
const MAX_LANDING_WAIT_BYTES: u64 = (crate::children_wait::MAX_CHILD_CHANGES_PER_WAKE
    * (crate::MAX_CHILD_REPORT_RECORD_BYTES + 128)) as u64
    + MAX_CHAT_SIDECAR_BYTES;

impl ChatStore {
    fn landed_submission_path(
        &self,
        identity: &str,
        submission: &crate::landing_wait::Submission,
    ) -> Result<std::path::PathBuf> {
        use sha2::{Digest, Sha256};
        crate::validate_chat_identity(identity)?;
        let mut normalized = submission.clone();
        normalized
            .repositories
            .sort_by(|left, right| left.name.cmp(&right.name));
        let digest = seeddesk_core::digest::hex(Sha256::digest(serde_json::to_vec(&normalized)?));
        Ok(self
            .directory
            .join(format!("{identity}.landed-submission-v1-{digest}")))
    }

    /// Retain each exact landing after the manager archives its proposal.
    /// Separate source keys let delayed writes from another window coexist.
    pub fn read_landed_submission(
        &self,
        identity: &str,
        submission: &crate::landing_wait::Submission,
    ) -> Result<Option<crate::landing_wait::ManagerLandingRecord>> {
        crate::validate_chat_identity(identity)?;
        let record: Option<crate::landing_wait::ManagerLandingRecord> =
            self.read_sidecar(&self.landed_submission_path(identity, submission)?)?;
        if let Some(record) = &record {
            record.validate()?;
            anyhow::ensure!(
                record.chat == identity
                    && record.submission.as_ref() == Some(submission)
                    && record.landed_oid.is_some()
                    && !record.pending
                    && record.stopped.is_none(),
                "a retained submission is one exact completed landing"
            );
        }
        Ok(record)
    }

    pub fn write_landed_submission(
        &self,
        record: &crate::landing_wait::ManagerLandingRecord,
    ) -> Result<()> {
        record.validate()?;
        anyhow::ensure!(
            record.submission.is_some()
                && record.landed_oid.is_some()
                && !record.pending
                && record.stopped.is_none(),
            "a retained submission is one exact completed landing"
        );
        let submission = record.submission.as_ref().unwrap();
        let _lifecycle = self.claim_retained_chat_write(
            &record.chat,
            seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceMergeMarker,
        )?;
        if self
            .read_landed_submission(&record.chat, submission)?
            .is_some()
        {
            return self.ensure_sidecars_durable();
        }
        let bytes = serde_json::to_vec(record)?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "the retained submission exceeds the sidecar limit"
        );
        self.replace_sidecar(
            &self.landed_submission_path(&record.chat, submission)?,
            &bytes,
        )
    }
}

impl ValidatedSidecar for DurableLandingWait {
    const SUFFIX: &'static str = LANDING_WAIT_SUFFIX;
    const MAX_BYTES: u64 = MAX_LANDING_WAIT_BYTES;
    const REMOVE_LABEL: &'static str = "wait for other chats to land";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "the wait for other chats to land exceeds the sidecar limit".to_owned()
    }
}

impl ChatStore {
    pub fn read_landing_wait(&self, identity: &str) -> Result<Option<DurableLandingWait>> {
        self.read_validated_sidecar(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_landing_wait(&self, identity: &str, record: &DurableLandingWait) -> Result<()> {
        self.publish_landing_wait(identity, record)
            .require_durable()
    }

    pub(super) fn publish_landing_wait(
        &self,
        identity: &str,
        record: &DurableLandingWait,
    ) -> PublicationOutcome {
        self.publish_wait_sidecar(identity, record, WaitKind::Landing)
    }

    /// Chats parked until other chats land. A wait is followed only by a
    /// running host, so a window starting over the store takes each of them
    /// up again, whether or not a restart notice was written for it.
    pub fn list_landing_waits(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(LANDING_WAIT_SUFFIX)
    }

    pub fn clear_landing_wait(&self, identity: &str) -> Result<()> {
        self.retire_landing_wait(identity).require_durable()
    }

    pub(super) fn retire_landing_wait(&self, identity: &str) -> PublicationOutcome {
        self.remove_validated_sidecar_outcome::<DurableLandingWait>(identity)
            .fence_with(|| {
                #[cfg(any(test, feature = "test-support"))]
                self.inject_wait_fence_for_test(identity, WaitKind::Landing, true)?;
                self.ensure_sidecars_durable()
            })
    }
}

//! Per-document recovery failures and document-bound retries; each failure is queued once and
//! shared between `RecoveryNotice` and `Flow::take_notice`. A taken notice is not revoked by a
//! later success; `Flow::recovery_retry_is_current` checks if its retry still applies.

use std::path::PathBuf;
use std::sync::Arc;

use super::recovery::CopyFailure;
use super::Flow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryFailure {
    /// The copy of the unsaved work could not be written; the previous copy
    /// stays.
    Write,
    Encode,
    /// Copies an earlier window left could not be looked for.
    Scan,
    /// A copy an earlier window left could not be read. It is kept.
    Load,
}

#[derive(Clone, Debug)]
pub struct RecoveryNotice {
    pub failure: RecoveryFailure,
    /// The complete sentence, as [`Flow::take_notice`] returns it.
    pub reason: String,
    pub retry: RecoveryRetry,
}

/// A retry of one failed piece of recovery work, for the document that had
/// it. Replacing the document — New, Open, a recovered copy — ends it.
#[derive(Clone, Debug)]
pub struct RecoveryRetry {
    owner: Arc<()>,
    epoch: u64,
    again: Again,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Again {
    /// Make a fresh copy of the document as it stands now.
    Copy,
    Discover(Option<PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum RetryRecovery {
    /// Hand over a fresh copy of the document now
    /// ([`Flow::keep_copy_checked`]); the failed bytes are never written again.
    CaptureNow,
    /// Looking for copies, and reading them, started again. What it finds is
    /// offered, or fails as a new notice.
    Resubmitted,
    /// Nothing: the document was replaced, the copy has since been written
    /// or cleared, or a look is already under way.
    Stale,
}

impl<T: Clone> Flow<T> {
    /// Call `wake` from the thread that writes copies of unsaved work after each one it wrote or
    /// could not write, for a window loop that sleeps until there is something to hear of:
    /// [`Flow::take_recovery_notice`] then has any failure.
    pub fn wake_recovery_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.autosave.wake_with(wake);
    }

    /// The oldest recovery failure not yet taken, typed, with its retry.
    /// Shares its queue with [`Flow::take_notice`]: each failure is returned
    /// by one of the two, once.
    pub fn take_recovery_notice(&mut self) -> Option<RecoveryNotice> {
        while let Some((failure, reason)) = self.autosave.take_failure() {
            let failure = match failure {
                CopyFailure::Write => RecoveryFailure::Write,
                CopyFailure::Encode => RecoveryFailure::Encode,
            };
            self.recovery_trouble(failure, reason);
        }
        self.notices.pop_front()
    }

    /// Whether `retry` would still do something: its document is still this
    /// one, and the work it retries still stands failed.
    #[must_use]
    pub fn recovery_retry_is_current(&self, retry: &RecoveryRetry) -> bool {
        if !Arc::ptr_eq(&self.owner, &retry.owner) || retry.epoch != self.epoch {
            return false;
        }
        match &retry.again {
            Again::Copy => self.autosave.failing(),
            Again::Discover(directory) => {
                directory.is_some()
                    && self.scanning.is_none()
                    && self.loading_recovery.is_none()
                    && self.deferred_recovery.is_none()
                    && self.recovering.is_none()
                    && !self.standing()
            }
        }
    }

    /// Retry `retry`: copy retries capture afresh and report outcomes even within a failing episode
    /// without altering storage backoff. Rescans check the same directory, offer found copies over
    /// the document, and leave unreadable copies in place.
    pub fn retry_recovery(&mut self, retry: &RecoveryRetry) -> RetryRecovery {
        if !self.recovery_retry_is_current(retry) {
            return RetryRecovery::Stale;
        }
        match &retry.again {
            Again::Copy => {
                self.autosave.retry_now();
                RetryRecovery::CaptureNow
            }
            Again::Discover(directory) => {
                let directory = directory
                    .clone()
                    .expect("a current retry has its directory");
                self.discovery_explicit = true;
                self.look_in(&directory);
                RetryRecovery::Resubmitted
            }
        }
    }

    pub(super) fn recovery_trouble(&mut self, failure: RecoveryFailure, reason: String) {
        let again = match failure {
            RecoveryFailure::Write | RecoveryFailure::Encode => Again::Copy,
            RecoveryFailure::Scan | RecoveryFailure::Load => {
                Again::Discover(self.discovery.clone())
            }
        };
        self.notices.push_back(RecoveryNotice {
            failure,
            reason,
            retry: RecoveryRetry {
                owner: Arc::clone(&self.owner),
                epoch: self.epoch,
                again,
            },
        });
    }
}

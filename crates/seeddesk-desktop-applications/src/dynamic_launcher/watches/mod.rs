//! Retained service subscriptions after trusted admission (constructors check shape only; caller
//! must verify helper proof, exact image/source/recipe, and live subject).
//! Broker RequestClosed revokes only and never grants authority; public Prepare responses do not
//! end these internal subscriptions.

use super::authority::{AuthenticatedCaller, ProcessBirth, RuntimeOwner};
use serde::{Deserialize, Serialize};
use std::fmt;

// Four retained registrations leave room in the separate generic relay budget
// for actual operations. This is generation policy, not a per-helper session cap.
pub const GENERATION_WATCHES: usize = 4;
pub const OWNER_WATCHES: usize = 2;
pub const ADMISSION_GRACE_MS: u64 = 30_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerWatch {
    pub request: u64,
    pub caller: AuthenticatedCaller,
    pub helper: ProcessBirth,
    admitted_at_ms: u64,
    grace_deadline_ms: u64,
    seen_operation: bool,
}

impl OwnerWatch {
    pub fn has_seen_operation(&self) -> bool {
        self.seen_operation
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchRegistry {
    version: u32,
    clock_epoch: String,
    last_now_ms: u64,
    watches: Vec<OwnerWatch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidFacts,
    Duplicate,
    OwnerCapacity,
    GenerationCapacity,
    Missing,
    SourceChanged,
    WrongHelper,
    ClockMovedBackwards,
    DeadlineOverflow,
    IncompatibleSnapshot,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Failure {}

fn caller_shape(caller: &AuthenticatedCaller) -> bool {
    AuthenticatedCaller::new(caller.runtime.clone(), caller.source.clone()).is_ok()
}

impl WatchRegistry {
    pub fn new(clock_epoch: String) -> Result<Self, Failure> {
        if clock_epoch.is_empty()
            || clock_epoch.len() > 128
            || !clock_epoch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Failure::InvalidFacts);
        }
        Ok(Self {
            version: 1,
            clock_epoch,
            last_now_ms: 0,
            watches: Vec::new(),
        })
    }

    fn advance(&mut self, now_ms: u64) -> Result<(), Failure> {
        if now_ms < self.last_now_ms {
            return Err(Failure::ClockMovedBackwards);
        }
        self.last_now_ms = now_ms;
        Ok(())
    }

    /// Called only after fresh trusted admission. Send OwnerWatching as an
    /// event on request; do not answer/close the internal broker registration.
    pub fn admit(
        &mut self,
        now_ms: u64,
        request: u64,
        caller: AuthenticatedCaller,
        helper: ProcessBirth,
    ) -> Result<(), Failure> {
        if request == 0 || helper.pid == 0 || helper.start_ticks == 0 || !caller_shape(&caller) {
            return Err(Failure::InvalidFacts);
        }
        let grace_deadline_ms = now_ms
            .checked_add(ADMISSION_GRACE_MS)
            .ok_or(Failure::DeadlineOverflow)?;
        self.advance(now_ms)?;
        if self
            .watches
            .iter()
            .any(|w| w.request == request || w.caller.runtime == caller.runtime)
        {
            return Err(Failure::Duplicate);
        }
        if self
            .watches
            .iter()
            .filter(|w| w.caller.runtime.owner == caller.runtime.owner)
            .count()
            >= OWNER_WATCHES
        {
            return Err(Failure::OwnerCapacity);
        }
        if self.watches.len() >= GENERATION_WATCHES {
            return Err(Failure::GenerationCapacity);
        }
        self.watches.push(OwnerWatch {
            request,
            caller,
            helper,
            admitted_at_ms: now_ms,
            grace_deadline_ms,
            seen_operation: false,
        });
        Ok(())
    }

    /// Every operation supplies fresh admitted facts. A reused sender or a new
    /// helper cannot adopt an older watch, source binding or local approval.
    pub fn operation(
        &mut self,
        now_ms: u64,
        caller: &AuthenticatedCaller,
        helper: ProcessBirth,
    ) -> Result<u64, Failure> {
        self.advance(now_ms)?;
        let watch = self
            .watches
            .iter_mut()
            .find(|w| w.caller.runtime == caller.runtime)
            .ok_or(Failure::Missing)?;
        if watch.helper != helper {
            return Err(Failure::WrongHelper);
        }
        if watch.caller.source != caller.source {
            return Err(Failure::SourceChanged);
        }
        if !watch.seen_operation && now_ms >= watch.grace_deadline_ms {
            return Err(Failure::Missing);
        }
        watch.seen_operation = true;
        Ok(watch.request)
    }

    /// The caller sends Released then closes each returned registration. No
    /// empty watch is released in the gap between its readiness event and its
    /// first operation. Tokens keep their own absolute issuance deadlines.
    pub fn settle_idle(
        &mut self,
        now_ms: u64,
        mut has_work: impl FnMut(&RuntimeOwner) -> bool,
    ) -> Result<Vec<OwnerWatch>, Failure> {
        self.advance(now_ms)?;
        Ok(self.take_if(|watch| {
            !has_work(&watch.caller.runtime)
                && (watch.seen_operation || now_ms >= watch.grace_deadline_ms)
        }))
    }

    /// Kernel-owned closure is revoke-only. The integration retires matching
    /// transient authority/transfers/jobs and keeps committed launchers intact.
    pub fn closed(&mut self, request: u64) -> Option<OwnerWatch> {
        let index = self
            .watches
            .iter()
            .position(|watch| watch.request == request)?;
        Some(self.watches.remove(index))
    }

    #[cfg(test)]
    pub fn reconcile(
        &mut self,
        mut is_current: impl FnMut(&OwnerWatch) -> bool,
    ) -> Vec<OwnerWatch> {
        self.take_if(|watch| !is_current(watch))
    }

    fn take_if(&mut self, mut remove: impl FnMut(&OwnerWatch) -> bool) -> Vec<OwnerWatch> {
        let mut retired = Vec::new();
        self.watches.retain(|watch| {
            if remove(watch) {
                retired.push(watch.clone());
                false
            } else {
                true
            }
        });
        retired
    }

    pub fn watches(&self) -> &[OwnerWatch] {
        &self.watches
    }

    pub fn admission_deadline(&self) -> Option<u64> {
        self.watches
            .iter()
            .filter(|watch| !watch.seen_operation)
            .map(|watch| watch.grace_deadline_ms)
            .min()
    }

    /// Restore only with actual retained broker registration and current image
    /// validators. Matching strings in this snapshot supply neither proof.
    pub fn restore(
        mut snapshot: Self,
        now_ms: u64,
        clock_epoch: &str,
        mut is_current: impl FnMut(&OwnerWatch) -> bool,
    ) -> Result<(Self, Vec<OwnerWatch>), Failure> {
        let expected = Self::new(clock_epoch.to_owned())?;
        if snapshot.version != expected.version
            || snapshot.clock_epoch != expected.clock_epoch
            || snapshot.last_now_ms > now_ms
            || snapshot.watches.len() > GENERATION_WATCHES
        {
            return Err(Failure::IncompatibleSnapshot);
        }
        let mut requests = std::collections::BTreeSet::new();
        for watch in &snapshot.watches {
            if watch.request == 0
                || !requests.insert(watch.request)
                || !caller_shape(&watch.caller)
                || watch.helper.pid == 0
                || watch.helper.start_ticks == 0
                || watch.admitted_at_ms > snapshot.last_now_ms
                || watch.admitted_at_ms.checked_add(ADMISSION_GRACE_MS)
                    != Some(watch.grace_deadline_ms)
                || snapshot
                    .watches
                    .iter()
                    .filter(|other| other.caller.runtime == watch.caller.runtime)
                    .count()
                    != 1
                || snapshot
                    .watches
                    .iter()
                    .filter(|other| other.caller.runtime.owner == watch.caller.runtime.owner)
                    .count()
                    > OWNER_WATCHES
            {
                return Err(Failure::IncompatibleSnapshot);
            }
        }
        let retired = snapshot.take_if(|watch| !is_current(watch));
        snapshot.last_now_ms = now_ms;
        // Queue these closures only after the candidate is actually accepted.
        // A rejected restore must leave predecessor registrations untouched.
        Ok((snapshot, retired))
    }
}

impl fmt::Debug for OwnerWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OwnerWatch(<redacted>)")
    }
}
impl fmt::Debug for WatchRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WatchRegistry(<redacted>)")
    }
}

#[cfg(test)]
mod tests;

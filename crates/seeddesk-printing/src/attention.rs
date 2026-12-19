//! Pure post-acceptance tracking. The session owns scheduling and notification
//! policy; this model starts no worker, timer, network call or disk write.
use crate::{Error, Job, StateBase, StatePresentation, StateReason};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct JobIdentity {
    pub destination: String,
    pub id: u32,
}
impl From<&Job> for JobIdentity {
    fn from(job: &Job) -> Self {
        Self {
            destination: job.destination.clone(),
            id: job.id,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobAttention {
    pub identity: JobIdentity,
    pub name: String,
    pub state: StatePresentation,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retirement {
    Completed,
    Cancelled,
    Failed,
    Gone,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttentionUpdate {
    pub attention: Option<JobAttention>,
    pub retired: Option<Retirement>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    try_from = "Vec<(JobIdentity, Option<StatePresentation>)>",
    into = "Vec<(JobIdentity, Option<StatePresentation>)>"
)]
pub struct AttentionTracker {
    jobs: BTreeMap<JobIdentity, Option<StatePresentation>>,
}
// JSON object keys cannot carry an exact compound identity. The reload form
// is a sequence, validated through the same admission as a live registration.
impl TryFrom<Vec<(JobIdentity, Option<StatePresentation>)>> for AttentionTracker {
    type Error = Error;

    fn try_from(entries: Vec<(JobIdentity, Option<StatePresentation>)>) -> Result<Self, Error> {
        let mut tracker = Self::default();
        for (identity, previous) in entries {
            tracker.track(identity.clone())?;
            if previous.is_some_and(|state| state.base == StateBase::Unavailable) {
                return Err(Error::Invalid);
            }
            tracker.jobs.insert(identity, previous);
        }
        Ok(tracker)
    }
}
impl From<AttentionTracker> for Vec<(JobIdentity, Option<StatePresentation>)> {
    fn from(tracker: AttentionTracker) -> Self {
        tracker.jobs.into_iter().collect()
    }
}
impl AttentionTracker {
    /// Register only IDs returned by an accepted own-job submission or an own
    /// current-jobs read. A title is never a registration or lookup authority.
    pub fn track(&mut self, identity: JobIdentity) -> Result<(), Error> {
        if !crate::valid_name(&identity.destination)
            || identity.id == 0
            || identity.id > i32::MAX as u32
        {
            return Err(Error::Invalid);
        }
        self.jobs.entry(identity).or_default();
        Ok(())
    }
    /// Admit an exact own-current job returned by the provider. The provider
    /// owns authentication; an inactive/history record cannot grow the ledger.
    pub fn track_current(&mut self, job: &Job) -> Result<(), Error> {
        if !job.active
            || !job.state_presentation.is_some_and(|state| {
                matches!(
                    state.base,
                    StateBase::Queued | StateBase::Held | StateBase::Printing | StateBase::Stopped
                )
            })
        {
            return Err(Error::Gone);
        }
        self.track(JobIdentity::from(job))
    }

    /// Resume a finite polling batch without copying or walking the earlier
    /// ledger prefix. A missing cursor identity still orders the next batch.
    pub fn pending_after<'a>(
        &'a self,
        after: Option<&'a JobIdentity>,
    ) -> impl Iterator<Item = &'a JobIdentity> {
        use std::ops::Bound::{Excluded, Unbounded};
        self.jobs
            .range((after.map_or(Unbounded, Excluded), Unbounded))
            .map(|(identity, _)| identity)
    }

    pub fn pending(&self) -> impl Iterator<Item = &JobIdentity> {
        self.jobs.keys()
    }
    pub fn contains(&self, identity: &JobIdentity) -> bool {
        self.jobs.contains_key(identity)
    }
    pub fn is_idle(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Queue reasons can explain why a still-queued job cannot progress. The
    /// caller reuses its current printer read; this adds no provider request.
    pub fn observe_with_printer(
        &mut self,
        identity: &JobIdentity,
        result: Result<Job, Error>,
        printer: Option<&crate::Printer>,
    ) -> Result<AttentionUpdate, Error> {
        let result = result.map(|mut job| {
            if job.active {
                if let (Some(state), Some(queue)) = (
                    &mut job.state_presentation,
                    printer
                        .filter(|p| p.name == job.destination)
                        .and_then(|p| p.state_presentation),
                ) {
                    if state.reason.is_none() {
                        state.reason = queue.reason.or_else(|| {
                            (queue.base == StateBase::QueueStopped).then_some(StateReason::Resume)
                        });
                    }
                }
            }
            job
        });
        self.observe(identity, result)
    }

    /// The caller queries the exact ID. A provider outage remains Err and
    /// retains tracking; it never manufactures a job failure or retires it.
    pub fn observe(
        &mut self,
        identity: &JobIdentity,
        result: Result<Job, Error>,
    ) -> Result<AttentionUpdate, Error> {
        if !self.jobs.contains_key(identity) {
            return Ok(AttentionUpdate::default());
        }
        let job = match result {
            Ok(job) => job,
            Err(Error::Gone) => {
                self.jobs.remove(identity);
                return Ok(AttentionUpdate {
                    retired: Some(Retirement::Gone),
                    ..AttentionUpdate::default()
                });
            }
            Err(error) => return Err(error),
        };
        if JobIdentity::from(&job) != *identity {
            return Err(Error::Invalid);
        }
        let Some(state) = job.state_presentation else {
            return Err(Error::Invalid);
        };
        if state.base == StateBase::Unavailable {
            return Err(Error::Invalid);
        }
        let terminal = match state.base {
            StateBase::Completed => Some(Retirement::Completed),
            StateBase::Cancelled => Some(Retirement::Cancelled),
            StateBase::Failed => Some(Retirement::Failed),
            _ => None,
        };
        let needs_attention = matches!(state.base, StateBase::Failed | StateBase::Stopped)
            || (job.active
                && matches!(
                    state.reason,
                    Some(
                        StateReason::Offline
                            | StateReason::Authentication
                            | StateReason::PaperEmpty
                            | StateReason::PaperJam
                            | StateReason::SupplyEmpty
                            | StateReason::Unsupported
                            | StateReason::Resume
                    )
                ));
        let previous = self.jobs.get_mut(identity).expect("registered job");
        let attention = (needs_attention && *previous != Some(state)).then(|| JobAttention {
            identity: identity.clone(),
            name: job.name,
            state,
        });
        *previous = Some(state);
        if terminal.is_some() {
            self.jobs.remove(identity);
        }
        Ok(AttentionUpdate {
            attention,
            retired: terminal,
        })
    }
}

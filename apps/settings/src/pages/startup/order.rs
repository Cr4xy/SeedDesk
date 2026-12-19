//! Startup row order is persisted off the window thread, one operation at a time, coalescing
//! intermediate reorders while busy so only first and newest write.
//! Revisions prevent stale saves or late initial reads from clobbering newer edits; across windows,
//! last write wins.

use crate::service_locale::DeferredText;
use seeddesk_app_storage::saved::{Document, Format, OperationTask, Saved};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// The order of the rows in Settings; startup eligibility and launch policy
/// remain the desktop service's decisions.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct DisplayOrder {
    pub(super) ids: Vec<String>,
}
impl Saved for DisplayOrder {
    const FORMAT: Format = Format::versioned("schema", 1, 256 * 1024);
    fn settled(self) -> Result<Self, String> {
        if self
            .ids
            .iter()
            .enumerate()
            .any(|(i, id)| self.ids[..i].contains(id))
        {
            return Err("A startup row is listed twice".into());
        }
        Ok(self)
    }
}

/// The first wait before writing again while another writer holds the order,
/// doubled for each further refusal up to [`RETRY_MOST`].
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MOST: Duration = Duration::from_secs(8);

pub(super) enum Job {
    Load(Document<DisplayOrder>),
    Save(Document<DisplayOrder>, Vec<String>),
}

#[derive(Debug)]
pub(super) enum Reply {
    Loaded(Result<Vec<String>, String>),
    /// Whether the order was written; `false` when another writer held it.
    Saved(Result<bool, String>),
}

impl Job {
    /// Make the operation. Runs on the worker, never on the window's thread.
    pub(super) fn run(self) -> Reply {
        match self {
            Self::Load(document) => Reply::Loaded(
                document
                    .load_or_default()
                    .map(|order| order.ids)
                    .map_err(|error| error.to_string()),
            ),
            Self::Save(document, ids) => Reply::Saved(
                document
                    .try_save(&DisplayOrder { ids })
                    .map(|written| written.is_some())
                    .map_err(|error| error.to_string()),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Load,
    Save(u64),
}

#[derive(Clone, Debug)]
struct Failure {
    reason: DeferredText,
    /// Another writer held the order; it is tried again by itself.
    busy: bool,
    revision: u64,
}

#[derive(Default)]
pub(super) struct Polled {
    pub(super) changed: bool,
    /// The order read from storage replaced the one on show.
    pub(super) reordered: bool,
    pub(super) unreadable: Option<String>,
}

#[cfg(test)]
pub(super) type Held = (Job, std::sync::mpsc::Sender<Result<Reply, String>>);

pub(super) struct OrderLane {
    document: Option<Document<DisplayOrder>>,
    pub(super) ids: Vec<String>,
    revision: u64,
    saved: u64,
    active: Option<(Doing, OperationTask<Reply>)>,
    failure: Option<Failure>,
    retry_at: Option<Instant>,
    busy_tries: u32,
    #[cfg(test)]
    pub(super) held: Option<Vec<Held>>,
}

impl OrderLane {
    pub(super) fn new(document: Option<Document<DisplayOrder>>) -> Self {
        Self {
            document,
            ids: Vec::new(),
            revision: 0,
            saved: 0,
            active: None,
            failure: None,
            retry_at: None,
            busy_tries: 0,
            #[cfg(test)]
            held: None,
        }
    }

    #[cfg(test)]
    pub(super) fn held(document: Option<Document<DisplayOrder>>) -> Self {
        Self {
            held: Some(Vec::new()),
            ..Self::new(document)
        }
    }

    fn start(&mut self, doing: Doing, job: Job) -> Result<(), String> {
        #[cfg(test)]
        if let Some(held) = &mut self.held {
            let (send, receive) = std::sync::mpsc::channel();
            held.push((job, send));
            self.active = Some((doing, OperationTask::from_receiver(receive)));
            return Ok(());
        }
        let task = OperationTask::start(move || Ok(job.run()), crate::wake::ring)?;
        self.active = Some((doing, task));
        Ok(())
    }

    /// Start reading the stored order. The page shows the desktop's own
    /// order until it arrives.
    pub(super) fn load(&mut self) -> Result<(), String> {
        match self.document.clone() {
            Some(document) if self.active.is_none() => self.start(Doing::Load, Job::Load(document)),
            _ => Ok(()),
        }
    }

    pub(super) fn reordered(&mut self, ids: Vec<String>, now: Instant) {
        self.ids = ids;
        self.revision += 1;
        self.retry_at = None;
        self.busy_tries = 0;
        self.pump(now);
    }

    pub(super) fn retry(&mut self, now: Instant) {
        if self.revision <= self.saved {
            return;
        }
        if self
            .failure
            .as_ref()
            .is_some_and(|f| !f.busy && f.revision == self.revision)
        {
            self.failure = None;
        }
        self.retry_at = None;
        self.pump(now);
    }

    /// Stop trying to write the order on show. Nothing already written is undone.
    pub(super) fn discard(&mut self) {
        self.saved = self.revision;
        self.failure = None;
        self.retry_at = None;
    }

    fn set_failure(&mut self, revision: u64, busy: bool, reason: DeferredText) {
        self.failure = Some(Failure {
            reason,
            busy,
            revision,
        });
    }

    fn pump(&mut self, now: Instant) {
        if self.active.is_some() || self.revision <= self.saved {
            return;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        // A failed write waits for Retry or a newer reorder, never loops.
        if self
            .failure
            .as_ref()
            .is_some_and(|f| !f.busy && f.revision == self.revision)
        {
            return;
        }
        self.retry_at = None;
        let revision = self.revision;
        let Some(document) = self.document.clone() else {
            self.set_failure(
                revision,
                false,
                crate::service_locale::deferred(
                    "There is no folder available for saving the startup row order.",
                    &[],
                ),
            );
            return;
        };
        if let Err(error) = self.start(Doing::Save(revision), Job::Save(document, self.ids.clone()))
        {
            self.set_failure(revision, false, error.into());
        }
    }

    pub(super) fn poll(&mut self, now: Instant) -> Polled {
        let mut polled = Polled::default();
        let Some(result) = self.active.as_ref().and_then(|(_, task)| task.poll()) else {
            if self.active.is_none() && self.retry_at.is_some_and(|at| now >= at) {
                self.pump(now);
                polled.changed = true;
            }
            return polled;
        };
        let (doing, _) = self.active.take().expect("the finished operation");
        polled.changed = true;
        match (doing, result) {
            (Doing::Load, Ok(Reply::Loaded(Ok(ids)))) => {
                // A reorder made while reading is newer than what was read.
                if self.revision == 0 && ids != self.ids {
                    self.ids = ids;
                    polled.reordered = true;
                }
            }
            (Doing::Load, Ok(Reply::Loaded(Err(error))) | Err(error)) => {
                polled.unreadable = Some(error);
            }
            (Doing::Save(revision), Ok(Reply::Saved(Ok(true)))) => {
                self.saved = self.saved.max(revision);
                self.busy_tries = 0;
                if self
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.revision <= revision)
                {
                    self.failure = None;
                }
            }
            (Doing::Save(revision), Ok(Reply::Saved(Ok(false)))) => {
                let wait = RETRY_FIRST
                    .saturating_mul(1 << self.busy_tries.min(4))
                    .min(RETRY_MOST);
                self.busy_tries += 1;
                self.retry_at = Some(now + wait);
                self.set_failure(
                    revision,
                    true,
                    crate::service_locale::deferred(
                        "Another window is saving the startup row order.",
                        &[],
                    ),
                );
            }
            (Doing::Save(revision), Ok(Reply::Saved(Err(error))) | Err(error)) => {
                self.set_failure(revision, false, error.into());
            }
            (Doing::Load, Ok(Reply::Saved(_))) | (Doing::Save(_), Ok(Reply::Loaded(_))) => {
                unreachable!("each operation answers its own kind")
            }
        }
        self.pump(now);
        polled
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.retry_at.filter(|_| self.active.is_none())
    }

    pub(super) fn failure(&self) -> Option<&DeferredText> {
        self.failure.as_ref().map(|f| &f.reason)
    }

    pub(super) fn writing(&self) -> bool {
        matches!(self.active, Some((Doing::Save(_), _)))
    }

    /// The order on show is being written, or will be by itself.
    pub(super) fn saving(&self) -> bool {
        self.writing() || (self.revision > self.saved && !self.unsaved())
    }

    /// The order on show could not be written and waits for Retry.
    pub(super) fn unsaved(&self) -> bool {
        self.revision > self.saved
            && self
                .failure
                .as_ref()
                .is_some_and(|f| !f.busy && f.revision == self.revision)
            && !self.writing()
    }
}

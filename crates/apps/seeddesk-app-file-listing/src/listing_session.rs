//! Workers append post-read entries and folder sizes in arrival order; model jobs apply deltas
//! after their revision. Queues are cumulative so cancelled/replaced jobs lose nothing, while the
//! window holds only this session, atomic revisions, and one outstanding notification.

use super::{Bits, Entry, Fact, Handle};
use std::{
    fmt, io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputRevision {
    pub entries: u64,
    pub measurements: u64,
    pub progress: u64,
    pub failed: bool,
}

#[derive(Clone)]
pub struct FactsSession(Arc<State>);

#[derive(Default)]
struct Queues {
    /// Newer observations of rows, by path; a later one wins.
    entries: Vec<Entry>,
    /// Finished folder measurements, by row; each row finishes once. A
    /// remembered total for a row comes before its own.
    measurements: Vec<(u64, Fact)>,
    completed: Option<Bits>,
    /// The one walk still running, which the next one replaces.
    progress: Option<(u64, Fact)>,
}

struct State {
    count: u64,
    queues: Mutex<Queues>,
    entries: AtomicU64,
    measurements: AtomicU64,
    progress: AtomicU64,
    failure: Mutex<Option<String>>,
    failed: AtomicBool,
    notified: AtomicBool,
    closed: AtomicBool,
}

impl Drop for State {
    fn drop(&mut self) {
        let queues = std::mem::take(
            self.queues
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        crate::owned_work::retire(queues);
    }
}

impl PartialEq for FactsSession {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for FactsSession {}
impl fmt::Debug for FactsSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DirectoryFacts")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}

impl FactsSession {
    pub fn new(count: u64) -> Self {
        Self(Arc::new(State {
            count,
            queues: Mutex::default(),
            entries: AtomicU64::new(0),
            measurements: AtomicU64::new(0),
            progress: AtomicU64::new(0),
            failure: Mutex::new(None),
            failed: AtomicBool::new(false),
            notified: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }))
    }
    /// Atomic only: safe to compare against the installed window on paint.
    pub fn revision(&self) -> InputRevision {
        InputRevision {
            entries: self.0.entries.load(Ordering::Acquire),
            measurements: self.0.measurements.load(Ordering::Acquire),
            progress: self.0.progress.load(Ordering::Acquire),
            failed: self.0.failed.load(Ordering::Acquire),
        }
    }
    pub fn closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }
    /// Explicit generation cancellation, without waiting for any producer.
    pub fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
    }
    /// Acknowledge exactly the published revisions; rearm one wake if a newer
    /// observation arrived while that window was prepared or held under a press.
    pub fn acknowledge(&self, revision: InputRevision) -> bool {
        self.0.notified.store(false, Ordering::Release);
        !self.closed() && self.revision() != revision && self.wake()
    }
    pub fn fail(&self, error: io::Error) {
        let _: io::Result<()> = self.remember_failure(Err(error));
    }
    pub fn wake(&self) -> bool {
        !self.0.notified.swap(true, Ordering::AcqRel)
    }
    fn queues(&self) -> io::Result<MutexGuard<'_, Queues>> {
        self.0
            .queues
            .lock()
            .map_err(|_| io::Error::other("Folder observations are unavailable"))
    }
    fn check(&self) -> io::Result<()> {
        if self.closed() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Folder observations cancelled",
            ));
        }
        if self.revision().failed {
            return Err(io::Error::other(
                self.0
                    .failure
                    .lock()
                    .map_err(|_| io::Error::other("Folder observations are unavailable"))?
                    .clone()
                    .unwrap_or_else(|| {
                        "Folder observations could not be stored. Refresh to try again.".into()
                    }),
            ));
        }
        Ok(())
    }
    fn remember_failure<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if let Err(error) = &result {
            if !self.closed() {
                if let Ok(mut failure) = self.0.failure.lock() {
                    if failure.is_none() {
                        *failure = Some(error.to_string());
                    }
                }
                self.0.failed.store(true, Ordering::Release);
            }
        }
        result
    }
    fn row(&self, row: u64) -> io::Result<u32> {
        u32::try_from(row)
            .ok()
            .filter(|_| row < self.0.count)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Folder measurement belongs to an earlier listing",
                )
            })
    }
    /// Worker only. A completed row prevents duplicate walks even while the
    /// main listing worker or its result receipt is stalled.
    pub fn completed(&self, row: u64) -> io::Result<bool> {
        self.check()?;
        let row = self.row(row)?;
        Ok(self
            .queues()?
            .completed
            .as_ref()
            .is_some_and(|completed| completed.contains(row)))
    }
    pub fn record_measurement(&self, row: u64, value: &crate::sizes::Measured) -> io::Result<bool> {
        self.check()?;
        let result = (|| {
            let id = self.row(row)?;
            let mut queues = self.queues()?;
            let fact = Fact::from(value);
            if value.done {
                let count = self.0.count as usize;
                queues
                    .completed
                    .get_or_insert_with(|| Bits::new(count))
                    .set(id, true);
                queues.measurements.push((row, fact));
                queues.progress = None;
                self.0
                    .measurements
                    .store(queues.measurements.len() as u64, Ordering::Release);
            } else if value.remembered {
                // Queue remembered estimates in measurements instead of progress so a recalled
                // batch is not collapsed to its last item.
                queues.measurements.push((row, fact));
                self.0
                    .measurements
                    .store(queues.measurements.len() as u64, Ordering::Release);
            } else {
                // Exactly one active size job owns this latest progress slot.
                // Repeated progress while the model is stalled never grows a
                // history of duplicate records.
                queues.progress = Some((row, fact));
            }
            self.0.progress.fetch_add(1, Ordering::Release);
            Ok(self.wake())
        })();
        self.remember_failure(result)
    }
    pub fn record_entry(&self, value: Entry) -> io::Result<bool> {
        self.check()?;
        let mut queues = self.queues()?;
        queues.entries.push(value);
        self.0
            .entries
            .store(queues.entries.len() as u64, Ordering::Release);
        Ok(self.wake())
    }
    pub fn record_resolution(&self, entry: Entry) -> bool {
        match self.record_entry(entry) {
            Ok(wake) => wake,
            Err(_) => self.wake(),
        }
    }
    pub(super) fn apply(
        &self,
        model: &Handle,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Handle> {
        self.check()?;
        if model.0.inputs != *self {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Folder observations belong to an earlier listing",
            ));
        }
        let applied = model.0.inputs_revision;
        let (revision, entries, mut facts, progress) = {
            let queues = self.queues()?;
            let revision = InputRevision {
                entries: queues.entries.len() as u64,
                measurements: queues.measurements.len() as u64,
                progress: self.0.progress.load(Ordering::Acquire),
                failed: false,
            };
            if revision == applied {
                return Ok(model.clone());
            }
            let since = |applied: u64| usize::try_from(applied).unwrap_or(usize::MAX);
            (
                revision,
                queues
                    .entries
                    .get(since(applied.entries)..)
                    .unwrap_or_default()
                    .to_vec(),
                queues
                    .measurements
                    .get(since(applied.measurements)..)
                    .unwrap_or_default()
                    .to_vec(),
                queues
                    .progress
                    .filter(|_| revision.progress != applied.progress),
            )
        };
        facts.extend(progress);
        super::check(cancelled)?;
        model.updated(&entries, &facts, revision, cancelled)
    }
    #[cfg(test)]
    pub(crate) fn accepted_measurements(&self) -> usize {
        self.queues().map_or(0, |queues| queues.measurements.len())
    }
}

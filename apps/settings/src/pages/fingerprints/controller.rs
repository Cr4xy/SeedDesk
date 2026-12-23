//! One lazy, owned task. Closing cancels immediately; poll retains the worker
//! until it ends. Drop is the final teardown join, never the ordinary UI path.
use super::model::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(super) type SharedProgress = Arc<Mutex<Option<Progress>>>;
pub(super) trait Job: Send {
    fn is_finished(&self) -> bool;
    fn join(self: Box<Self>) -> Result<Snapshot, Failure>;
}
impl Job for JoinHandle<Result<Snapshot, Failure>> {
    fn is_finished(&self) -> bool {
        JoinHandle::is_finished(self)
    }
    fn join(self: Box<Self>) -> Result<Snapshot, Failure> {
        (*self).join().unwrap_or(Err(Failure::Transport))
    }
}
type Start =
    Box<dyn Fn(Operation, Arc<AtomicBool>, SharedProgress) -> Result<Box<dyn Job>, Failure> + Send>;
struct Active {
    revision: u64,
    /// A change the person asked for, rather than a look at the reader.
    changing: bool,
    cancelled: Arc<AtomicBool>,
    progress: SharedProgress,
    job: Box<dyn Job>,
}

pub struct Controller {
    view: View,
    revision: u64,
    active: Option<Active>,
    locked: bool,
    closed: bool,
    start: Start,
}
impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}
impl Controller {
    /// Constructing a page does not contact or activate any provider.
    pub fn new() -> Self {
        Self::with_start(Box::new(|operation, cancelled, progress| {
            thread::Builder::new()
                .name("settings-fingerprints".into())
                .spawn(move || super::provider::run(operation, cancelled, progress))
                .map(|job| Box::new(job) as Box<dyn Job>)
                .map_err(|_| Failure::Transport)
        }))
    }
    pub(super) fn with_start(start: Start) -> Self {
        Self {
            view: View::default(),
            revision: 0,
            active: None,
            locked: false,
            closed: false,
            start,
        }
    }
    pub fn view(&self) -> &View {
        &self.view
    }
    /// For the Settings actor/preclose ledger: cancelled work still owns its slot.
    pub fn is_idle(&self) -> bool {
        self.active.is_none()
    }
    /// No idle timer or global watcher. The page polls only during finite work.
    pub fn wait(&self) -> Option<Duration> {
        self.active.as_ref().map(|_| Duration::from_millis(50))
    }
    fn available(&self) -> bool {
        !self.closed && !self.locked && self.active.is_none()
    }
    fn next_revision(&mut self) -> Option<u64> {
        self.revision = self.revision.checked_add(1)?;
        Some(self.revision)
    }
    fn submit(&mut self, operation: Operation) -> bool {
        let cancelled = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(None));
        self.view.failure = None;
        self.view.progress = None;
        self.view.phase = match &operation {
            Operation::Refresh { .. } => Phase::Reading,
            Operation::Enroll { finger, .. } => Phase::Enrolling { finger: *finger },
            Operation::Delete { finger, .. } => Phase::Deleting { finger: *finger },
        };
        match (self.start)(
            operation.clone(),
            Arc::clone(&cancelled),
            Arc::clone(&progress),
        ) {
            Ok(job) => {
                self.active = Some(Active {
                    revision: operation.revision(),
                    changing: operation.expected().is_some(),
                    cancelled,
                    progress,
                    job,
                })
            }
            Err(failure) => self.refuse(failure),
        }
        true
    }
    fn refuse(&mut self, failure: Failure) {
        self.view.snapshot = None;
        self.view.progress = None;
        self.view.phase = if failure == Failure::Locked {
            Phase::Locked
        } else {
            Phase::Unavailable
        };
        self.view.failure = Some(failure);
    }
    /// Says what went wrong beside the reader and fingers last read, so the person can try again
    /// or pick another finger. Without any there is nothing to act on.
    fn retry_after(&mut self, failure: Failure) {
        self.view.progress = None;
        self.view.phase = if self.view.snapshot.is_some() {
            Phase::Ready
        } else {
            Phase::Dormant
        };
        self.view.failure = Some(failure);
    }
    /// A deliberate refresh may activate the installed service, but never claims a reader.
    pub fn refresh(&mut self) -> bool {
        if !self.available() {
            return false;
        }
        let Some(revision) = self.next_revision() else {
            self.refuse(Failure::Transport);
            return true;
        };
        // What was read last stays until the answer, so a cancelled look loses nothing.
        self.submit(Operation::Refresh { revision })
    }
    fn selection(&mut self, target: &Target, finger: Finger, enrolling: bool) -> bool {
        if !self.available() {
            return false;
        }
        let valid = self.view.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.target == *target && snapshot.enrolled.contains(&finger) != enrolling
        });
        if !valid {
            if self.view.snapshot.is_some() {
                self.retry_after(Failure::StaleSelection);
            } else {
                self.refuse(Failure::StaleSelection);
            }
            return false;
        }
        true
    }
    pub fn enroll(&mut self, target: &Target, finger: Finger) -> bool {
        if !self.selection(target, finger, true) {
            return false;
        }
        let Some(revision) = self.next_revision() else {
            self.refuse(Failure::Transport);
            return true;
        };
        self.submit(Operation::Enroll {
            target: target.clone(),
            finger,
            revision,
        })
    }
    pub fn delete(&mut self, target: &Target, finger: Finger) -> bool {
        if !self.selection(target, finger, false) {
            return false;
        }
        let Some(revision) = self.next_revision() else {
            self.refuse(Failure::Transport);
            return true;
        };
        self.submit(Operation::Delete {
            target: target.clone(),
            finger,
            revision,
        })
    }
    pub fn cancel(&mut self) {
        if self.closed {
            return;
        }
        if let Some(active) = &self.active {
            active.cancelled.store(true, Ordering::Release);
            if !self.locked {
                self.view.progress = None;
                self.view.failure = Some(Failure::Cancelled);
                self.view.phase = Phase::Stopping;
            }
        }
    }
    /// Inject lock transitions for deterministic lifecycle tests. Production
    /// lock enforcement belongs to the worker's exact logind session guard.
    #[cfg(test)]
    pub(super) fn set_locked(&mut self, locked: bool) {
        if self.closed || self.locked == locked {
            return;
        }
        self.locked = locked;
        if locked {
            self.cancel();
            self.view.snapshot = None;
            self.view.progress = None;
            self.view.phase = Phase::Locked;
            self.view.failure = Some(Failure::Locked);
        } else {
            self.view.phase = if self.is_idle() {
                Phase::Dormant
            } else {
                Phase::Stopping
            };
            self.view.failure = None;
        }
    }
    /// Nonblocking; caller must poll until is_idle() because Drop joins the worker.
    pub fn close(&mut self) {
        self.cancel();
        self.closed = true;
        self.view = View {
            phase: Phase::Closed,
            ..View::default()
        };
    }
    pub fn poll(&mut self) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        let mut changed = false;
        if !self.closed && !self.locked && !active.cancelled.load(Ordering::Acquire) {
            if let Ok(mut progress) = active.progress.lock() {
                if let Some(progress) = progress.take() {
                    self.view.progress = Some(progress);
                    changed = true;
                }
            }
        }
        if !active.job.is_finished() {
            return changed;
        }
        let active = self
            .active
            .take()
            .expect("the finished worker remains owned");
        let cancelled = active.cancelled.load(Ordering::Acquire);
        let outcome = active.job.join();
        if self.closed || self.locked {
            return true;
        }
        if cancelled {
            match outcome {
                // It finished before it could be stopped: these are the fingers there are now.
                Ok(snapshot) if snapshot.target.revision == active.revision => {
                    self.view.snapshot = Some(snapshot);
                    self.retry_after(Failure::Cancelled);
                }
                Err(failure) if failure.loses_reader() => self.refuse(failure),
                _ => self.retry_after(Failure::Cancelled),
            }
            return true;
        }
        match outcome {
            Ok(snapshot) if snapshot.target.revision == active.revision => {
                self.view = View {
                    phase: Phase::Ready,
                    snapshot: Some(snapshot),
                    ..View::default()
                };
            }
            Ok(_) => self.refuse(Failure::StaleSelection),
            Err(failure) if active.changing && !failure.loses_reader() => {
                self.retry_after(failure);
            }
            Err(failure) => self.refuse(failure),
        }
        true
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.close();
        if let Some(active) = self.active.take() {
            let _ = active.job.join();
        }
    }
}

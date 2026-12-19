//! Runs one fwupd operation on a worker thread so the UI stays responsive.
//! Closing the page lets the worker finish detached rather than blocking or faking cancellation,
//! since fwupd finishes device writes regardless.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::model::{Failure, Operation, Progress, Snapshot};

pub(super) type Outcome = Result<Snapshot, Failure>;

pub(super) trait Job: Send {
    fn is_finished(&self) -> bool;
    fn join(self: Box<Self>) -> Outcome;
}

impl Job for JoinHandle<Outcome> {
    fn is_finished(&self) -> bool {
        JoinHandle::is_finished(self)
    }
    fn join(self: Box<Self>) -> Outcome {
        (*self).join().unwrap_or(Err(Failure::Transport))
    }
}

type Start = Box<
    dyn Fn(Operation, Arc<AtomicBool>, Arc<Mutex<Progress>>) -> Result<Box<dyn Job>, Failure>
        + Send,
>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// What the last finished operation read; kept while the next one runs.
    pub snapshot: Option<Snapshot>,
    pub running: Option<Operation>,
    pub progress: Progress,
    pub failure: Option<Failure>,
}

struct Active {
    operation: Operation,
    progress: Arc<Mutex<Progress>>,
    job: Box<dyn Job>,
}

pub struct Controller {
    view: View,
    active: Option<Active>,
    cancelled: Arc<AtomicBool>,
    start: Start,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    /// Constructing the page contacts nothing.
    pub fn new() -> Self {
        Self::with_start(Box::new(|operation, cancelled, progress| {
            thread::Builder::new()
                .name("settings-firmware".into())
                .spawn(move || {
                    let mut service = super::fwupd::System::connect(cancelled)?;
                    super::provider::run(&operation, &mut service, &mut |now| {
                        if let Ok(mut shared) = progress.lock() {
                            *shared = now;
                        }
                    })
                })
                .map(|job| Box::new(job) as Box<dyn Job>)
                .map_err(|_| Failure::Transport)
        }))
    }

    pub(super) fn with_start(start: Start) -> Self {
        Self {
            view: View::default(),
            active: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            start,
        }
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn is_idle(&self) -> bool {
        self.active.is_none()
    }

    /// The page looks again this soon while an operation runs, and never
    /// while none does.
    pub fn wait(&self) -> Option<Duration> {
        self.active.as_ref().map(|_| Duration::from_millis(100))
    }

    pub fn start(&mut self, operation: Operation) -> bool {
        if self.active.is_some() {
            return false;
        }
        let progress = Arc::new(Mutex::new(Progress::default()));
        self.view.failure = None;
        self.view.progress = Progress::default();
        match (self.start)(
            operation.clone(),
            Arc::clone(&self.cancelled),
            Arc::clone(&progress),
        ) {
            Ok(job) => {
                self.view.running = Some(operation.clone());
                self.active = Some(Active {
                    operation,
                    progress,
                    job,
                });
            }
            Err(failure) => self.view.failure = Some(failure),
        }
        true
    }

    pub fn poll(&mut self) {
        let Some(active) = &self.active else {
            return;
        };
        if let Ok(progress) = active.progress.lock() {
            self.view.progress = progress.clone();
        }
        if !active.job.is_finished() {
            return;
        }
        let Some(active) = self.active.take() else {
            return;
        };
        self.view.running = None;
        self.view.progress = Progress::default();
        match active.job.join() {
            Ok(snapshot) => self.view.snapshot = Some(snapshot),
            Err(failure) => {
                // A failed reading leaves nothing to show; a failed check or
                // update leaves the devices as they were last read.
                if active.operation == Operation::Read {
                    self.view.snapshot = None;
                }
                self.view.failure = Some(failure);
            }
        }
    }

    /// Skips unstarted reads; drops handle without joining so an active install finishes on fwupd's
    /// side.
    pub fn close(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.active = None;
    }
}

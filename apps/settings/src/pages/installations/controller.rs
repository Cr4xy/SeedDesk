//! Off-thread operation runner for the Installations page so listing or
//! waiting on administrator authorization never blocks the Settings window.

use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::backend::{HostService, Service};
use super::footage::StandIn;
use super::model::{Failure, Operation, Snapshot, StatusMessage};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Outcome {
    pub snapshot: Option<Snapshot>,
    pub status: Option<StatusMessage>,
    pub failure: Option<Failure>,
}

pub(super) trait Job: Send {
    fn is_finished(&self) -> bool;
    fn join(self: Box<Self>) -> Outcome;
}

impl Job for JoinHandle<Outcome> {
    fn is_finished(&self) -> bool {
        JoinHandle::is_finished(self)
    }

    fn join(self: Box<Self>) -> Outcome {
        (*self).join().unwrap_or(Outcome {
            snapshot: None,
            status: None,
            failure: Some(Failure::Transport),
        })
    }
}

type Start = Box<dyn Fn(Operation) -> Result<Box<dyn Job>, Failure> + Send>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub snapshot: Option<Snapshot>,
    pub running: Option<Operation>,
    pub failure: Option<Failure>,
    pub last_status: Option<StatusMessage>,
}

struct Active {
    job: Box<dyn Job>,
}

pub struct Controller {
    view: View,
    active: Option<Active>,
    start: Start,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    /// Constructing the page invokes nothing until the first refresh. A
    /// recording that names saved builds asks its stand-in instead of the
    /// host's helper, which its seal cannot reach.
    #[must_use]
    pub fn new() -> Self {
        Self::with_start(Box::new(|operation| {
            if let Some(stand_in) = StandIn::from_environment() {
                return Ok(stand_in.start(&operation));
            }
            thread::Builder::new()
                .name("settings-installations".into())
                .spawn(move || {
                    let mut service = HostService::new();
                    run_operation(&operation, &mut service)
                })
                .map(|job| Box::new(job) as Box<dyn Job>)
                .map_err(|_| Failure::Transport)
        }))
    }

    pub(super) fn with_start(start: Start) -> Self {
        Self {
            view: View::default(),
            active: None,
            start,
        }
    }

    #[must_use]
    pub fn view(&self) -> &View {
        &self.view
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.active.is_none()
    }

    /// Poll only while an operation is active; zero timer wakeups when idle.
    #[must_use]
    pub fn wait(&self) -> Option<Duration> {
        self.active.as_ref().map(|_| Duration::from_millis(100))
    }

    pub fn start(&mut self, operation: Operation) -> bool {
        if self.active.is_some() {
            return false;
        }
        self.view.failure = None;
        self.view.last_status = None;
        match (self.start)(operation.clone()) {
            Ok(job) => {
                self.view.running = Some(operation);
                self.active = Some(Active { job });
            }
            Err(failure) => {
                self.view.failure = Some(failure);
            }
        }
        true
    }

    pub fn poll(&mut self) {
        let Some(active) = &self.active else {
            return;
        };
        if !active.job.is_finished() {
            return;
        }
        let Some(active) = self.active.take() else {
            return;
        };
        self.view.running = None;
        let outcome = active.job.join();
        // Adopt fresh snapshot even after failed Load so host-root transitions surface immediately.
        if let Some(snapshot) = outcome.snapshot {
            self.view.snapshot = Some(snapshot);
        }
        if let Some(status) = outcome.status {
            self.view.last_status = Some(status);
        }
        if let Some(failure) = outcome.failure {
            self.view.failure = Some(failure);
        }
    }

    /// Closing the page lets any in-flight switch to a saved build finish on its own.
    pub fn close(&mut self) {
        self.active = None;
    }
}

pub(super) fn run_operation(operation: &Operation, service: &mut dyn Service) -> Outcome {
    match operation {
        Operation::List => match service.list() {
            Ok(snapshot) => Outcome {
                snapshot: Some(snapshot),
                status: None,
                failure: None,
            },
            Err(failure) => Outcome {
                snapshot: None,
                status: None,
                failure: Some(failure),
            },
        },
        Operation::Load {
            saved_build_id,
            requires_root_switch,
        } => match service.load(saved_build_id, *requires_root_switch) {
            Ok(status) => Outcome {
                snapshot: service.list().ok(),
                status: Some(status),
                failure: None,
            },
            Err(failure) => Outcome {
                snapshot: service.list().ok(),
                status: None,
                failure: Some(failure),
            },
        },
    }
}

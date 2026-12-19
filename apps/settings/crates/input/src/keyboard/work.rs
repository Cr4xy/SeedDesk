//! One physical worker per keyboard service domain. Only unsent intent is replaced.
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver};

use seeddesk_app_storage::owned_work::{Completion, CompletionToken, OwnedWorkSlot, WorkerReply};
use seeddesk_app_ui::inventory::WorkSnapshot;

pub(super) trait Job: Clone + Send + 'static {
    type Answer: Send + 'static;
    fn control(&self) -> String;
    fn run(self) -> Self::Answer;
}

pub(super) struct Lane<J: Job> {
    pub slot: OwnedWorkSlot<J::Answer>,
    pub active: Option<J>,
    pub queued: VecDeque<J>,
    pub start: Box<dyn Fn(J) -> Receiver<J::Answer>>,
}

impl<J: Job> Default for Lane<J> {
    fn default() -> Self {
        Self {
            slot: OwnedWorkSlot::default(),
            active: None,
            queued: VecDeque::new(),
            start: Box::new(start::<J>),
        }
    }
}

fn start<J: Job>(job: J) -> Receiver<J::Answer> {
    run_job(move || job.run())
}

/// Both actions and observations use one explicit fixture boundary. Their
/// existing unit-test scheduling stays with the caller's kind of work.
pub(super) fn run_job<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    run_worker(job, cfg!(test))
}
pub(super) fn observe_job<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    run_worker(job, false)
}
fn run_worker<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    inline: bool,
) -> Receiver<T> {
    let (send, receive) = mpsc::sync_channel(1);
    let run = move || {
        let _ = send.send(job());
        seeddesk_settings_ui::wake::ring();
    };
    #[cfg(feature = "test-support")]
    let controlled = super::service::has_test_desktop();
    #[cfg(not(feature = "test-support"))]
    let controlled = false;
    if inline || controlled {
        run();
    } else {
        std::thread::spawn(run);
    }
    receive
}

impl<J: Job> Lane<J> {
    pub fn submit(&mut self, job: J) {
        let control = job.control();
        self.queued.retain(|older| older.control() != control);
        self.queued.push_back(job);
        self.start_next();
    }

    pub fn start_next(&mut self) {
        // OwnedWorkSlot permits abandoning observations; this domain must also
        // wait for an observer's physical worker before admitting a mutation.
        if self.slot.is_busy() {
            return;
        }
        if let Some(job) = self.queued.pop_front() {
            self.active = Some(job.clone());
            self.slot
                .start_foreground(|| (self.start)(job))
                .expect("idle keyboard lane");
        }
    }

    pub fn receive(&mut self) -> Option<(J, WorkerReply<J::Answer>, CompletionToken)> {
        let received = self.slot.try_receive()?;
        Some((
            self.active.take().expect("worker's admitted job"),
            received.reply,
            received.token,
        ))
    }

    pub fn accept(&mut self, token: CompletionToken, completion: Completion) {
        self.slot
            .accept(&token, completion)
            .expect("owned keyboard reply");
        self.start_next();
    }

    pub fn busy(&self) -> bool {
        self.slot.is_busy() || !self.queued.is_empty()
    }
    pub fn has(&self, control: &str) -> bool {
        self.active
            .iter()
            .chain(&self.queued)
            .any(|job| job.control() == control)
    }
    pub fn work(&self) -> Option<&WorkSnapshot> {
        self.slot.foreground_work()
    }
}

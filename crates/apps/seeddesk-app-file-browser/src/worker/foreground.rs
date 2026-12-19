//! Foreground filesystem checks get an overflow thread if all reusable workers are held by slow
//! calls; background checks always queue.
//! Reusable workers start lazily and sleep while idle, and stuck calls stay counted until they
//! return so thread limits stay honest.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

/// How many reusable workers one window keeps at most. More explicit checks
/// than this at once each get a worker of their own.
pub(super) const REUSABLE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Foreground,
    Background,
}

/// One check. It is told whether it runs at all: `false` means no worker
/// could be started for it, and it answers with that failure instead.
pub(super) type Job = Box<dyn FnOnce(bool) + Send>;

/// How many workers exist and what they are doing, for tests and
/// content-free diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Accounting {
    /// Reusable workers started and not yet ended.
    pub reusable: usize,
    /// Checks running on reusable workers, returned or not.
    pub running: usize,
    /// Checks running on workers of their own, until they return.
    pub overflow: usize,
    pub queued: usize,
}

#[derive(Default)]
struct State {
    accounting: Accounting,
    queue: VecDeque<Job>,
    closed: bool,
}

#[derive(Default)]
pub(super) struct Executor {
    state: Mutex<State>,
    changed: Condvar,
}

impl Executor {
    pub(super) fn submit(self: &Arc<Self>, kind: Kind, job: Job) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            drop(state);
            job(false);
            return;
        }
        let accounting = state.accounting;
        let free = accounting
            .reusable
            .saturating_sub(accounting.running + accounting.queued);
        if free > 0 {
            state.queue.push_back(job);
            state.accounting.queued += 1;
            self.changed.notify_one();
            return;
        }
        if accounting.reusable < REUSABLE {
            state.queue.push_back(job);
            state.accounting.queued += 1;
            state.accounting.reusable += 1;
            drop(state);
            let executor = Arc::clone(self);
            let started = std::thread::Builder::new()
                .name("file-explorer-checks".into())
                .spawn(move || executor.serve());
            if started.is_err() {
                self.reusable_never_started();
            }
            return;
        }
        if kind == Kind::Background {
            state.queue.push_back(job);
            state.accounting.queued += 1;
            return;
        }
        state.accounting.overflow += 1;
        drop(state);
        let executor = Arc::clone(self);
        let job = Arc::new(Mutex::new(Some(job)));
        let running = Arc::clone(&job);
        let started = std::thread::Builder::new()
            .name("file-explorer-check".into())
            .spawn(move || {
                if let Some(job) = running.lock().unwrap().take() {
                    run(job);
                }
                executor.state.lock().unwrap().accounting.overflow -= 1;
            });
        if started.is_err() {
            self.state.lock().unwrap().accounting.overflow -= 1;
            if let Some(job) = job.lock().unwrap().take() {
                job(false);
            }
        }
    }

    /// A reusable worker could not be started: if no other worker will take
    /// what waits, it is answered as never started rather than left waiting.
    fn reusable_never_started(&self) {
        let orphaned = {
            let mut state = self.state.lock().unwrap();
            state.accounting.reusable -= 1;
            if state.accounting.reusable > 0 {
                Vec::new()
            } else {
                state.accounting.queued = 0;
                state.queue.drain(..).collect()
            }
        };
        for job in orphaned {
            job(false);
        }
    }

    fn serve(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(job) = state.queue.pop_front() {
                state.accounting.queued -= 1;
                state.accounting.running += 1;
                drop(state);
                run(job);
                state = self.state.lock().unwrap();
                state.accounting.running -= 1;
                continue;
            }
            if state.closed {
                state.accounting.reusable -= 1;
                return;
            }
            state = self.changed.wait(state).unwrap();
        }
    }

    /// No more checks: idle workers end, running ones end once their call
    /// returns, and what still waits is answered as never started. Nothing
    /// waits for a running call.
    pub(super) fn close(&self) {
        let orphaned = {
            let mut state = self.state.lock().unwrap();
            state.closed = true;
            state.accounting.queued = 0;
            state.queue.drain(..).collect::<Vec<_>>()
        };
        self.changed.notify_all();
        for job in orphaned {
            job(false);
        }
    }

    #[cfg(test)]
    pub(super) fn accounting(&self) -> Accounting {
        self.state.lock().unwrap().accounting
    }
}

/// A check that panics has still returned.
fn run(job: Job) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(true)));
}

#[cfg(test)]
#[path = "foreground_tests.rs"]
mod tests;

//! Bounded admission for automatic size measurements on an existing worker (no worker, measurement,
//! or polling lives here). Only one accepted batch is retained until settled; Busy offers return
//! the entire batch so callers retry the current viewport without queuing rejected work.

use std::{
    num::NonZeroUsize,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    vec::IntoIter,
};

/// Identity of one accepted frontier, independent of other frontier instances
/// and of generation values being reused after navigation.
#[derive(Clone, Debug)]
pub struct Token {
    identity: Arc<()>,
    generation: u64,
}

impl Token {
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.identity, &other.identity)
    }
}
impl Eq for Token {}

/// A job's completion lease. Repeating or misrouting one cannot finish a
/// different job, even within the same accepted frontier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    frontier: Token,
    index: usize,
}

impl Ticket {
    pub const fn frontier(&self) -> &Token {
        &self.frontier
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Offer<T> {
    Accepted(Token),
    Busy(Vec<T>),
    Oversized(Vec<T>),
    Closed(Vec<T>),
    Stale(Vec<T>),
    /// An empty offer changes no state and needs no acknowledgment.
    Empty,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Work<T> {
    pub ticket: Ticket,
    pub generation: u64,
    pub item: T,
}

/// Exactly one acknowledgment after the last job in an uncancelled frontier
/// has been settled, including jobs explicitly settled after an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drained(pub Token);

/// This ticket is not the active lease. No state was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stale;

/// Enforces a job-count bound (not directory size or allocator bytes) with at most one active batch
/// and one active job. A cancelled job blocked in a syscall keeps its active lease—blocking any new
/// job—until settled.
pub struct Frontier<T> {
    bound: NonZeroUsize,
    state: Mutex<State<T>>,
    ready: Condvar,
}

struct State<T> {
    generation: u64,
    closed: bool,
    frontier: Option<Batch<T>>,
    active: Option<Ticket>,
}

struct Batch<T> {
    token: Token,
    waiting: IntoIter<T>,
    next_index: usize,
}

impl<T> Frontier<T> {
    /// Start open at generation zero. Advance before offering a different
    /// initial generation. No worker, timer or service is created here.
    pub fn new(bound: NonZeroUsize) -> Self {
        Self {
            bound,
            state: Mutex::new(State {
                generation: 0,
                closed: false,
                frontier: None,
                active: None,
            }),
            ready: Condvar::new(),
        }
    }

    /// Admits a bounded batch in input order (unless deferred) without replacing a Busy frontier;
    /// empty offers are no-ops. Refusal priority (each returning the batch): Closed > Stale >
    /// oversized > Busy.
    pub fn offer(&self, generation: u64, items: Vec<T>) -> Offer<T> {
        if items.is_empty() {
            return Offer::Empty;
        }
        let mut state = self.locked();
        if state.closed {
            return Offer::Closed(items);
        }
        if state.generation != generation {
            return Offer::Stale(items);
        }
        if items.len() > self.bound.get() {
            return Offer::Oversized(items);
        }
        if state.frontier.is_some() {
            return Offer::Busy(items);
        }
        let token = Token {
            identity: Arc::new(()),
            generation,
        };
        state.frontier = Some(Batch {
            token: token.clone(),
            waiting: items.into_iter(),
            next_index: 0,
        });
        self.ready.notify_one();
        Offer::Accepted(token)
    }

    /// Take one job without waiting. None also covers an outstanding active
    /// lease: even multiple consumers cannot take a second concurrent job.
    pub fn try_take(&self) -> Option<Work<T>> {
        Self::take_locked(&mut self.locked())
    }

    /// Used by the existing measuring worker. Wait without polling until work
    /// can be taken or close ends the wait. The caller settles every ticket
    /// after storing its report or explicitly handling cancellation/failure.
    pub fn take(&self) -> Option<Work<T>> {
        self.take_observed(|| {})
    }

    fn take_observed(&self, mut before_wait: impl FnMut()) -> Option<Work<T>> {
        let mut state = self.locked();
        loop {
            if let Some(work) = Self::take_locked(&mut state) {
                return Some(work);
            }
            if state.closed {
                return None;
            }
            // Tests synchronize here while the mutex is still held. Offering
            // can acquire it only after wait has atomically released it.
            before_wait();
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn take_locked(state: &mut State<T>) -> Option<Work<T>> {
        if state.closed || state.active.is_some() {
            return None;
        }
        let batch = state.frontier.as_mut()?;
        let item = batch.waiting.next()?;
        let ticket = Ticket {
            frontier: batch.token.clone(),
            index: batch.next_index,
        };
        batch.next_index += 1;
        state.active = Some(ticket.clone());
        Some(Work {
            ticket,
            generation: batch.token.generation,
            item,
        })
    }

    pub fn has_waiting(&self) -> bool {
        self.locked()
            .frontier
            .as_ref()
            .is_some_and(|batch| batch.waiting.len() > 0)
    }

    /// Clones untaken jobs of the accepted frontier in take order without consuming them, so a
    /// worker can inspect batch-wide state (e.g., remembered sizes) before processing one by one.
    pub fn waiting(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.locked()
            .frontier
            .as_ref()
            .map_or_else(Vec::new, |batch| batch.waiting.as_slice().to_vec())
    }

    /// Give the active job back and take again, with every job `later` picks
    /// moved behind the rest of its batch; each group keeps its order. Nothing
    /// is taken, and the lease is settled, when that batch was cancelled.
    pub fn defer(&self, work: Work<T>, later: impl FnMut(&T) -> bool) -> Option<Work<T>> {
        let mut state = self.locked();
        if state.active.as_ref() != Some(&work.ticket) {
            drop(state);
            return None;
        }
        state.active = None;
        if let Some(batch) = state
            .frontier
            .as_mut()
            .filter(|batch| batch.token == work.ticket.frontier)
        {
            let (last, mut jobs): (Vec<T>, Vec<T>) = std::iter::once(work.item)
                .chain(std::mem::take(&mut batch.waiting))
                .partition(later);
            jobs.extend(last);
            batch.waiting = jobs.into_iter();
            return Self::take_locked(&mut state);
        }
        self.ready.notify_all();
        drop(state);
        None
    }

    /// Whether this job's batch is still the accepted one. A worker walking
    /// for a batch that was cancelled stops when this says so.
    pub fn holds(&self, ticket: &Ticket) -> bool {
        self.locked()
            .frontier
            .as_ref()
            .is_some_and(|batch| batch.token == ticket.frontier)
    }

    /// Cancel one accepted batch so another can be offered in its generation.
    /// As with `advance`, an active lease stays until its worker settles it.
    pub fn cancel(&self, token: &Token) {
        let discarded = {
            let mut state = self.locked();
            state.frontier.take_if(|batch| batch.token == *token)
        };
        drop(discarded);
    }

    /// Settles an active job after handling its result/error/cancellation, returning Drained once
    /// on the last current job (a cancelled job releases its lease without acking a new batch).
    /// Dropping Work/Ticket never auto-settles; the owner must handle retiring workers explicitly.
    pub fn finish(&self, ticket: Ticket) -> Result<Option<Drained>, Stale> {
        let mut state = self.locked();
        if state.active.as_ref() != Some(&ticket) {
            return Err(Stale);
        }
        state.active = None;
        let drained = if state
            .frontier
            .as_ref()
            .is_some_and(|batch| batch.token == ticket.frontier && batch.waiting.len() == 0)
        {
            state.frontier.take().map(|batch| Drained(batch.token))
        } else {
            None
        };
        self.ready.notify_all();
        Ok(drained)
    }

    /// Cancel queued work only when the opaque generation changes. Leave an
    /// active lease intact until the existing worker returns from its syscall
    /// and settles it. Its measurement cancellation is the caller's mechanism.
    pub fn advance(&self, generation: u64) {
        let discarded = {
            let mut state = self.locked();
            if state.generation == generation {
                return;
            }
            state.generation = generation;
            let discarded = state.frontier.take();
            self.ready.notify_all();
            discarded
        };
        drop(discarded);
    }

    /// Stop admission and discard queued work; wake every waiter. An active
    /// ticket may still be settled but cannot acknowledge a cancelled batch.
    /// Close is permanent; advance cannot reopen this frontier.
    pub fn close(&self) {
        let discarded = {
            let mut state = self.locked();
            state.closed = true;
            let discarded = state.frontier.take();
            self.ready.notify_all();
            discarded
        };
        drop(discarded);
    }

    fn locked(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "size_frontier_tests.rs"]
mod tests;

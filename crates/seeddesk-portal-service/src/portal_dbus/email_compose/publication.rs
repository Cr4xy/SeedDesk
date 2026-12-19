//! One request's Close/publication linearization. This coordinates the helper's
//! bus loop and handoff worker; it is neither a caller authentication mechanism
//! nor the consumer's attachment lease.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Result {
    /// The exact selected transport accepted the complete composition: a
    /// checked method return, or exec into the pinned native image with literal
    /// argv. This never means composer readiness, attachment reads or sending.
    Acknowledged,
    /// Exact transport evidence proves nothing reached the selected consumer.
    RefusedBeforeDelivery,
    /// Publication may have reached the consumer. Never redispatch to recover.
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparationEnd {
    UserCancelled,
    Failed,
}

#[derive(Clone, Copy)]
enum Phase {
    Preparing,
    PreparingEnded(PreparationEnd),
    Publishing,
    Published(Result),
}

struct State {
    phase: Phase,
    closed: bool,
    response_taken: bool,
    preference_claimed: bool,
}

#[derive(Clone)]
pub struct Fence(Arc<Inner>);

struct Inner {
    state: Mutex<State>,
    cancelled: AtomicBool,
}

impl Default for Fence {
    fn default() -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                phase: Phase::Preparing,
                closed: false,
                response_taken: false,
                preference_claimed: false,
            }),
            cancelled: AtomicBool::new(false),
        }))
    }
}

impl Fence {
    /// Process-local callback correlation, never caller authentication. A
    /// failed start can leave an answer for a handle that was never exported.
    pub fn same_operation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Close, sender disappearance and bus loss all suppress future responses.
    /// The external consumer lease does not end here.
    pub fn close(&self) {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        state.closed = true;
        self.0.cancelled.store(true, Ordering::Release);
    }

    pub fn closed(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Used by cancellable credential-bearing policy calls. This is only a
    /// local stop signal; it never grants caller or consumer authority.
    pub fn cancellation(&self) -> &AtomicBool {
        &self.0.cancelled
    }

    pub fn finish_preparation(&self, end: PreparationEnd) -> bool {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if !matches!(state.phase, Phase::Preparing) {
            return false;
        }
        state.phase = Phase::PreparingEnded(end);
        true
    }

    /// Transfer provisional grants/files to consumer custody before calling, then send only with
    /// this unique ticket.
    /// Failing to get a ticket is a definite pre-publication refusal; duplicate callbacks cannot
    /// get another ticket or renew activation.
    pub fn begin(&self) -> Option<Ticket> {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if state.closed || !matches!(state.phase, Phase::Preparing) {
            return None;
        }
        state.phase = Phase::Publishing;
        Some(Ticket(self.clone()))
    }

    /// Atomically retires an unpublished operation before permitting cleanup.
    /// A late worker cannot publish after this decision. This never substitutes
    /// for the consumer lifetime lease once publication may have happened.
    pub fn claim_rollback(&self) -> bool {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if matches!(state.phase, Phase::Preparing) {
            state.phase = Phase::PreparingEnded(PreparationEnd::Failed);
        }
        matches!(
            state.phase,
            Phase::Preparing
                | Phase::PreparingEnded(_)
                | Phase::Published(Result::RefusedBeforeDelivery)
        )
    }

    pub fn delivery_result(&self) -> Option<Result> {
        match self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned")
            .phase
        {
            Phase::Published(result) => Some(result),
            _ => None,
        }
    }

    /// Claim once before association I/O after the generation commits the acknowledged selection; a
    /// later Close suppresses the response without undoing this write.
    /// No mutex is held while a filesystem call can block.
    pub fn claim_preference(&self) -> bool {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if state.closed
            || state.preference_claimed
            || !matches!(state.phase, Phase::Published(Result::Acknowledged))
        {
            return false;
        }
        state.preference_claimed = true;
        true
    }

    /// Called by the request-owning bus loop. A late Close wins until the loop
    /// takes the response; the loop then writes on that same connection, with
    /// no intervening application callbacks. Public flush is not a lease end.
    pub fn take_response(&self) -> Option<u32> {
        let mut state = self
            .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if state.closed || state.response_taken {
            return None;
        }
        let code = match state.phase {
            Phase::Preparing | Phase::Publishing => return None,
            Phase::PreparingEnded(PreparationEnd::UserCancelled) => 1,
            Phase::PreparingEnded(PreparationEnd::Failed)
            | Phase::Published(Result::RefusedBeforeDelivery | Result::Unconfirmed) => 2,
            Phase::Published(Result::Acknowledged) => 0,
        };
        state.response_taken = true;
        Some(code)
    }
}

/// The one permitted publication. Dropping it without exact delivery evidence
/// records uncertainty and keeps the rollback boundary closed.
pub struct Ticket(Fence);

impl Ticket {
    pub fn finish(self, result: Result) {
        self.complete(result);
    }

    /// Exact policy refusal before any launch is the only publication-time
    /// cancellation which can still retire provisional files and answer 1.
    pub fn cancel_before_delivery(self) {
        let mut state = self
            .0
             .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if matches!(state.phase, Phase::Publishing) {
            state.phase = Phase::PreparingEnded(PreparationEnd::UserCancelled);
        }
    }

    fn complete(&self, result: Result) {
        let mut state = self
            .0
             .0
            .state
            .lock()
            .expect("Email publication state poisoned");
        if matches!(state.phase, Phase::Publishing) {
            state.phase = Phase::Published(result);
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.complete(Result::Unconfirmed);
    }
}

#[cfg(test)]
#[path = "email_publication_tests.rs"]
mod tests;

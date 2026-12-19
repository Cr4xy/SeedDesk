//! Retained request completions shared by independent power workers.
use crate::desktop_protocol::PowerResult;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::Mutex,
};

const CAPACITY: usize = 128;

#[derive(Default)]
pub(super) struct PowerResults {
    state: Mutex<Results>,
}

#[derive(Default)]
struct Results {
    admitted: BTreeSet<u64>,
    completed: BTreeSet<u64>,
    ready: VecDeque<PowerResult>,
}

impl PowerResults {
    pub(super) fn reserve(&self, request: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        request != 0 && state.admitted.len() < CAPACITY && state.admitted.insert(request)
    }

    /// Undo reservation when command admission failed. Completed requests
    /// remain retained until the broker drains them.
    pub(super) fn discard(&self, request: u64) {
        let mut state = self.state.lock().unwrap();
        if !state.completed.contains(&request) {
            state.admitted.remove(&request);
        }
    }

    pub(super) fn complete(&self, result: PowerResult) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.admitted.contains(&result.request) || !state.completed.insert(result.request) {
            return false;
        }
        state.ready.push_back(result);
        true
    }

    pub(super) fn drain(&self) -> Vec<PowerResult> {
        let mut state = self.state.lock().unwrap();
        let ready: Vec<_> = state.ready.drain(..).collect();
        for result in &ready {
            state.admitted.remove(&result.request);
            state.completed.remove(&result.request);
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::PowerOutcome;

    #[test]
    fn completion_capacity_is_reserved_until_delivery_and_never_overwrites_replies() {
        let results = PowerResults::default();
        assert!(!results.reserve(0));
        for request in 1..=CAPACITY as u64 {
            assert!(results.reserve(request));
        }
        assert!(!results.reserve(CAPACITY as u64 + 1));
        for request in (1..=CAPACITY as u64).rev() {
            let result = PowerResult {
                request,
                outcome: PowerOutcome::Accepted,
            };
            assert!(results.complete(result));
            assert!(!results.complete(result));
            results.discard(request);
        }
        assert!(!results.reserve(CAPACITY as u64 + 1));
        let delivered = results.drain();
        assert_eq!(delivered.len(), CAPACITY);
        assert_eq!(delivered.first().unwrap().request, CAPACITY as u64);
        assert_eq!(delivered.last().unwrap().request, 1);
        assert!(results.reserve(CAPACITY as u64 + 1));
        assert!(results.drain().is_empty());
    }

    #[test]
    fn failed_admission_and_unreserved_results_do_not_consume_capacity() {
        let results = PowerResults::default();
        assert!(results.reserve(1));
        assert!(!results.reserve(1));
        results.discard(1);
        assert!(!results.complete(PowerResult {
            request: 1,
            outcome: PowerOutcome::Failed
        }));
        assert!(results.reserve(1));
        assert!(results.drain().is_empty());
    }
}

//! Bounded parallel work whose answer is the one a sequential loop would give.
//!
//! Activating a preview used to walk a generation's forty-odd executables one
//! at a time several times over: hashing each for the bundle's name, and
//! starting each once to ask its build identity, in the Mutator, the
//! controller and the broker in turn. None of those steps depends on another
//! artifact's answer, so they can overlap, but a person reading a refusal must
//! still be told about the same artifact the loop would have stopped at.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// Runs `work` across at most `workers` threads (inline for 1 worker or 1 item), stopping dispatch
/// once any item fails while letting earlier items finish so the error matches a sequential loop.
pub fn try_map_in_order<T, R, E, F>(items: &[T], workers: usize, work: F) -> Result<Vec<R>, E>
where
    T: Sync,
    R: Send,
    E: Send,
    F: Fn(&T) -> Result<R, E> + Sync,
{
    let workers = workers.clamp(1, items.len().max(1));
    if workers == 1 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let finished = thread::scope(|scope| {
        let handles = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut finished = Vec::new();
                    while !failed.load(Ordering::Acquire) {
                        let index = next.fetch_add(1, Ordering::AcqRel);
                        let Some(item) = items.get(index) else {
                            break;
                        };
                        let result = work(item);
                        if result.is_err() {
                            failed.store(true, Ordering::Release);
                        }
                        finished.push((index, result));
                    }
                    finished
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .flat_map(|handle| match handle.join() {
                Ok(finished) => finished,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect::<Vec<_>>()
    });
    let mut ordered = (0..items.len()).map(|_| None).collect::<Vec<_>>();
    for (index, result) in finished {
        ordered[index] = Some(result);
    }
    let mut results = Vec::with_capacity(items.len());
    for result in ordered {
        // An item nobody reached follows every item that was reached, so a
        // failure always comes first in this walk and ends it.
        match result {
            Some(Ok(value)) => results.push(value),
            Some(Err(error)) => return Err(error),
            None => unreachable!("an item was skipped although no earlier item failed"),
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::Duration;

    /// Holds each item's end until every later item that has started has
    /// ended: among the items running together, later ones finish first. The
    /// latest running item never waits, so the work always moves on.
    #[derive(Default)]
    struct LaterFirst {
        items: seeddesk_wait::Shared<(BTreeSet<u64>, BTreeSet<u64>)>,
    }

    impl LaterFirst {
        fn start(&self, item: u64) {
            self.items.update(|(started, _)| started.insert(item));
        }

        fn finish(&self, item: u64) {
            let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
            let later_ended = self
                .items
                .wait_until(
                    &|| seeddesk_test_seal::hang_guard::remaining(guard),
                    |(started, ended)| started.range(item + 1..).all(|later| ended.contains(later)),
                )
                .is_some();
            assert!(later_ended, "a later item never ended");
            self.items.update(|(_, ended)| ended.insert(item));
        }
    }

    #[test]
    fn results_arrive_in_item_order_whatever_order_the_work_finishes_in() {
        let items = (0..40_u64).collect::<Vec<_>>();
        let order = LaterFirst::default();
        let results = try_map_in_order(&items, 8, |item| {
            order.start(*item);
            order.finish(*item);
            Ok::<_, String>(item * 2)
        })
        .unwrap();
        assert_eq!(
            results,
            items.iter().map(|item| item * 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_failure_reported_is_the_one_a_sequential_loop_stops_at() {
        let items = (0..40_u64).collect::<Vec<_>>();
        for workers in [1, 2, 8, 64] {
            let order = LaterFirst::default();
            let error = try_map_in_order(&items, workers, |item| {
                // The later failure finishes before the earlier one whenever
                // the two run together.
                order.start(*item);
                order.finish(*item);
                match item {
                    31 | 17 => Err(format!("failed at {item}")),
                    _ => Ok(*item),
                }
            })
            .unwrap_err();
            assert_eq!(error, "failed at 17", "with {workers} workers");
        }
    }

    #[test]
    fn work_overlaps_up_to_the_worker_bound_and_never_beyond_it() {
        let items = (0..32).collect::<Vec<_>>();
        let running = seeddesk_wait::Shared::new(0_usize);
        let peak = AtomicUsize::new(0);
        let overlapped = AtomicBool::new(true);
        try_map_in_order(&items, 4, |item| {
            let mut now = running.lock();
            *now += 1;
            peak.fetch_max(*now, Ordering::SeqCst);
            running.notify_all();
            if *item < 4 {
                // The first four items can only finish together, which only
                // four overlapping workers can arrange. The deadline catches a
                // helper that never overlaps; it is not a judgement of speed.
                let deadline = crate::clock::Watchdog::named("test.ordered_parallel")
                    .deadline(Duration::from_secs(120));
                let bound = crate::clock::Watchdog::named("test.ordered_parallel").until(deadline);
                let (guard, met) = running.wait_until_guard(now, &bound, |now| {
                    peak.load(Ordering::SeqCst) >= 4 || *now >= 4
                });
                now = guard;
                if !met {
                    overlapped.store(false, Ordering::SeqCst);
                }
            }
            *now -= 1;
            Ok::<_, ()>(())
        })
        .unwrap();
        assert!(
            overlapped.load(Ordering::SeqCst),
            "four items never ran at once"
        );
        assert_eq!(peak.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn one_worker_or_no_items_run_on_the_calling_thread() {
        let caller = thread::current().id();
        let items = [1, 2, 3];
        try_map_in_order(&items, 1, |_| {
            assert_eq!(thread::current().id(), caller);
            Ok::<_, ()>(())
        })
        .unwrap();
        let empty: [u8; 0] = [];
        assert_eq!(
            try_map_in_order(&empty, 8, |_| Ok::<_, ()>(())).unwrap(),
            Vec::<()>::new()
        );
    }
}

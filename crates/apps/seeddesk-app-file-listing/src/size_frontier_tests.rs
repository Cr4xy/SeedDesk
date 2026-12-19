use super::*;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Sender},
    },
    thread,
};

fn frontier<T>(bound: usize) -> Frontier<T> {
    Frontier::new(NonZeroUsize::new(bound).unwrap())
}

fn accepted<T>(offer: Offer<T>) -> Token {
    match offer {
        Offer::Accepted(token) => token,
        _ => panic!("batch was not accepted"),
    }
}

fn held_jobs<T>(frontier: &Frontier<T>) -> usize {
    let state = frontier.locked();
    state
        .frontier
        .as_ref()
        .map_or(0, |batch| batch.waiting.len())
        + usize::from(state.active.is_some())
}

fn take_observed<T>(frontier: &Frontier<T>, waiting: Sender<()>) -> Option<Work<T>> {
    let mut waiting = Some(waiting);
    frontier.take_observed(|| {
        if let Some(waiting) = waiting.take() {
            waiting.send(()).unwrap();
        }
    })
}

/// Close before a scoped thread is joined on an assertion failure too.
struct Close<T>(Arc<Frontier<T>>);
impl<T> Drop for Close<T> {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[test]
fn busy_returns_every_batch_and_all_accepted_jobs_run_in_order() {
    let frontier = frontier(3);
    let token = accepted(frontier.offer(0, vec![1, 2, 3]));
    for viewport in 4..260 {
        let items = vec![viewport, viewport + 1];
        let allocation = items.as_ptr();
        let Offer::Busy(returned) = frontier.offer(0, items) else {
            panic!("an accepted frontier remains busy");
        };
        assert_eq!(returned, [viewport, viewport + 1]);
        assert_eq!(returned.as_ptr(), allocation);
        assert_eq!(held_jobs(&frontier), 3);
    }
    for item in [1, 2, 3] {
        let work = frontier.try_take().unwrap();
        assert_eq!(work.item, item);
        assert_eq!(work.generation, 0);
        assert_eq!(token.generation(), 0);
        assert!(frontier.try_take().is_none(), "only one active job");
        assert_eq!(frontier.offer(0, vec![9]), Offer::Busy(vec![9]));
        let duplicate = work.ticket.clone();
        assert_eq!(
            frontier.finish(work.ticket),
            Ok((item == 3).then(|| Drained(token.clone())))
        );
        assert_eq!(frontier.finish(duplicate), Err(Stale));
    }
    assert_eq!(held_jobs(&frontier), 0);
    assert!(frontier.try_take().is_none());
    let next = accepted(frontier.offer(0, vec![4]));
    assert_ne!(next, token);
    let work = frontier.try_take().unwrap();
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(next))));
}

#[test]
fn configured_bounds_and_empty_stale_closed_offers_preserve_admission() {
    let frontier = frontier(2);
    assert_eq!(frontier.offer(0, Vec::<u8>::new()), Offer::Empty);
    assert_eq!(held_jobs(&frontier), 0);
    assert_eq!(
        frontier.offer(0, vec![1, 2, 3]),
        Offer::Oversized(vec![1, 2, 3])
    );
    assert_eq!(frontier.offer(9, vec![1]), Offer::Stale(vec![1]));
    assert_eq!(held_jobs(&frontier), 0);
    let token = accepted(frontier.offer(0, vec![1, 2]));
    assert_eq!(frontier.offer(99, vec![]), Offer::Empty);
    assert_eq!(
        frontier.offer(0, vec![3, 4, 5]),
        Offer::Oversized(vec![3, 4, 5])
    );
    assert_eq!(frontier.offer(0, vec![3]), Offer::Busy(vec![3]));
    for item in [1, 2] {
        let work = frontier.try_take().unwrap();
        assert_eq!(work.item, item);
        assert_eq!(
            frontier.finish(work.ticket),
            Ok((item == 2).then(|| Drained(token.clone())))
        );
    }
    frontier.close();
    frontier.close();
    frontier.advance(123);
    assert_eq!(frontier.offer(0, vec![]), Offer::Empty);
    assert_eq!(frontier.offer(123, vec![4]), Offer::Closed(vec![4]));
    assert!(frontier.try_take().is_none());
    assert!(frontier.take().is_none());
}

#[test]
fn another_frontiers_or_an_earlier_jobs_ticket_cannot_finish_current_work() {
    let first = frontier(2);
    let second = frontier(1);
    let token = accepted(first.offer(0, vec![10, 20]));
    let other = accepted(second.offer(0, vec![30]));
    assert_ne!(token, other);
    let work = first.try_take().unwrap();
    let foreign = second.try_take().unwrap();
    assert_eq!(first.finish(foreign.ticket.clone()), Err(Stale));
    assert!(first.try_take().is_none());
    let duplicate = work.ticket.clone();
    assert_eq!(first.finish(work.ticket), Ok(None));
    let next = first.try_take().unwrap();
    assert_eq!(next.item, 20);
    assert_eq!(first.finish(duplicate), Err(Stale));
    assert!(first.try_take().is_none());
    assert_eq!(first.finish(next.ticket), Ok(Some(Drained(token))));
    assert_eq!(second.finish(foreign.ticket), Ok(Some(Drained(other))));
}

#[test]
fn dropping_work_never_implicitly_finishes_an_accepted_job() {
    let frontier = frontier(2);
    accepted(frontier.offer(0, vec![1, 2]));
    let work = frontier.try_take().unwrap();
    let ticket = work.ticket.clone();
    drop(work);
    assert!(frontier.try_take().is_none());
    assert_eq!(frontier.offer(0, vec![3]), Offer::Busy(vec![3]));
    // The worker owner explicitly handles failure/cancellation before settling.
    frontier.close();
    assert_eq!(frontier.finish(ticket.clone()), Ok(None));
    assert_eq!(frontier.finish(ticket), Err(Stale));
    assert_eq!(held_jobs(&frontier), 0);
}

#[test]
fn same_generation_is_a_noop_and_cancelled_tickets_do_not_drain_new_frontiers() {
    let frontier = frontier(2);
    let old = accepted(frontier.offer(0, vec![1, 2]));
    let work = frontier.try_take().unwrap();
    frontier.advance(0);
    assert_eq!(held_jobs(&frontier), 2);
    assert_eq!(frontier.offer(0, vec![3]), Offer::Busy(vec![3]));
    frontier.advance(u64::MAX);
    assert_eq!(held_jobs(&frontier), 1);
    assert_eq!(frontier.offer(0, vec![3]), Offer::Stale(vec![3]));
    let current = accepted(frontier.offer(u64::MAX, vec![7, 8]));
    assert_eq!(
        held_jobs(&frontier),
        3,
        "one new bounded frontier plus old active job"
    );
    assert!(frontier.try_take().is_none());
    let stale = work.ticket.clone();
    assert_eq!(frontier.finish(work.ticket), Ok(None));
    let work = frontier.try_take().unwrap();
    assert_eq!(work.item, 7);
    assert_eq!(work.generation, u64::MAX);
    assert_eq!(frontier.finish(stale), Err(Stale));
    assert!(frontier.try_take().is_none());
    assert_eq!(frontier.finish(work.ticket), Ok(None));
    let work = frontier.try_take().unwrap();
    assert_eq!(work.item, 8);
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(current))));
    // Reusing a generation does not reuse a frontier's identity.
    frontier.advance(0);
    let reused = accepted(frontier.offer(0, vec![9]));
    assert_ne!(old, reused);
    let work = frontier.try_take().unwrap();
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(reused))));
}

struct OnDrop(Box<dyn Fn() + Send>);
impl Drop for OnDrop {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[test]
fn cancellation_and_close_release_unstarted_items_outside_the_state_lock() {
    let frontier = Arc::new(frontier(2));
    let dropped = Arc::new(AtomicUsize::new(0));
    for close in [false, true] {
        let mut items = Vec::new();
        for _ in 0..2 {
            let weak = Arc::downgrade(&frontier);
            let dropped = Arc::clone(&dropped);
            items.push(OnDrop(Box::new(move || {
                // A destructor may reenter without deadlocking the frontier.
                assert!(weak.upgrade().unwrap().try_take().is_none());
                dropped.fetch_add(1, Ordering::Relaxed);
            })));
        }
        accepted(frontier.offer(u64::from(close), items));
        if close {
            frontier.close();
            assert_eq!(dropped.load(Ordering::Relaxed), 4);
        } else {
            frontier.advance(1);
            assert_eq!(dropped.load(Ordering::Relaxed), 2);
        }
    }
}

#[test]
fn accepted_work_before_take_needs_no_wake_to_be_remembered() {
    let frontier = frontier(1);
    let token = accepted(frontier.offer(0, vec![17]));
    let work = frontier
        .take_observed(|| panic!("work was already accepted"))
        .unwrap();
    assert_eq!(work.item, 17);
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(token))));
}

#[test]
fn an_offer_wakes_a_worker_at_the_atomic_wait_boundary() {
    let frontier = Arc::new(frontier(1));
    thread::scope(|scope| {
        let _close = Close(Arc::clone(&frontier));
        let (waiting, observed) = mpsc::channel();
        let worker = scope.spawn(|| take_observed(&frontier, waiting));
        observed.recv().unwrap();
        let token = accepted(frontier.offer(0, vec![4]));
        let work = worker.join().unwrap().unwrap();
        assert_eq!(work.item, 4);
        assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(token))));
    });
}

#[test]
fn settling_the_active_job_wakes_the_next_job_without_another_offer() {
    let frontier = Arc::new(frontier(2));
    let token = accepted(frontier.offer(0, vec![1, 2]));
    let active = frontier.try_take().unwrap();
    thread::scope(|scope| {
        let _close = Close(Arc::clone(&frontier));
        let (waiting, observed) = mpsc::channel();
        let worker = scope.spawn(|| take_observed(&frontier, waiting));
        observed.recv().unwrap();
        assert!(frontier.try_take().is_none());
        assert_eq!(frontier.finish(active.ticket), Ok(None));
        let work = worker.join().unwrap().unwrap();
        assert_eq!(work.item, 2);
        assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(token))));
    });
}

#[test]
fn old_active_completion_wakes_current_frontier_but_never_acknowledges_it() {
    let frontier = Arc::new(frontier(2));
    accepted(frontier.offer(0, vec![1, 2]));
    let active = frontier.try_take().unwrap();
    frontier.advance(9);
    let current = accepted(frontier.offer(9, vec![3]));
    thread::scope(|scope| {
        let _close = Close(Arc::clone(&frontier));
        let (waiting, observed) = mpsc::channel();
        let worker = scope.spawn(|| take_observed(&frontier, waiting));
        observed.recv().unwrap();
        assert_eq!(frontier.finish(active.ticket.clone()), Ok(None));
        let work = worker.join().unwrap().unwrap();
        assert_eq!(work.item, 3);
        assert_eq!(frontier.finish(active.ticket), Err(Stale));
        assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(current))));
    });
}

#[test]
fn closing_wakes_an_idle_worker_and_prevents_new_work() {
    let frontier = Arc::new(frontier::<u8>(1));
    thread::scope(|scope| {
        let _close = Close(Arc::clone(&frontier));
        let (waiting, observed) = mpsc::channel();
        let worker = scope.spawn(|| take_observed(&frontier, waiting));
        observed.recv().unwrap();
        frontier.close();
        assert!(worker.join().unwrap().is_none());
    });
    assert_eq!(frontier.offer(0, vec![1]), Offer::Closed(vec![1]));
}

#[test]
fn several_waiters_cannot_lose_jobs_or_hold_two_active_leases() {
    let frontier = Arc::new(frontier(3));
    thread::scope(|scope| {
        let _close = Close(Arc::clone(&frontier));
        let (waiting, observed) = mpsc::channel();
        let (finished, results) = mpsc::channel();
        let mut workers = Vec::new();
        for _ in 0..3 {
            let frontier = Arc::clone(&frontier);
            let waiting = waiting.clone();
            let finished = finished.clone();
            workers.push(scope.spawn(move || {
                finished.send(take_observed(&frontier, waiting)).unwrap();
            }));
        }
        for _ in 0..3 {
            observed.recv().unwrap();
        }
        let token = accepted(frontier.offer(0, vec![1, 2, 3]));
        for expected in [1, 2, 3] {
            let work = results.recv().unwrap().unwrap();
            assert_eq!(work.item, expected);
            assert!(frontier.try_take().is_none());
            assert_eq!(
                frontier.finish(work.ticket),
                Ok((expected == 3).then(|| Drained(token.clone())))
            );
        }
        for worker in workers {
            worker.join().unwrap();
        }
    });
}

#[test]
fn deferred_jobs_run_after_the_rest_of_their_batch_in_their_own_order() {
    let frontier = frontier(5);
    let token = accepted(frontier.offer(0, vec![1, 2, 3, 4, 5]));
    let work = frontier.try_take().unwrap();
    let returned = work.ticket.clone();
    let mut work = frontier.defer(work, |item| item % 2 == 1).unwrap();
    assert_eq!(frontier.finish(returned), Err(Stale));
    for item in [2, 4, 1, 3] {
        assert_eq!(work.item, item);
        assert!(frontier.try_take().is_none(), "only one active job");
        assert_eq!(frontier.finish(work.ticket), Ok(None));
        work = frontier.try_take().unwrap();
    }
    assert_eq!(work.item, 5);
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(token))));
}

#[test]
fn a_cancelled_batch_makes_room_for_another_and_is_no_longer_held_by_its_job() {
    let frontier = frontier(2);
    let old = accepted(frontier.offer(0, vec![1, 2]));
    let work = frontier.try_take().unwrap();
    assert!(frontier.holds(&work.ticket));
    frontier.cancel(&old);
    assert!(!frontier.holds(&work.ticket));
    let current = accepted(frontier.offer(0, vec![3]));
    frontier.cancel(&old);
    assert!(frontier.try_take().is_none(), "the old job is still active");
    assert!(
        frontier.defer(work, |_| true).is_none(),
        "a cancelled job is not put back"
    );
    let work = frontier.try_take().unwrap();
    assert_eq!(work.item, 3);
    assert!(frontier.holds(&work.ticket));
    assert_eq!(frontier.finish(work.ticket), Ok(Some(Drained(current))));
}

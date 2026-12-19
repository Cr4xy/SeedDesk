//! LIFO background work queue so currently visible screen items (e.g., scrolled photo grids)
//! preempt older scrolled-past batches without discarding them for scroll-back.

use std::sync::{Condvar, Mutex, PoisonError};

pub struct Queue<T> {
    waiting: Mutex<Waiting<T>>,
    ready: Condvar,
}

struct Waiting<T> {
    jobs: Vec<T>,
    closed: bool,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Queue<T> {
    pub fn new() -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                jobs: Vec::new(),
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    /// Pushes a single item ahead of all queued work; test-only because production windows always
    /// submit a full screenful via push_all.
    #[cfg(any(test, feature = "test-support"))]
    pub fn push(&self, job: T) {
        let mut waiting = self.locked();
        if waiting.closed {
            return;
        }
        waiting.jobs.push(job);
        self.ready.notify_one();
    }

    /// Pushes a screenful batch so its items are taken top-down (FIFO within the batch) while the
    /// latest batch still preempts earlier batches.
    pub fn push_all(&self, jobs: Vec<T>) {
        let mut waiting = self.locked();
        if waiting.closed {
            return;
        }
        let count = jobs.len();
        waiting.jobs.extend(jobs.into_iter().rev());
        for _ in 0..count {
            self.ready.notify_one();
        }
    }

    /// Takes the newest queued job, blocking until available; returns None only after close() and
    /// all remaining items are drained, ending consumer threads.
    pub fn take(&self) -> Option<T> {
        let mut waiting = self.locked();
        loop {
            if let Some(job) = waiting.jobs.pop() {
                return Some(job);
            }
            if waiting.closed {
                return None;
            }
            waiting = self
                .ready
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Closes the queue and wakes waiting consumers to exit after draining; test-only since window
    /// threads live for the window's lifetime.
    #[cfg(any(test, feature = "test-support"))]
    pub fn close(&self) {
        let mut waiting = self.locked();
        waiting.closed = true;
        self.ready.notify_all();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn waiting(&self) -> usize {
        self.locked().jobs.len()
    }

    /// A thread that panicked while holding this left a queue that is still a
    /// list of work, so the panic is not passed on to everything else.
    fn locked(&self) -> std::sync::MutexGuard<'_, Waiting<T>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::Queue;
    use std::sync::Arc;

    #[test]
    fn the_newest_work_is_taken_first() {
        let queue = Queue::new();
        queue.push(1);
        queue.push(2);
        assert_eq!(queue.waiting(), 2);
        assert_eq!(queue.take(), Some(2));
        assert_eq!(queue.take(), Some(1));
    }

    #[test]
    fn one_batch_is_taken_in_the_order_it_was_given() {
        let queue = Queue::new();
        queue.push_all(vec![1, 2, 3]);
        assert_eq!(queue.take(), Some(1), "the top of the screen comes first");
        assert_eq!(queue.take(), Some(2));
        queue.push_all(vec![7, 8]);
        assert_eq!(queue.take(), Some(7));
        assert_eq!(queue.take(), Some(8));
        assert_eq!(queue.take(), Some(3));
    }

    #[test]
    fn a_closed_queue_ends_what_is_waiting_on_it_once_it_is_empty() {
        let queue = Queue::new();
        queue.push(1);
        queue.close();
        assert_eq!(queue.take(), Some(1), "what was asked for is still done");
        assert_eq!(queue.take(), None);
        queue.push(2);
        assert_eq!(queue.take(), None, "and nothing more is taken on");
    }

    #[test]
    fn a_thread_waiting_on_an_empty_queue_is_woken_by_work_and_by_closing() {
        let queue = Arc::new(Queue::new());
        let taking = Arc::clone(&queue);
        let waiter = std::thread::spawn(move || {
            let mut taken = Vec::new();
            while let Some(job) = taking.take() {
                taken.push(job);
            }
            taken
        });
        for job in 0..8 {
            queue.push(job);
        }
        queue.close();
        let taken = waiter.join().expect("the thread ends");
        assert!(!taken.is_empty(), "a waiting thread was woken by the work");
    }
}

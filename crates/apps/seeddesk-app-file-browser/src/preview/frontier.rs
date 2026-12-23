//! What the preview threads still have to read: never more than is on screen,
//! because each offer drops what was scrolled past before it was taken, and
//! nothing for a folder the window has left, because a reading already under
//! way for it is woken and given up.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use super::{Job, LookTicket};
use crate::wait::Wake;

pub struct Frontier {
    /// The window's reading; a job of any other is nobody's question.
    current: Arc<AtomicU64>,
    closed: AtomicBool,
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Job>,
    /// What each thread is busy with, so it can be woken out of a wait.
    under_way: Vec<Arc<Errand>>,
}

/// One job being read: whether anybody still wants it, and what wakes its
/// thread when nobody does.
#[derive(Debug)]
pub(crate) struct Errand {
    generation: u64,
    look: Option<LookTicket>,
    /// Absent only when the process had no descriptor left for it; the
    /// reading then ends at its own deadline.
    woken: Option<Wake>,
}

impl Frontier {
    pub fn new(current: Arc<AtomicU64>) -> Self {
        Self {
            current,
            closed: AtomicBool::new(false),
            state: Mutex::default(),
            ready: Condvar::new(),
        }
    }

    /// Put `jobs` first, keep of what still waits only what is `shown`, and
    /// wake every reading nobody wants any more. Answers with the jobs of the
    /// folder still open that were dropped, so they can be asked for again
    /// when they come back into view.
    pub fn show(&self, jobs: Vec<Job>, shown: impl Fn(&Job) -> bool) -> Vec<Job> {
        let mut state = self.locked();
        for errand in &state.under_way {
            if self.given_up(errand) {
                if let Some(woken) = &errand.woken {
                    let _ = woken.wake();
                }
            }
        }
        if self.closed.load(Ordering::Relaxed) || (jobs.is_empty() && state.waiting.is_empty()) {
            return jobs;
        }
        let current = self.current.load(Ordering::Relaxed);
        let mut dropped = Vec::new();
        let mut waiting: VecDeque<Job> = jobs.into();
        for job in state.waiting.drain(..) {
            if job.generation != current {
                continue;
            }
            match &job.look {
                Some(ticket) if ticket.withdrawn() => {}
                Some(_) => waiting.push_back(job),
                None if shown(&job) => waiting.push_back(job),
                None => dropped.push(job),
            }
        }
        state.waiting = waiting;
        self.ready.notify_all();
        dropped
    }

    /// The next job somebody still wants, waiting for one; `None` once the
    /// window has closed.
    pub(crate) fn take(&self) -> Option<(Job, Arc<Errand>)> {
        let mut state = self.locked();
        loop {
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            while let Some(job) = state.waiting.pop_front() {
                let errand = Errand {
                    generation: job.generation,
                    look: job.look.clone(),
                    woken: None,
                };
                if self.given_up(&errand) {
                    continue;
                }
                let errand = Arc::new(Errand {
                    woken: Wake::new().ok(),
                    ..errand
                });
                state.under_way.push(Arc::clone(&errand));
                return Some((job, errand));
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn finish(&self, errand: &Arc<Errand>) {
        self.locked()
            .under_way
            .retain(|held| !Arc::ptr_eq(held, errand));
    }

    pub(crate) fn given_up(&self, errand: &Errand) -> bool {
        self.closed.load(Ordering::Relaxed)
            || errand.generation != self.current.load(Ordering::Relaxed)
            || errand.look.as_ref().is_some_and(LookTicket::withdrawn)
    }

    /// The window is going: nothing more is taken and what is being read is
    /// given up.
    pub fn close(&self) {
        let mut state = self.locked();
        self.closed.store(true, Ordering::Relaxed);
        state.waiting.clear();
        for errand in &state.under_way {
            if let Some(woken) = &errand.woken {
                let _ = woken.wake();
            }
        }
        self.ready.notify_all();
    }

    fn locked(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Errand {
    pub(crate) fn woken(&self) -> Option<&Wake> {
        self.woken.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Stamp;
    use crate::wait::{ready, Interest, Now};
    use std::os::fd::AsFd;

    fn job(name: &str, generation: u64) -> Job {
        Job {
            stamp: Stamp::unrevised(format!("/folder/{name}").into(), 1),
            generation,
            look: None,
            whole: true,
        }
    }

    fn names(jobs: &[Job]) -> Vec<String> {
        jobs.iter()
            .map(|job| job.stamp.path.file_name().unwrap().to_string_lossy().into())
            .collect()
    }

    fn waiting(frontier: &Frontier) -> Vec<String> {
        names(
            &frontier
                .locked()
                .waiting
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn what_was_scrolled_past_is_dropped_before_it_is_read() {
        let frontier = Frontier::new(Arc::new(AtomicU64::new(1)));
        assert!(frontier
            .show(vec![job("a", 1), job("b", 1), job("c", 1)], |_| true)
            .is_empty());
        let dropped = frontier.show(vec![job("d", 1)], |job| job.stamp.path.ends_with("c"));
        assert_eq!(names(&dropped), ["a", "b"], "and can be asked for again");
        assert_eq!(waiting(&frontier), ["d", "c"], "the newest is read first");
        let (taken, errand) = frontier.take().unwrap();
        assert_eq!(names(&[taken]), ["d"]);
        frontier.finish(&errand);
        assert!(frontier.locked().under_way.is_empty());
    }

    #[test]
    fn leaving_a_folder_wakes_its_reading_and_forgets_the_rest() {
        let current = Arc::new(AtomicU64::new(1));
        let frontier = Frontier::new(Arc::clone(&current));
        frontier.show(vec![job("a", 1), job("b", 1)], |_| true);
        let (_, errand) = frontier.take().unwrap();
        let woken = || ready(errand.woken().unwrap().as_fd(), Interest::Readable, &Now).unwrap();
        frontier.show(Vec::new(), |_| true);
        assert!(!frontier.given_up(&errand) && !woken());
        current.store(2, Ordering::Relaxed);
        let dropped = frontier.show(vec![job("c", 2)], |_| true);
        assert!(frontier.given_up(&errand) && woken());
        assert!(dropped.is_empty(), "nobody asks again for the folder left");
        assert_eq!(waiting(&frontier), ["c"]);
    }

    #[test]
    fn a_look_outlives_scrolling_and_ends_when_it_is_withdrawn() {
        let frontier = Frontier::new(Arc::new(AtomicU64::new(1)));
        let ticket = LookTicket::default();
        let look = Job {
            look: Some(ticket.clone()),
            ..job("photo", 1)
        };
        frontier.show(vec![look.clone()], |_| true);
        assert!(frontier.show(vec![job("a", 1)], |_| false).is_empty());
        assert_eq!(waiting(&frontier), ["a", "photo"]);
        ticket.withdraw();
        let dropped = frontier.show(Vec::new(), |_| true);
        assert!(dropped.is_empty());
        assert_eq!(waiting(&frontier), ["a"]);
    }

    #[test]
    fn closing_ends_every_thread_and_every_reading() {
        let frontier = Arc::new(Frontier::new(Arc::new(AtomicU64::new(1))));
        frontier.show(vec![job("a", 1), job("b", 1)], |_| true);
        let (_, errand) = frontier.take().unwrap();
        let taking = {
            let frontier = Arc::clone(&frontier);
            std::thread::spawn(move || while frontier.take().is_some() {})
        };
        frontier.close();
        taking.join().unwrap();
        assert!(frontier.given_up(&errand));
        assert!(ready(errand.woken().unwrap().as_fd(), Interest::Readable, &Now).unwrap());
        assert!(frontier.take().is_none());
    }
}

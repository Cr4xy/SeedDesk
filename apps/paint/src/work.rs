//! Paint's finite work lanes. A blocked operation keeps its admission; newer
//! requests replace one pending request and never start a second worker.
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, WorkerReply};
use std::sync::Arc;

/// Brings the window's event loop round once a worker has finished.
pub type Wake = Arc<dyn Fn() + Send + Sync>;
/// How a test finishes the work itself.
#[cfg(test)]
pub type Executor<J, R> = Box<dyn FnMut(J) -> std::sync::mpsc::Receiver<R>>;

pub struct Lane<J, R> {
    lane: OwnedWorkLane<R>,
    work: fn(J) -> R,
    pending: Option<J>,
    active: Option<J>,
    /// Ordinary app fixtures finish each request at once. Tests of admission
    /// and completion replace this with a held channel, without scheduling or
    /// sleeps, and one of the worker itself takes it away.
    #[cfg(test)]
    pub executor: Option<Executor<J, R>>,
}
impl<J: Clone + Send + 'static, R: Send + 'static> Lane<J, R> {
    pub fn new(work: fn(J) -> R) -> Self {
        Self {
            lane: OwnedWorkLane::default(),
            work,
            pending: None,
            active: None,
            #[cfg(test)]
            executor: Some(Box::new(move |job| {
                let (send, receive) = std::sync::mpsc::channel();
                let _ = send.send(work(job));
                receive
            })),
        }
    }
    /// Have what is started from now on call `wake` once its result can be polled, or once it
    /// stopped without one.
    pub fn wake_with(&mut self, wake: &Wake) {
        self.lane.wake_with(Arc::clone(wake));
    }
    pub fn submit(&mut self, job: J) {
        if self.lane.work.is_busy() {
            self.pending = Some(job);
        } else {
            self.start(job);
        }
    }
    fn start(&mut self, job: J) {
        self.active = Some(job.clone());
        #[cfg(test)]
        if let Some(executor) = &mut self.executor {
            self.lane
                .work
                .start_foreground(|| executor(job))
                .expect("idle work lane");
            return;
        }
        let work = self.work;
        let started = self.lane.start(false, move || work(job));
        debug_assert!(started, "idle work lane");
    }
    pub fn discard_pending(&mut self) {
        self.pending = None;
    }
    /// The request being worked on now.
    pub fn active(&self) -> Option<&J> {
        self.active.as_ref()
    }
    pub fn busy(&self) -> bool {
        self.lane.work.is_busy() || self.pending.is_some()
    }
    pub fn poll(&mut self) -> Option<(J, Result<R, crate::messages::Notice>)> {
        let received = self.lane.work.try_receive()?;
        let (result, completion) = match received.reply {
            WorkerReply::Answer(answer) => (Ok(answer), Completion::Succeeded),
            WorkerReply::Disconnected => (
                Err(crate::messages::notice(
                    "The picture operation stopped before it finished.",
                    &[],
                )),
                Completion::Failed,
            ),
        };
        self.lane
            .work
            .accept(&received.token, completion)
            .expect("owned completion");
        let completed = self.active.take().expect("active work identity");
        if let Some(job) = self.pending.take() {
            self.start(job);
        }
        Some((completed, result))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_withheld_worker_admits_only_the_latest_pending_request() {
        let mut lane = Lane::new(|value: i32| value);
        let requests = crate::test_support::hold_work(&mut lane);
        lane.submit(1);
        lane.submit(2);
        lane.submit(3);
        assert_eq!(requests.borrow().len(), 1);
        assert!(lane.busy());
        assert!(lane.poll().is_none());
        requests.borrow()[0].1.send(1).unwrap();
        assert_eq!(lane.poll(), Some((1, Ok(1))));
        assert_eq!(requests.borrow()[1].0, 3);
        requests.borrow()[1].1.send(3).unwrap();
        assert_eq!(lane.poll(), Some((3, Ok(3))));
        assert!(!lane.busy());
    }

    #[test]
    fn a_finished_worker_wakes_the_window_when_its_answer_can_be_read() {
        // A panic ends a worker as surely as an answer does, and is heard of as soon.
        for (job, answer) in [(4, Some(8)), (-1, None)] {
            let mut lane = Lane::new(|value: i32| {
                assert!(value >= 0, "a worker that stops without an answer");
                value * 2
            });
            lane.executor = None;
            let (rang, rings) = std::sync::mpsc::channel();
            let wake: Wake = Arc::new(move || {
                let _ = rang.send(());
            });
            lane.wake_with(&wake);
            lane.submit(job);
            rings.recv().expect("the worker rings before it is gone");
            let (done, result) = lane.poll().expect("what it rang for is there");
            assert_eq!(done, job);
            assert_eq!(result.ok(), answer);
            assert!(!lane.busy());
        }
    }
}

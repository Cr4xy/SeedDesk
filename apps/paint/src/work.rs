//! Paint's finite work lanes. A blocked operation keeps its admission; newer
//! requests replace one pending request and never start a second worker.
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot, WorkerReply};
use std::sync::mpsc::{self, Receiver};

pub struct Lane<J, R> {
    slot: OwnedWorkSlot<R>,
    pending: Option<J>,
    active: Option<J>,
    pub executor: Box<dyn FnMut(J) -> Receiver<R>>,
}
impl<J: Clone + Send + 'static, R: Send + 'static> Lane<J, R> {
    pub fn new(work: fn(J) -> R) -> Self {
        Self {
            slot: OwnedWorkSlot::default(),
            pending: None,
            active: None,
            executor: Box::new(move |job| {
                let (send, receive) = mpsc::channel();
                #[cfg(not(test))]
                let _ = std::thread::Builder::new()
                    .name("paint-work".into())
                    .spawn(move || {
                        let _ = send.send(work(job));
                    });
                // Ordinary app fixtures explicitly finish this request. Tests
                // of admission and completion replace this executor with a
                // held channel, without scheduling or sleeps.
                #[cfg(test)]
                let _ = send.send(work(job));
                receive
            }),
        }
    }
    pub fn submit(&mut self, job: J) {
        if self.slot.is_busy() {
            self.pending = Some(job);
        } else {
            self.start(job);
        }
    }
    fn start(&mut self, job: J) {
        self.active = Some(job.clone());
        let executor = &mut self.executor;
        self.slot
            .start_foreground(|| executor(job))
            .expect("idle work lane");
    }
    pub fn discard_pending(&mut self) {
        self.pending = None;
    }
    pub fn take_pending(&mut self) -> Option<J> {
        self.pending.take()
    }
    pub fn busy(&self) -> bool {
        self.slot.is_busy() || self.pending.is_some()
    }
    pub fn poll(&mut self) -> Option<(J, Result<R, crate::messages::Notice>)> {
        self.poll_with(|_, _, _| {})
    }
    /// [`Self::poll`], letting `adjust` change the waiting request from what
    /// the finished one did, before the waiting one starts.
    pub fn poll_with(
        &mut self,
        adjust: impl FnOnce(&J, &Result<R, crate::messages::Notice>, &mut J),
    ) -> Option<(J, Result<R, crate::messages::Notice>)> {
        let received = self.slot.try_receive()?;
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
        self.slot
            .accept(&received.token, completion)
            .expect("owned completion");
        let completed = self.active.take().expect("active work identity");
        if let Some(mut job) = self.pending.take() {
            adjust(&completed, &result, &mut job);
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
}

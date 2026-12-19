//! Owns one finite app worker and its accepted foreground result; dropping an observer channel does
//! not cancel the thread, so observations must stay read-only.
//! OwnedWorkLane runs an admitted finite job and wakes the app on reply.

use serde::{Deserialize, Serialize};
use std::sync::{
    mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    Arc,
};
use std::time::Duration;

#[cfg(any(test, feature = "test-support"))]
pub use crate::retirement::finish_retirements_for_test;
pub use crate::retirement::retire;
#[cfg(any(test, feature = "test-support"))]
pub use crate::retirement::retire_with_failed_start_for_test;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    Pending,
    Succeeded,
    Failed,
    NeedsInput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSnapshot {
    pub identity: String,
    pub state: WorkState,
}

/// Retains finite worker threads for the whole app run and reaps only finished threads during
/// admission.
/// Call finish only after the shell and all windows exit; dropping a window never waits for active
/// work.
#[derive(Clone, Default)]
pub struct RunWorkers(std::rc::Rc<std::cell::RefCell<Vec<std::thread::JoinHandle<()>>>>);

impl RunWorkers {
    pub fn spawn<R: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> R + Send + 'static,
    ) -> std::io::Result<Receiver<R>> {
        self.spawn_reaping(name, work, std::thread::JoinHandle::is_finished)
    }

    fn spawn_reaping<R: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> R + Send + 'static,
        finished: impl FnMut(&std::thread::JoinHandle<()>) -> bool,
    ) -> std::io::Result<Receiver<R>> {
        self.reap_finished(finished);
        let (sent, received) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let answer = work();
                let _ = sent.send(answer);
            })?;
        self.0.borrow_mut().push(worker);
        Ok(received)
    }

    fn reap_finished(&self, mut finished: impl FnMut(&std::thread::JoinHandle<()>) -> bool) {
        let mut held = self.0.borrow_mut();
        let mut at = 0;
        while at < held.len() {
            if finished(&held[at]) {
                let _ = held.swap_remove(at).join();
            } else {
                at += 1;
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn retained_for_test(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn finish(self) {
        for worker in self.0.borrow_mut().drain(..) {
            let _ = worker.join();
        }
    }
}

/// Hands a stopped worker thread to the cleanup worker instead of joining on a window thread when
/// it may be in an uninterruptible bounded step (e.g., bus handshake).
/// Falls back to joining inline (logged once) if the cleanup worker cannot run.
pub fn retire_join<T: Send + 'static>(worker: std::thread::JoinHandle<T>) {
    struct Join<T>(Option<std::thread::JoinHandle<T>>);
    impl<T> Drop for Join<T> {
        fn drop(&mut self) {
            if let Some(worker) = self.0.take() {
                let _ = worker.join();
            }
        }
    }
    retire(Join(Some(worker)));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionError {
    Busy,
    IdentityExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Succeeded,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionError {
    ForeignToken,
    StaleToken,
    DisconnectedCannotSucceed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Foreground(u64),
    Observation,
}

#[derive(Debug)]
pub enum WorkerReply<R> {
    Answer(R),
    Disconnected,
}

/// An exact delivered reply, retained until the app accepts or rejects it.
/// Dropping this token cannot finish the work or admit another worker.
#[derive(Debug)]
pub struct CompletionToken {
    slot: Arc<()>,
    request: Arc<()>,
    origin: Origin,
}

impl CompletionToken {
    pub fn is_observation(&self) -> bool {
        self.origin == Origin::Observation
    }
}

#[must_use = "apply or reject the reply before accepting its token"]
#[derive(Debug)]
pub struct Received<R> {
    pub token: CompletionToken,
    pub reply: WorkerReply<R>,
}

enum Active<R> {
    Starting {
        origin: Origin,
    },
    Pending {
        origin: Origin,
        request: Arc<()>,
        receiver: Receiver<R>,
        /// A reply [`OwnedWorkSlot::wait_for_reply`] waited for, kept for
        /// [`OwnedWorkSlot::try_receive`] to take.
        arrived: Option<WorkerReply<R>>,
    },
    Delivered {
        origin: Origin,
        request: Arc<()>,
        disconnected: bool,
    },
}

impl<R> Active<R> {
    fn origin(&self) -> Origin {
        match self {
            Self::Starting { origin }
            | Self::Pending { origin, .. }
            | Self::Delivered { origin, .. } => *origin,
        }
    }
}

/// Slot holding one foreground request or discardable read-only observation; received replies stay
/// Pending until accept runs after model acceptance.
/// Cached acks of unfinished remote work are not terminal results and need their own continuation
/// boundary.
pub struct OwnedWorkSlot<R> {
    identity: Arc<()>,
    next: u64,
    active: Option<Active<R>>,
    foreground: Option<WorkSnapshot>,
}

impl<R> Default for OwnedWorkSlot<R> {
    fn default() -> Self {
        Self {
            identity: Arc::new(()),
            next: 0,
            active: None,
            foreground: None,
        }
    }
}

impl<R> OwnedWorkSlot<R> {
    pub fn is_busy(&self) -> bool {
        self.active.is_some()
    }

    pub fn is_observation(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.origin() == Origin::Observation)
    }

    pub fn foreground_work(&self) -> Option<&WorkSnapshot> {
        self.foreground.as_ref()
    }

    /// Admit before starting the worker. Only an undelivered observer may be
    /// discarded; a delivered reply still belongs to the app applying it.
    pub fn start_foreground(
        &mut self,
        start: impl FnOnce() -> Receiver<R>,
    ) -> Result<(), AdmissionError> {
        if self.active.as_ref().is_some_and(|active| {
            !matches!(
                active,
                Active::Pending {
                    origin: Origin::Observation,
                    ..
                }
            )
        }) {
            return Err(AdmissionError::Busy);
        }
        let identity = self
            .next
            .checked_add(1)
            .ok_or(AdmissionError::IdentityExhausted)?;
        self.next = identity;
        self.foreground = Some(WorkSnapshot {
            identity: identity.to_string(),
            state: WorkState::Pending,
        });
        self.start(Origin::Foreground(identity), start);
        Ok(())
    }

    /// Run an app-owned read only while idle, preserving the foreground receipt.
    pub fn start_observation(
        &mut self,
        start: impl FnOnce() -> Receiver<R>,
    ) -> Result<(), AdmissionError> {
        if self.is_busy() {
            return Err(AdmissionError::Busy);
        }
        self.start(Origin::Observation, start);
        Ok(())
    }

    fn start(&mut self, origin: Origin, start: impl FnOnce() -> Receiver<R>) {
        // Set Starting before calling start() so a caught startup panic leaves the slot occupied
        // instead of reopening admission.
        self.active = Some(Active::Starting { origin });
        let receiver = start();
        self.active = Some(Active::Pending {
            origin,
            request: Arc::new(()),
            receiver,
            arrived: None,
        });
    }

    pub fn wait_for_reply(&mut self, timeout: Duration) -> bool {
        let Some(Active::Pending {
            receiver, arrived, ..
        }) = self.active.as_mut()
        else {
            return false;
        };
        if arrived.is_none() {
            *arrived = match receiver.recv_timeout(timeout) {
                Ok(reply) => Some(WorkerReply::Answer(reply)),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(WorkerReply::Disconnected),
            };
        }
        arrived.is_some()
    }

    /// Take one reply without releasing admission or publishing completion.
    pub fn try_receive(&mut self) -> Option<Received<R>> {
        let Active::Pending {
            origin,
            request,
            receiver,
            arrived,
        } = self.active.as_mut()?
        else {
            return None;
        };
        let reply = match arrived.take() {
            Some(reply) => reply,
            None => match receiver.try_recv() {
                Ok(reply) => WorkerReply::Answer(reply),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => WorkerReply::Disconnected,
            },
        };
        let token = CompletionToken {
            slot: Arc::clone(&self.identity),
            request: Arc::clone(request),
            origin: *origin,
        };
        self.active = Some(Active::Delivered {
            origin: token.origin,
            request: Arc::clone(&token.request),
            disconnected: matches!(&reply, WorkerReply::Disconnected),
        });
        Some(Received { token, reply })
    }

    /// Finish only the delivered request whose result the app just installed
    /// or rejected. Neither a foreign token nor a reused token mutates state.
    pub fn accept(
        &mut self,
        token: &CompletionToken,
        completion: Completion,
    ) -> Result<(), CompletionError> {
        if !Arc::ptr_eq(&self.identity, &token.slot) {
            return Err(CompletionError::ForeignToken);
        }
        let Some(Active::Delivered {
            request,
            disconnected,
            ..
        }) = &self.active
        else {
            return Err(CompletionError::StaleToken);
        };
        if !Arc::ptr_eq(request, &token.request) {
            return Err(CompletionError::StaleToken);
        }
        if *disconnected && completion == Completion::Succeeded {
            return Err(CompletionError::DisconnectedCannotSucceed);
        }
        if let Origin::Foreground(identity) = token.origin {
            self.foreground = Some(WorkSnapshot {
                identity: identity.to_string(),
                state: match completion {
                    Completion::Succeeded => WorkState::Succeeded,
                    Completion::Failed => WorkState::Failed,
                },
            });
        }
        self.active = None;
        Ok(())
    }
}

/// Owned work slot paired with a named worker and event-loop wake; dropping discards the receiver
/// without cancelling/joining the worker (observations must be read-only).
/// A stopped or unstartable worker delivers Disconnected and wakes the app via the normal
/// completion path.
pub struct OwnedWorkLane<R> {
    pub work: OwnedWorkSlot<R>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl<R> Default for OwnedWorkLane<R> {
    fn default() -> Self {
        Self {
            work: OwnedWorkSlot::default(),
            wake: Arc::new(|| {}),
        }
    }
}

impl<R: Send + 'static> OwnedWorkLane<R> {
    /// Sets the event-loop wake for subsequently admitted workers (already admitted workers keep
    /// their captured callback).
    /// Runs once a reply arrives or the channel closes, including on panic or spawn refusal.
    pub fn wake_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = wake;
    }

    /// Admits a finite job when idle (observer=true for discardable read-only work, false for
    /// foreground work whose side effects finish even if dropped).
    /// Returns false only when busy; a spawn refusal still admits and delivers
    /// WorkerReply::Disconnected with a wake.
    pub fn start(&mut self, observer: bool, job: impl FnOnce() -> R + Send + 'static) -> bool {
        self.start_with_spawner(observer, job, |worker| {
            std::thread::Builder::new()
                .name("app-worker".into())
                .spawn(worker)
                .map(|_| ())
        })
    }

    /// As `start`, retaining the finite thread in the application's run owner.
    /// The run owner joins it only after every window and the shell have exited;
    /// dropping a page still never waits or cancels an accepted side effect.
    pub fn start_owned(
        &mut self,
        observer: bool,
        workers: &RunWorkers,
        job: impl FnOnce() -> R + Send + 'static,
    ) -> bool {
        self.start_with_spawner(observer, job, |worker| {
            workers.spawn("app-worker", worker).map(drop)
        })
    }

    fn start_with_spawner(
        &mut self,
        observer: bool,
        job: impl FnOnce() -> R + Send + 'static,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> bool {
        let wake = Arc::clone(&self.wake);
        let start = move || {
            let (send, receive) = std::sync::mpsc::channel();
            let failed_wake = Arc::clone(&wake);
            let worker = Box::new(move || {
                let reply = ReplyWake {
                    send: Some(send),
                    wake,
                };
                let result = job();
                let _ = reply
                    .send
                    .as_ref()
                    .expect("an active reply channel")
                    .send(result);
            });
            if let Err(error) = spawn(worker) {
                eprintln!("cannot start app worker: {error}");
                failed_wake();
            }
            receive
        };
        if observer {
            self.work.start_observation(start)
        } else {
            self.work.start_foreground(start)
        }
        .is_ok()
    }
}

struct ReplyWake<R> {
    send: Option<std::sync::mpsc::Sender<R>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl<R> Drop for ReplyWake<R> {
    fn drop(&mut self) {
        // An unwind must close the reply channel before the app handles its
        // wake, otherwise it can observe neither an answer nor a disconnect.
        drop(self.send.take());
        (self.wake)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_worker_wake_always_observes_an_answer_or_a_closed_reply_channel() {
        for answer in [None, Some(7_u32)] {
            let (send, receive) = mpsc::channel();
            let receive = std::sync::Mutex::new(receive);
            let (observed, result) = mpsc::channel();
            let reply = ReplyWake {
                send: Some(send),
                wake: Arc::new(move || {
                    observed.send(receive.lock().unwrap().try_recv()).unwrap();
                }),
            };
            if let Some(answer) = answer {
                reply.send.as_ref().unwrap().send(answer).unwrap();
            }
            drop(reply);
            assert_eq!(
                result.recv().unwrap(),
                answer.ok_or(TryRecvError::Disconnected)
            );
        }
    }

    #[test]
    fn owned_lane_wakes_for_answers_panics_and_spawn_failures() {
        for observer in [false, true] {
            let mut lane = OwnedWorkLane::default();
            let (wake, woken) = mpsc::channel();
            lane.wake_with(Arc::new(move || {
                let _ = wake.send(());
            }));
            assert!(lane.start(observer, || 7_u32));
            woken.recv().unwrap();
            assert!(lane.work.wait_for_reply(Duration::MAX));
            let received = lane.work.try_receive().unwrap();
            assert_eq!(received.token.is_observation(), observer);
            assert!(matches!(received.reply, WorkerReply::Answer(7)));
            assert!(lane.work.is_busy());
            lane.work
                .accept(&received.token, Completion::Succeeded)
                .unwrap();

            assert!(lane.start(observer, || panic!("injected worker panic")));
            woken.recv().unwrap();
            assert!(lane.work.wait_for_reply(Duration::MAX));
            let received = lane.work.try_receive().unwrap();
            assert!(matches!(received.reply, WorkerReply::Disconnected));
            lane.work
                .accept(&received.token, Completion::Failed)
                .unwrap();

            assert!(lane.start_with_spawner(
                observer,
                || panic!("a refused job never runs"),
                |worker| {
                    drop(worker);
                    Err(std::io::Error::other("injected spawn refusal"))
                }
            ));
            woken.recv().unwrap();
            let received = lane.work.try_receive().unwrap();
            assert!(matches!(received.reply, WorkerReply::Disconnected));
            lane.work
                .accept(&received.token, Completion::Failed)
                .unwrap();
            assert!(!lane.work.is_busy());
        }
    }

    #[test]
    fn run_workers_probe_counts_registered_threads_until_finish_joins_them() {
        let workers = RunWorkers::default();
        assert_eq!(workers.retained_for_test(), 0);
        let witness = workers.clone();
        let (release, held) = mpsc::channel();
        let answer = workers
            .spawn("held test work", move || held.recv().unwrap())
            .unwrap();
        assert_eq!(witness.retained_for_test(), 1);
        release.send(7).unwrap();
        workers.finish();
        assert_eq!(answer.recv().unwrap(), 7);
        assert_eq!(witness.retained_for_test(), 0);
    }

    #[test]
    fn new_work_reaps_finished_handles_and_keeps_a_live_worker_registered() {
        let workers = RunWorkers::default();
        let (released, waiting) = mpsc::channel();
        let answer = workers
            .spawn("held retirement witness", move || waiting.recv().unwrap())
            .unwrap();
        let finished = std::thread::spawn(|| {});
        let terminal = finished.thread().id();
        workers.0.borrow_mut().push(finished);
        assert_eq!(workers.retained_for_test(), 2);
        // Control the terminal observation without racing thread teardown.
        // The live worker remains blocked; joining the terminal worker here
        // proves the admission owns its cleanup before retaining new work.
        let second = workers
            .spawn_reaping(
                "next registered work",
                || 7,
                |worker| worker.thread().id() == terminal,
            )
            .unwrap();
        assert_eq!(workers.retained_for_test(), 2);
        released.send(3).unwrap();
        workers.finish();
        assert_eq!(answer.recv().unwrap(), 3);
        assert_eq!(second.recv().unwrap(), 7);
    }

    fn foreground(slot: &mut OwnedWorkSlot<u32>, value: u32) -> Received<u32> {
        let (send, receive) = mpsc::channel();
        slot.start_foreground(|| receive).unwrap();
        send.send(value).unwrap();
        slot.try_receive().unwrap()
    }

    #[test]
    fn foreground_discards_only_the_observers_answer_even_if_already_queued() {
        for queued in [false, true] {
            let mut slot = OwnedWorkSlot::default();
            let (old_send, old_receive) = mpsc::channel();
            slot.start_observation(|| old_receive).unwrap();
            if queued {
                old_send.send(3).unwrap();
            }
            let (send, receive) = mpsc::channel();
            slot.start_foreground(|| receive).unwrap();
            assert!(old_send.send(4).is_err());
            assert!(slot.try_receive().is_none());
            send.send(7).unwrap();
            let received = slot.try_receive().unwrap();
            assert!(matches!(received.reply, WorkerReply::Answer(7)));
            assert!(!received.token.is_observation());
            assert_eq!(slot.foreground_work().unwrap().state, WorkState::Pending);
            slot.accept(&received.token, Completion::Succeeded).unwrap();
            assert_eq!(slot.foreground_work().unwrap().state, WorkState::Succeeded);
        }
    }

    #[test]
    fn a_reply_waited_for_is_kept_for_the_app_to_take() {
        let mut slot = OwnedWorkSlot::default();
        assert!(!slot.wait_for_reply(Duration::ZERO), "nothing is pending");
        let (send, receive) = mpsc::channel();
        slot.start_foreground(|| receive).unwrap();
        assert!(!slot.wait_for_reply(Duration::ZERO), "nothing was sent");
        send.send(7_u32).unwrap();
        send.send(8).unwrap();
        assert!(slot.wait_for_reply(Duration::MAX));
        assert!(
            slot.wait_for_reply(Duration::ZERO),
            "the reply is still there"
        );
        let received = slot.try_receive().expect("the reply waited for");
        assert!(matches!(received.reply, WorkerReply::Answer(7)));
        assert!(slot.try_receive().is_none(), "one reply per request");
        slot.accept(&received.token, Completion::Succeeded).unwrap();
        assert!(!slot.is_busy());

        let (send, receive) = mpsc::channel::<u32>();
        slot.start_foreground(|| receive).unwrap();
        drop(send);
        assert!(slot.wait_for_reply(Duration::MAX));
        assert!(matches!(
            slot.try_receive().expect("the ending").reply,
            WorkerReply::Disconnected
        ));
    }

    #[test]
    fn delivery_keeps_admission_and_pending_until_model_acceptance() {
        let mut slot = OwnedWorkSlot::default();
        let (send, receive) = mpsc::channel();
        slot.start_foreground(|| receive).unwrap();
        let pending = slot.foreground_work().unwrap().clone();
        for ready in [false, true] {
            if ready {
                send.send(11).unwrap();
            }
            assert_eq!(
                slot.start_foreground(|| panic!("a refused worker must not start")),
                Err(AdmissionError::Busy)
            );
            assert_eq!(
                slot.start_observation(|| panic!("a refused observer must not start")),
                Err(AdmissionError::Busy)
            );
            assert_eq!(slot.foreground_work(), Some(&pending));
        }
        let received = slot.try_receive().unwrap();
        let mut model = None;
        assert_eq!(model, None);
        assert_eq!(slot.foreground_work(), Some(&pending));
        assert!(slot.is_busy());
        assert!(slot.try_receive().is_none());
        assert_eq!(
            slot.start_foreground(|| panic!("model acceptance still owns admission")),
            Err(AdmissionError::Busy)
        );
        if let WorkerReply::Answer(value) = received.reply {
            model = Some(value);
        }
        assert_eq!(model, Some(11));
        assert_eq!(slot.foreground_work(), Some(&pending));
        slot.accept(&received.token, Completion::Succeeded).unwrap();
        assert!(!slot.is_busy());
        assert_eq!(slot.foreground_work().unwrap().identity, pending.identity);
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Succeeded);
    }

    #[test]
    fn observations_before_and_after_work_do_not_replace_its_receipt() {
        let mut slot = OwnedWorkSlot::default();
        for after_work in [false, true] {
            if after_work {
                let received = foreground(&mut slot, 9);
                slot.accept(&received.token, Completion::Succeeded).unwrap();
            }
            let previous = slot.foreground_work().cloned();
            let (send, receive) = mpsc::channel();
            slot.start_observation(|| receive).unwrap();
            assert!(slot.is_observation());
            assert_eq!(slot.foreground_work(), previous.as_ref());
            send.send(12).unwrap();
            let received = slot.try_receive().unwrap();
            assert!(received.token.is_observation());
            assert_eq!(slot.foreground_work(), previous.as_ref());
            assert_eq!(
                slot.start_foreground(|| panic!("a delivered model is still being accepted")),
                Err(AdmissionError::Busy)
            );
            slot.accept(&received.token, Completion::Succeeded).unwrap();
            assert_eq!(slot.foreground_work(), previous.as_ref());
        }
        let received = foreground(&mut slot, 15);
        assert_eq!(slot.foreground_work().unwrap().identity, "2");
        slot.accept(&received.token, Completion::Failed).unwrap();
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Failed);
    }

    #[test]
    fn a_disconnected_worker_requires_an_explicit_failed_acceptance() {
        let mut slot = OwnedWorkSlot::<u32>::default();
        let (send, receive) = mpsc::channel();
        slot.start_foreground(|| receive).unwrap();
        drop(send);
        let received = slot.try_receive().unwrap();
        assert!(matches!(received.reply, WorkerReply::Disconnected));
        assert_eq!(
            slot.accept(&received.token, Completion::Succeeded),
            Err(CompletionError::DisconnectedCannotSucceed)
        );
        assert!(slot.is_busy());
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Pending);
        slot.accept(&received.token, Completion::Failed).unwrap();
        assert!(!slot.is_busy());
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Failed);
    }

    #[test]
    fn foreign_stale_and_repeated_tokens_cannot_finish_owned_work() {
        let mut first = OwnedWorkSlot::default();
        let mut second = OwnedWorkSlot::default();
        let old = foreground(&mut first, 1);
        let foreign = foreground(&mut second, 2);
        assert_eq!(first.foreground_work(), second.foreground_work());
        assert_eq!(
            first.accept(&foreign.token, Completion::Succeeded),
            Err(CompletionError::ForeignToken)
        );
        assert_eq!(first.foreground_work().unwrap().state, WorkState::Pending);
        first.accept(&old.token, Completion::Succeeded).unwrap();
        let completed = first.foreground_work().cloned();
        assert_eq!(
            first.accept(&old.token, Completion::Failed),
            Err(CompletionError::StaleToken)
        );
        assert_eq!(first.foreground_work(), completed.as_ref());
        let current = foreground(&mut first, 3);
        assert_eq!(
            first.accept(&old.token, Completion::Succeeded),
            Err(CompletionError::StaleToken)
        );
        assert_eq!(first.foreground_work().unwrap().identity, "2");
        assert_eq!(first.foreground_work().unwrap().state, WorkState::Pending);
        first.accept(&current.token, Completion::Failed).unwrap();
        second.accept(&foreign.token, Completion::Failed).unwrap();
    }

    #[test]
    fn dropping_a_delivered_token_does_not_release_pending_work() {
        let mut slot = OwnedWorkSlot::default();
        drop(foreground(&mut slot, 1));
        assert!(slot.is_busy());
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Pending);
        assert!(slot.try_receive().is_none());
        assert_eq!(
            slot.start_foreground(|| panic!("dropped evidence cannot authorize another worker")),
            Err(AdmissionError::Busy)
        );
    }

    #[test]
    fn exhaustion_refuses_before_start_or_discarding_an_observer() {
        let mut slot = OwnedWorkSlot {
            next: u64::MAX - 1,
            ..OwnedWorkSlot::default()
        };
        let received = foreground(&mut slot, 1);
        assert_eq!(
            slot.foreground_work().unwrap().identity,
            u64::MAX.to_string()
        );
        slot.accept(&received.token, Completion::Succeeded).unwrap();
        let previous = slot.foreground_work().cloned();
        let (send, receive) = mpsc::channel();
        slot.start_observation(|| receive).unwrap();
        assert_eq!(
            slot.start_foreground(|| panic!("an exhausted identity must not start work")),
            Err(AdmissionError::IdentityExhausted)
        );
        assert!(slot.is_observation());
        assert_eq!(slot.foreground_work(), previous.as_ref());
        send.send(7).unwrap();
        let received = slot.try_receive().unwrap();
        assert!(matches!(received.reply, WorkerReply::Answer(7)));
        slot.accept(&received.token, Completion::Succeeded).unwrap();
        assert_eq!(slot.foreground_work(), previous.as_ref());
    }

    #[test]
    fn caught_startup_failure_does_not_reopen_admission() {
        let mut slot = OwnedWorkSlot::<u32>::default();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            slot.start_foreground(|| panic!("worker construction failed"))
        }));
        assert!(failed.is_err());
        assert!(slot.is_busy());
        assert_eq!(slot.foreground_work().unwrap().state, WorkState::Pending);
        assert_eq!(
            slot.start_foreground(|| panic!("the failed admission is still pending")),
            Err(AdmissionError::Busy)
        );
    }
}

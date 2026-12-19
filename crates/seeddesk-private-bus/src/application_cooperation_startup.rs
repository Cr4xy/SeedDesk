//! Bounded, cancellable setup work owned by the common cooperation host.
//!
//! The host owns tokens and domain intents. Workers only run submitted setup
//! closures; cancellation must end any handshake those closures can block on.

use std::{
    any::Any,
    collections::BTreeMap,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context, Result};
use seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_REQUESTS;

type Value = Box<dyn Any + Send>;
type Cancel = Arc<dyn Fn() + Send + Sync>;

pub struct Job {
    pub token: u64,
    run: Box<dyn FnOnce() -> Value + Send>,
    cancel: Cancel,
}

impl Job {
    /// `run` reports ordinary failures in its result. Both closures must
    /// return normally; `cancel` closes blocked handshakes without waiting.
    pub fn new<T: Any + Send>(
        token: u64,
        run: impl FnOnce() -> T + Send + 'static,
        cancel: Cancel,
    ) -> Self {
        Self {
            token,
            run: Box::new(move || Box::new(run())),
            cancel,
        }
    }
}

pub struct Completion {
    #[cfg(test)]
    pub token: u64,
    pub result: Value,
}

struct State {
    cancelled: AtomicBool,
    cancel: Cancel,
    // Stored on State instead of the channel so cancel() can drop an undrained result immediately.
    result: Mutex<Option<Value>>,
}

impl State {
    fn discard_result(&self) {
        let result = self.result.lock().unwrap().take();
        drop(result);
    }

    #[cfg(test)]
    fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            (self.cancel)();
            self.discard_result();
        }
    }

    fn complete(&self, result: Value) -> bool {
        let mut slot = self.result.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            // The result's destructor also runs outside the state lock.
            drop(slot);
            drop(result);
            return false;
        }
        *slot = Some(result);
        true
    }
}

struct Queued {
    job: Job,
    state: Arc<State>,
}

struct Finished {
    token: u64,
    state: Arc<State>,
}

struct Wake {
    socket: UnixStream,
    pending: AtomicBool,
}

impl Wake {
    fn notify(&self) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut socket = &self.socket;
        loop {
            match socket.write(&[1]) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                // WouldBlock means the descriptor already contains a wake.
                // Other errors occur only after the pool ends its read side.
                _ => return,
            }
        }
    }
}

pub struct Pool {
    jobs: Option<SyncSender<Queued>>,
    completed: Option<Receiver<Finished>>,
    active: Mutex<BTreeMap<u64, Arc<State>>>,
    stopping: Arc<AtomicBool>,
    woken: UnixStream,
    wake: Arc<Wake>,
    workers: Vec<JoinHandle<()>>,
}

impl Pool {
    pub fn new() -> Result<Self> {
        let (jobs, queued) = mpsc::sync_channel::<Queued>(MAX_DESKTOP_SERVICE_REQUESTS);
        let (finished, completed) = mpsc::sync_channel(MAX_DESKTOP_SERVICE_REQUESTS);
        let (woken, socket) = UnixStream::pair().context("create the startup completion wake")?;
        woken.set_nonblocking(true)?;
        socket.set_nonblocking(true)?;
        let mut pool = Self {
            jobs: Some(jobs),
            completed: Some(completed),
            active: Mutex::new(BTreeMap::new()),
            stopping: Arc::new(AtomicBool::new(false)),
            woken,
            wake: Arc::new(Wake {
                socket,
                pending: AtomicBool::new(false),
            }),
            workers: Vec::new(),
        };
        let queued = Arc::new(Mutex::new(queued));
        for index in 0..2 {
            let queued = Arc::clone(&queued);
            let finished = finished.clone();
            let stopping = Arc::clone(&pool.stopping);
            let wake = Arc::clone(&pool.wake);
            pool.workers.push(
                thread::Builder::new()
                    .name(format!("cooperation-startup-{index}"))
                    .spawn(move || loop {
                        // Release the receiver lock before setup, so both workers
                        // can run while the next receive waits without polling.
                        let next = { queued.lock().unwrap().recv() };
                        let Ok(Queued { job, state }) = next else {
                            break;
                        };
                        if stopping.load(Ordering::Acquire) {
                            continue;
                        }
                        if state.cancelled.load(Ordering::Acquire) {
                            // Notify host even on cancelled jobs so it wakes for freed queue
                            // capacity.
                            wake.notify();
                            continue;
                        }
                        let result = (job.run)();
                        if state.complete(result) {
                            if finished
                                .send(Finished {
                                    token: job.token,
                                    state,
                                })
                                .is_err()
                            {
                                break;
                            }
                            wake.notify();
                        } else if !stopping.load(Ordering::Acquire) {
                            wake.notify();
                        }
                    })
                    .context("start an owned cooperation setup worker")?,
            );
        }
        Ok(pool)
    }

    /// A token remains occupied until it is drained or cancelled. Refusal
    /// returns the original closures, without running their cancellation.
    pub fn try_submit(&self, job: Job) -> std::result::Result<(), Job> {
        let mut active = self.active.lock().unwrap();
        if self.stopping.load(Ordering::Acquire)
            || active.len() >= MAX_DESKTOP_SERVICE_REQUESTS
            || active.contains_key(&job.token)
        {
            return Err(job);
        }
        let Some(jobs) = &self.jobs else {
            return Err(job);
        };
        let state = Arc::new(State {
            cancelled: AtomicBool::new(false),
            cancel: Arc::clone(&job.cancel),
            result: Mutex::new(None),
        });
        active.insert(job.token, Arc::clone(&state));
        match jobs.try_send(Queued { job, state }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(queued) | TrySendError::Disconnected(queued)) => {
                active.remove(&queued.job.token);
                Err(queued.job)
            }
        }
    }

    #[cfg(test)]
    pub fn cancel(&self, token: u64) {
        let state = self.active.lock().unwrap().remove(&token);
        if let Some(state) = state {
            state.cancel();
        }
    }

    /// Drain wake pipe before queue; producers enqueue before setting pending/writing wake,
    /// preventing missed wakes.
    pub fn drain(&mut self) -> Vec<Completion> {
        let mut socket = &self.woken;
        let mut bytes = [0; 64];
        loop {
            match socket.read(&mut bytes) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        self.wake.pending.store(false, Ordering::Release);
        let mut completions = Vec::new();
        for Finished { token, state } in self.completed.as_ref().unwrap().try_iter() {
            let mut active = self.active.lock().unwrap();
            if active
                .get(&token)
                .is_some_and(|current| Arc::ptr_eq(current, &state))
            {
                active.remove(&token);
            }
            drop(active);
            let result = state.result.lock().unwrap().take();
            if let Some(result) = result {
                completions.push(Completion {
                    #[cfg(test)]
                    token,
                    result,
                });
            }
        }
        completions
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.woken.as_fd()
    }

    /// Readiness hint: a cancellation can wake a capacity retry while drain
    /// returns no completion. The host reschedules its intents after draining.
    pub fn has_completed(&self) -> bool {
        self.wake.pending.load(Ordering::Acquire)
    }

    /// Includes queued work, running handshakes and completions not yet
    /// drained. Only host calls touch this map; workers never hold its lock.
    pub fn available(&self) -> usize {
        MAX_DESKTOP_SERVICE_REQUESTS - self.active.lock().unwrap().len()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let active = std::mem::take(self.active.get_mut().unwrap());
        let cancellations = active
            .values()
            .filter(|state| !state.cancelled.swap(true, Ordering::AcqRel))
            .map(|state| Arc::clone(&state.cancel))
            .collect::<Vec<_>>();
        // Cancel all jobs before discarding results so destructors cannot unblock workers into
        // queued jobs.
        for cancel in cancellations {
            cancel();
        }
        for state in active.values() {
            state.discard_result();
        }
        // Drop completed receiver before jobs sender and join to unblock workers stuck on a full
        // result channel.
        drop(self.completed.take());
        drop(self.jobs.take());
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Shutdown, sync::atomic::AtomicUsize};

    fn submit(pool: &Pool, job: Job) {
        assert!(
            pool.try_submit(job).is_ok(),
            "setup queue unexpectedly full"
        );
    }

    fn wait_for_completion(pool: &Pool) {
        assert!(seeddesk_wait::ready(
            pool.fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap());
    }

    struct Resource(Arc<AtomicUsize>);

    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn idle_pool_is_quiet_and_typed_completions_rearm_the_wake() {
        let mut pool = Pool::new().unwrap();
        for token in 1..=2 {
            assert_eq!(pool.available(), MAX_DESKTOP_SERVICE_REQUESTS);
            assert!(!pool.has_completed());
            assert!(!seeddesk_wait::ready(
                pool.fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .unwrap());
            submit(
                &pool,
                Job::new(token, move || (token, "ready"), Arc::new(|| {})),
            );
            wait_for_completion(&pool);
            assert!(pool.has_completed());
            assert_eq!(pool.available(), MAX_DESKTOP_SERVICE_REQUESTS - 1);
            let mut completions = pool.drain();
            assert_eq!(completions.len(), 1);
            let completion = completions.pop().unwrap();
            assert_eq!(completion.token, token);
            assert_eq!(
                *completion.result.downcast::<(u64, &str)>().unwrap(),
                (token, "ready")
            );
            assert!(pool.drain().is_empty());
        }
    }

    #[test]
    fn two_busy_workers_bound_submission_and_cancel_queued_work_once() {
        let pool = Pool::new().unwrap();
        let (entered, started) = mpsc::sync_channel(2);
        let mut releases = Vec::new();
        for token in 1..=2 {
            let (release, wait) = mpsc::sync_channel(1);
            releases.push(release.clone());
            let entered = entered.clone();
            submit(
                &pool,
                Job::new(
                    token,
                    move || {
                        entered.send(token).unwrap();
                        wait.recv().unwrap();
                    },
                    Arc::new(move || {
                        let _ = release.try_send(());
                    }),
                ),
            );
        }
        let mut running = [started.recv().unwrap(), started.recv().unwrap()];
        running.sort();
        assert_eq!(running, [1, 2]);

        let ran = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicUsize::new(0));
        for index in 0..MAX_DESKTOP_SERVICE_REQUESTS - 2 {
            let ran = Arc::clone(&ran);
            let cancelled = Arc::clone(&cancelled);
            submit(
                &pool,
                Job::new(
                    index as u64 + 3,
                    move || {
                        ran.fetch_add(1, Ordering::SeqCst);
                    },
                    Arc::new(move || {
                        cancelled.fetch_add(1, Ordering::SeqCst);
                    }),
                ),
            );
        }
        assert_eq!(pool.available(), 0);
        let refused = match pool.try_submit(Job::new(100, || "returned intact", Arc::new(|| {}))) {
            Err(job) => job,
            Ok(()) => panic!("a full setup queue accepted another job"),
        };
        assert_eq!(refused.token, 100);
        assert_eq!(
            *(refused.run)().downcast::<&str>().unwrap(),
            "returned intact"
        );
        pool.cancel(3);
        pool.cancel(3);
        assert_eq!(pool.available(), 1);
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        drop(pool);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert_eq!(
            cancelled.load(Ordering::SeqCst),
            MAX_DESKTOP_SERVICE_REQUESTS - 2
        );
        drop(releases);
    }

    #[test]
    fn cancelling_a_completed_token_releases_its_resource_before_drain() {
        let mut pool = Pool::new().unwrap();
        let dropped = Arc::new(AtomicUsize::new(0));
        let result = Resource(Arc::clone(&dropped));
        let cancelled = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&cancelled);
        submit(
            &pool,
            Job::new(
                7,
                move || result,
                Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                }),
            ),
        );
        wait_for_completion(&pool);
        pool.cancel(7);
        pool.cancel(7);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        assert!(pool.drain().is_empty());
        assert!(!pool.has_completed());
    }

    #[test]
    fn cancelled_completion_cannot_remove_a_reused_tokens_new_cancellation() {
        let mut pool = Pool::new().unwrap();
        submit(&pool, Job::new(7, || (), Arc::new(|| {})));
        wait_for_completion(&pool);
        pool.cancel(7);
        let (entered, started) = mpsc::sync_channel(1);
        let (release, wait) = mpsc::sync_channel(1);
        let cancellation = release.clone();
        let cancelled = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&cancelled);
        submit(
            &pool,
            Job::new(
                7,
                move || {
                    entered.send(()).unwrap();
                    wait.recv().unwrap();
                },
                Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = cancellation.try_send(());
                }),
            ),
        );
        started.recv().unwrap();
        let completions = pool.drain();
        pool.cancel(7);
        // Also release on a broken cancellation path, so an assertion failure
        // can still drop and join the pool rather than stranding its fixture.
        let _ = release.try_send(());
        assert!(completions.is_empty());
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_pool_ends_blocked_handshakes_and_never_runs_queued_jobs() {
        let pool = Pool::new().unwrap();
        let (entered, started) = mpsc::sync_channel(2);
        let (ended, exits) = mpsc::sync_channel(2);
        let mut peers = Vec::new();
        for token in 1..=2 {
            let (mut handshake, peer) = UnixStream::pair().unwrap();
            peers.push(peer);
            let cancellation = handshake.try_clone().unwrap();
            let entered = entered.clone();
            let ended = ended.clone();
            submit(
                &pool,
                Job::new(
                    token,
                    move || {
                        entered.send(()).unwrap();
                        let mut byte = [0];
                        assert_eq!(handshake.read(&mut byte).unwrap(), 0);
                        ended.send(()).unwrap();
                    },
                    Arc::new(move || {
                        cancellation.shutdown(Shutdown::Both).unwrap();
                    }),
                ),
            );
        }
        started.recv().unwrap();
        started.recv().unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        let run = Arc::clone(&ran);
        submit(
            &pool,
            Job::new(
                3,
                move || {
                    run.store(true, Ordering::SeqCst);
                },
                Arc::new(|| {}),
            ),
        );
        drop(pool);
        exits.recv().unwrap();
        exits.recv().unwrap();
        assert!(!ran.load(Ordering::SeqCst));
        drop(peers);
    }

    #[test]
    fn dropping_pool_disconnects_full_results_before_joining_workers() {
        let pool = Pool::new().unwrap();
        let dropped = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicUsize::new(0));
        for token in 0..MAX_DESKTOP_SERVICE_REQUESTS as u64 {
            let dropped = Arc::clone(&dropped);
            let cancelled = Arc::clone(&cancelled);
            submit(
                &pool,
                Job::new(
                    token,
                    move || Resource(dropped),
                    Arc::new(move || {
                        cancelled.fetch_add(1, Ordering::SeqCst);
                    }),
                ),
            );
            wait_for_completion(&pool);
            // Consume only the notification, keeping each actual result in
            // the bounded channel. The readable byte follows publication.
            let mut socket = &pool.woken;
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            pool.wake.pending.store(false, Ordering::Release);
        }
        assert_eq!(pool.available(), 0);
        for token in 0..MAX_DESKTOP_SERVICE_REQUESTS as u64 {
            pool.cancel(token);
        }
        assert_eq!(pool.available(), MAX_DESKTOP_SERVICE_REQUESTS);
        assert_eq!(dropped.load(Ordering::SeqCst), MAX_DESKTOP_SERVICE_REQUESTS);
        // Cancelled records still fill the result channel, while all domain
        // resources have already ended. New workers can block sending here.
        let (entered, started) = mpsc::sync_channel(2);
        for token in 100..102 {
            let entered = entered.clone();
            let dropped = Arc::clone(&dropped);
            let cancelled = Arc::clone(&cancelled);
            submit(
                &pool,
                Job::new(
                    token,
                    move || {
                        entered.send(()).unwrap();
                        Resource(dropped)
                    },
                    Arc::new(move || {
                        cancelled.fetch_add(1, Ordering::SeqCst);
                    }),
                ),
            );
        }
        started.recv().unwrap();
        started.recv().unwrap();
        drop(pool);
        assert_eq!(
            dropped.load(Ordering::SeqCst),
            MAX_DESKTOP_SERVICE_REQUESTS + 2
        );
        assert_eq!(
            cancelled.load(Ordering::SeqCst),
            MAX_DESKTOP_SERVICE_REQUESTS + 2
        );
    }
}

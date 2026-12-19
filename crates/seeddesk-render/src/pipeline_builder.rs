//! Builds GPU pipelines and programs on a single worker thread (with its own shared GL context) so
//! shader compilation never blocks a display refresh.
//! Missed pipelines trigger PipelineWaker once ready instead of redrawing every refresh;
//! PipelinePreparation::OnFirstUse builds inline for tests and offline rendering.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

pub const PIPELINE_THREAD_NAME: &str = "seeddesk-pipeline-build";

/// Sized for naga/wgpu WGSL parsing, validation, and SPIR-V emission, which can overflow a default
/// thread stack.
pub const PIPELINE_THREAD_STACK_BYTES: usize =
    2 * crate::theme_bundle::preparation::THEME_PREPARATION_STACK_BYTES;

/// A hook run once on the pipeline-build thread as it starts, for example to
/// keep it at `SCHED_OTHER` and `nice = +10` as shader compilation workers are.
pub type ThreadStartHook = Arc<dyn Fn() + Send + Sync>;

/// Called on the pipeline-build thread once per missed pipeline when ready so the render daemon
/// wakes the broker's frame loop.
/// Without a waker, a frame that left a pipeline out reports itself animating instead.
pub type PipelineWaker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
pub enum PipelinePreparation {
    /// Queues built-ins at renderer start and custom materials at registration; frames never block
    /// on compilation (window effects draw plain until ready).
    /// Once ready, the frame is redrawn via PipelineWaker or, without one, by reporting itself
    /// animating.
    #[default]
    Background,
    BackgroundWithHook(ThreadStartHook),
    /// On the calling thread the first time a frame draws one, so every
    /// frame is complete: for tests and offline rendering, never a display.
    OnFirstUse,
}

impl PipelinePreparation {
    #[must_use]
    pub fn in_background(&self) -> bool {
        !matches!(self, Self::OnFirstUse)
    }

    #[must_use]
    pub fn thread_start_hook(&self) -> Option<ThreadStartHook> {
        match self {
            Self::BackgroundWithHook(hook) => Some(Arc::clone(hook)),
            Self::Background | Self::OnFirstUse => None,
        }
    }
}

impl fmt::Debug for PipelinePreparation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Background => "Background",
            Self::BackgroundWithHook(_) => "BackgroundWithHook",
            Self::OnFirstUse => "OnFirstUse",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineReadiness {
    Ready,
    Building,
    Unavailable,
}

type Job<C, R> = Box<dyn FnOnce(&C) -> R + Send>;

struct Finished<K, R> {
    ready: Vec<(K, R)>,
    /// Pending requests a frame left out: finishing one calls the waker.
    wanted: HashSet<K>,
    waker: Option<PipelineWaker>,
    ended: bool,
}

struct Shared<K, R> {
    finished: Mutex<Finished<K, R>>,
    changed: Condvar,
}

impl<K, R> Shared<K, R> {
    fn lock(&self) -> std::sync::MutexGuard<'_, Finished<K, R>> {
        self.finished.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct BackgroundBuilder<K, C, R> {
    jobs: Option<mpsc::Sender<(K, Job<C, R>)>>,
    shared: Arc<Shared<K, R>>,
    pending: HashSet<K>,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl<K, C, R> BackgroundBuilder<K, C, R>
where
    K: Eq + Hash + Clone + Send + 'static,
    C: 'static,
    R: Send + 'static,
{
    pub(crate) fn spawn(
        on_start: Option<ThreadStartHook>,
        init: impl FnOnce() -> C + Send + 'static,
    ) -> std::io::Result<Self> {
        let (jobs, job_rx) = mpsc::channel::<(K, Job<C, R>)>();
        let shared = Arc::new(Shared {
            finished: Mutex::new(Finished {
                ready: Vec::new(),
                wanted: HashSet::new(),
                waker: None,
                ended: false,
            }),
            changed: Condvar::new(),
        });
        let closing = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&closing);
        let results = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name(PIPELINE_THREAD_NAME.to_owned())
            .stack_size(PIPELINE_THREAD_STACK_BYTES)
            .spawn(move || {
                if let Some(hook) = on_start {
                    hook();
                }
                let context = init();
                while let Ok((key, job)) = job_rx.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let result = job(&context);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let wake = {
                        let mut finished = results.lock();
                        let wake = finished
                            .wanted
                            .remove(&key)
                            .then(|| finished.waker.clone())
                            .flatten();
                        finished.ready.push((key, result));
                        wake
                    };
                    results.changed.notify_all();
                    if let Some(wake) = wake {
                        wake();
                    }
                }
                results.lock().ended = true;
                results.changed.notify_all();
            })?;
        Ok(Self {
            jobs: Some(jobs),
            shared,
            pending: HashSet::new(),
            closing,
            thread: Some(thread),
        })
    }

    pub(crate) fn request(&mut self, key: K, job: impl FnOnce(&C) -> R + Send + 'static) -> bool {
        if self.pending.contains(&key) {
            return false;
        }
        let Some(jobs) = &self.jobs else {
            return false;
        };
        if jobs.send((key.clone(), Box::new(job))).is_err() {
            return false;
        }
        self.pending.insert(key);
        true
    }

    pub(crate) fn set_waker(&mut self, waker: Option<PipelineWaker>) {
        self.shared.lock().waker = waker;
    }

    pub(crate) fn has_waker(&self) -> bool {
        self.shared.lock().waker.is_some()
    }

    /// A frame left out pending `key`: the waker is called once it is ready,
    /// at once when it finished since the last [`Self::take_ready`].
    pub(crate) fn wake_when_built(&mut self, key: &K) {
        if !self.pending.contains(key) {
            return;
        }
        let wake = {
            let mut finished = self.shared.lock();
            if finished.ready.iter().any(|(done, _)| done == key) {
                finished.waker.clone()
            } else {
                finished.wanted.insert(key.clone());
                None
            }
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn is_pending(&self, key: &K) -> bool {
        self.pending.contains(key)
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn take_ready(&mut self) -> Vec<(K, R)> {
        let ready = std::mem::take(&mut self.shared.lock().ready);
        for (key, _) in &ready {
            self.pending.remove(key);
        }
        ready
    }

    /// Waits until all queued requests finish and returns their results; NEVER call on a drawing
    /// thread (for tests and offline callers only).
    pub(crate) fn wait_ready(&mut self) -> Vec<(K, R)> {
        let mut ready = Vec::new();
        let mut finished = self.shared.lock();
        loop {
            for (key, result) in finished.ready.drain(..) {
                self.pending.remove(&key);
                ready.push((key, result));
            }
            if self.pending.is_empty() {
                break;
            }
            if finished.ended {
                self.pending.clear();
                break;
            }
            finished = self
                .shared
                .changed
                .wait(finished)
                .unwrap_or_else(PoisonError::into_inner);
        }
        ready
    }
}

impl<K, C, R> Drop for BackgroundBuilder<K, C, R> {
    fn drop(&mut self) {
        // The thread ends after the request it is running; the rest of the
        // queue is abandoned.
        self.closing.store(true, Ordering::Release);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) struct PipelineCache<K, C, V> {
    /// Kept before `entries` so drop joins the background thread first.
    builder: Option<BackgroundBuilder<K, C, Result<V, String>>>,
    entries: HashMap<K, V>,
    failed: HashSet<K>,
    frame_missed: bool,
    label: &'static str,
}

impl<K, C, V> PipelineCache<K, C, V>
where
    K: Eq + Hash + Clone + fmt::Debug + Send + 'static,
    C: 'static,
    V: Send + 'static,
{
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            builder: None,
            entries: HashMap::new(),
            failed: HashSet::new(),
            frame_missed: false,
            label,
        }
    }

    pub(crate) fn is_background(&self) -> bool {
        self.builder.is_some()
    }

    pub(crate) fn set_builder(
        &mut self,
        builder: Option<BackgroundBuilder<K, C, Result<V, String>>>,
    ) {
        self.builder = builder;
    }

    pub(crate) fn stop_background(&mut self) {
        self.builder = None;
    }

    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    pub(crate) fn count_matching(&self, pred: impl Fn(&K) -> bool) -> usize {
        self.entries.keys().filter(|key| pred(key)).count()
    }

    pub(crate) fn frame_missed(&self) -> bool {
        self.frame_missed
    }

    pub(crate) fn set_waker(&mut self, waker: Option<PipelineWaker>) {
        if let Some(builder) = self.builder.as_mut() {
            builder.set_waker(waker);
        }
    }

    pub(crate) fn wakes(&self) -> bool {
        self.builder
            .as_ref()
            .is_some_and(BackgroundBuilder::has_waker)
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.builder
            .as_ref()
            .is_some_and(BackgroundBuilder::has_pending)
    }

    pub(crate) fn begin_frame(&mut self, on_replace: impl FnMut(V)) {
        self.frame_missed = false;
        self.collect_ready(on_replace);
    }

    fn install(&mut self, key: K, result: Result<V, String>, on_replace: &mut impl FnMut(V)) {
        match result {
            Ok(value) => {
                if let Some(old) = self.entries.insert(key, value) {
                    on_replace(old);
                }
            }
            Err(error) => {
                tracing::warn!(
                    ?key,
                    error = %error,
                    kind = self.label,
                    "background build failed; its pass is skipped"
                );
                self.failed.insert(key);
            }
        }
    }

    pub(crate) fn collect_ready(&mut self, mut on_replace: impl FnMut(V)) {
        let ready = match self.builder.as_mut() {
            Some(builder) => builder.take_ready(),
            None => return,
        };
        for (key, result) in ready {
            self.install(key, result, &mut on_replace);
        }
    }

    pub(crate) fn wait_all(&mut self, mut on_replace: impl FnMut(V)) {
        let ready = match self.builder.as_mut() {
            Some(builder) => builder.wait_ready(),
            None => return,
        };
        for (key, result) in ready {
            self.install(key, result, &mut on_replace);
        }
    }

    pub(crate) fn request<F>(&mut self, key: K, make_job: impl FnOnce() -> F)
    where
        F: FnOnce(&C) -> Result<V, String> + Send + 'static,
    {
        if self.entries.contains_key(&key) || self.failed.contains(&key) {
            return;
        }
        if let Some(builder) = self.builder.as_mut() {
            builder.request(key, make_job());
        }
    }

    /// Reports whether `key` can be drawn now, queuing a background build and
    /// waker notification when it is still building.
    pub(crate) fn readiness<F>(
        &mut self,
        key: K,
        make_job: impl FnOnce() -> F,
        on_replace: impl FnMut(V),
    ) -> PipelineReadiness
    where
        F: FnOnce(&C) -> Result<V, String> + Send + 'static,
    {
        self.collect_ready(on_replace);
        if self.entries.contains_key(&key) {
            return PipelineReadiness::Ready;
        }
        if self.failed.contains(&key) {
            return PipelineReadiness::Unavailable;
        }
        if self.builder.is_none() {
            return PipelineReadiness::Ready;
        }
        self.request(key.clone(), make_job);
        if let Some(builder) = self.builder.as_mut() {
            builder.wake_when_built(&key);
        }
        PipelineReadiness::Building
    }

    /// Ensures `key` is ready for the current frame. With a build thread,
    /// missing entries are requested in the background and mark `frame_missed`;
    /// without one, `build_inline` builds them synchronously.
    pub(crate) fn ensure<F, E>(
        &mut self,
        key: K,
        make_bg_job: impl FnOnce() -> F,
        build_inline: impl FnOnce() -> Result<V, E>,
        mut on_replace: impl FnMut(V),
    ) -> Result<(), E>
    where
        F: FnOnce(&C) -> Result<V, String> + Send + 'static,
    {
        if self.entries.contains_key(&key) || self.failed.contains(&key) {
            return Ok(());
        }
        if self.builder.is_some() {
            self.request(key.clone(), make_bg_job);
            if let Some(builder) = self.builder.as_mut() {
                builder.wake_when_built(&key);
            }
            self.frame_missed = true;
            return Ok(());
        }
        match build_inline() {
            Ok(value) => {
                if let Some(old) = self.entries.insert(key, value) {
                    on_replace(old);
                }
                Ok(())
            }
            Err(error) => {
                self.failed.insert(key);
                Err(error)
            }
        }
    }

    pub(crate) fn retain(
        &mut self,
        mut keep: impl FnMut(&K) -> bool,
        mut on_remove: impl FnMut(V),
    ) {
        let stale: Vec<K> = self
            .entries
            .keys()
            .filter(|key| !keep(key))
            .cloned()
            .collect();
        for key in stale {
            if let Some(value) = self.entries.remove(&key) {
                on_remove(value);
            }
        }
        self.failed.retain(|key| keep(key));
    }

    pub(crate) fn drain(&mut self) -> impl Iterator<Item = V> + '_ {
        self.entries.drain().map(|(_, value)| value)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[test]
    fn requests_run_on_the_build_thread_once_and_come_back_in_order() {
        let gate = Arc::new(Barrier::new(2));
        let started = Arc::clone(&gate);
        let mut builder: BackgroundBuilder<u32, String, String> =
            BackgroundBuilder::spawn(None, || PIPELINE_THREAD_NAME.to_owned()).unwrap();
        assert!(builder.request(1, move |context: &String| {
            started.wait();
            format!("{context} one")
        }));
        assert!(builder.request(2, |_: &String| {
            thread::current().name().unwrap_or_default().to_owned()
        }));
        assert!(!builder.request(2, |_: &String| "duplicate".to_owned()));
        assert!(builder.is_pending(&1) && builder.is_pending(&2));
        gate.wait();
        let ready = builder.wait_ready();
        assert_eq!(
            ready,
            vec![
                (1, format!("{PIPELINE_THREAD_NAME} one")),
                (2, PIPELINE_THREAD_NAME.to_owned()),
            ]
        );
        assert!(!builder.has_pending());
        assert!(builder.take_ready().is_empty());
    }

    #[test]
    fn dropping_the_builder_abandons_queued_requests() {
        let (started_tx, started) = mpsc::channel();
        let (go, go_rx) = mpsc::channel::<()>();
        let (ran_tx, ran) = mpsc::channel();
        let mut builder: BackgroundBuilder<u32, (), ()> =
            BackgroundBuilder::spawn(None, || ()).unwrap();
        builder.request(1, move |()| {
            let _ = started_tx.send(());
            let _ = go_rx.recv();
        });
        for key in 2..10 {
            let ran_tx = ran_tx.clone();
            builder.request(key, move |()| {
                let _ = ran_tx.send(key);
            });
        }
        drop(ran_tx);
        // Request 1 is running; the builder starts dropping (its first step,
        // done here while request 1 still waits), then request 1 may finish.
        started.recv().unwrap();
        builder.closing.store(true, Ordering::Release);
        go.send(()).unwrap();
        drop(builder);
        assert_eq!(ran.iter().count(), 0, "no queued request ran");
    }

    #[test]
    fn the_start_hook_runs_on_the_build_thread_before_any_request() {
        let (tx, rx) = mpsc::channel();
        let hook: ThreadStartHook = Arc::new(move || {
            let _ = tx.send(thread::current().name().map(str::to_owned));
        });
        let mut builder: BackgroundBuilder<u8, (), u8> =
            BackgroundBuilder::spawn(Some(hook), || ()).unwrap();
        builder.request(7, |()| 7);
        assert_eq!(builder.wait_ready(), vec![(7, 7)]);
        assert_eq!(rx.recv().unwrap().as_deref(), Some(PIPELINE_THREAD_NAME));
    }

    fn counting_waker() -> (PipelineWaker, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let waker: PipelineWaker = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        (waker, rx)
    }

    #[test]
    fn the_waker_is_called_once_for_a_pipeline_a_frame_left_out_and_never_for_others() {
        let (go, go_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let mut builder: BackgroundBuilder<u32, (), u32> =
            BackgroundBuilder::spawn(None, || ()).unwrap();
        let (waker, woken) = counting_waker();
        builder.set_waker(Some(waker));
        assert!(builder.has_waker());
        builder.request(1, move |()| {
            let _ = go_rx.lock().unwrap().recv();
            1
        });
        builder.request(2, |()| 2);
        builder.wake_when_built(&2);
        builder.wake_when_built(&2);
        go.send(()).unwrap();
        // Exactly one wake, once 2 is built: the wait is for the event itself.
        woken.recv().unwrap();
        let mut ready = builder.take_ready();
        ready.extend(builder.wait_ready());
        ready.sort_unstable();
        assert_eq!(ready, vec![(1, 1), (2, 2)]);
        drop(builder);
        assert_eq!(woken.try_iter().count(), 0, "one wake, and none for 1");
    }

    #[test]
    fn a_pipeline_that_finished_before_the_frame_asked_wakes_at_once() {
        let mut builder: BackgroundBuilder<u32, (), u32> =
            BackgroundBuilder::spawn(None, || ()).unwrap();
        let (waker, woken) = counting_waker();
        builder.set_waker(Some(waker));
        builder.request(5, |()| 5);
        // Built but not yet taken: still pending for the drawing thread.
        drop(
            builder
                .shared
                .changed
                .wait_while(builder.shared.lock(), |f| f.ready.is_empty())
                .unwrap(),
        );
        assert!(builder.is_pending(&5));
        builder.wake_when_built(&5);
        woken.recv().unwrap();
        assert_eq!(builder.take_ready(), vec![(5, 5)]);
        builder.wake_when_built(&5);
        drop(builder);
        assert_eq!(woken.try_iter().count(), 0);
    }
}

//! One session-owned snapshot worker. The desktop never waits for its I/O.

use super::{
    background_io::BACKGROUND_IO_SAMPLE_INTERVAL, CaptureWindow, Snapshot, SnapshotContext, Writer,
};
use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
        Arc, Mutex, PoisonError,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Only plain broker facts cross this boundary; writer, process sampler, reports, and filesystem
/// I/O stay on the worker, which samples job cgroups at 1 Hz between requests so sub-interval jobs
/// are measured.
/// At most one snapshot is accepted or executing at a time; while busy or on missed deadlines,
/// measurements accumulate for the next capture without queuing stale contexts.
pub struct SnapshotWorker {
    directory: PathBuf,
    requests: Option<SyncSender<SnapshotContext>>,
    completed: Receiver<()>,
    thread: Option<JoinHandle<()>>,
    in_flight: bool,
    schedule: Schedule,
}

struct Schedule {
    ordinary: Duration,
    last_requested: Instant,
    capture: Option<(Duration, Instant)>,
    forced: bool,
}

impl Schedule {
    fn new(now: Instant) -> Self {
        Self {
            ordinary: super::snapshot_interval(),
            last_requested: now,
            capture: None,
            forced: false,
        }
    }

    fn begin(&mut self, window: CaptureWindow, now: Instant) {
        self.capture = Some((window.interval, now + window.duration));
        self.forced = true;
    }

    fn due(&mut self, now: Instant) -> bool {
        if self.capture.is_some_and(|(_, end)| now >= end) {
            self.capture = None;
            // Retain the final request even when the worker is still busy.
            self.forced = true;
        }
        let interval = self.capture.map_or(self.ordinary, |(interval, _)| interval);
        self.forced || now.saturating_duration_since(self.last_requested) >= interval
    }

    fn submitted(&mut self, now: Instant) {
        self.last_requested = now;
        self.forced = false;
    }

    /// When the next snapshot falls due: at the next interval's end, or the
    /// capture window's end, whichever comes first; at once when forced.
    fn next(&self) -> Instant {
        if self.forced {
            return self.last_requested;
        }
        let interval = self.capture.map_or(self.ordinary, |(interval, _)| interval);
        let next = self.last_requested + interval;
        self.capture.map_or(next, |(_, end)| next.min(end))
    }
}

impl SnapshotWorker {
    /// Directory validation is startup work; no live desktop exists yet.
    /// Failure to start the one worker also refuses startup explicitly.
    pub fn create(directory: &Path) -> Result<Self> {
        // Only the worker thread ever locks it: once to capture, once a
        // second to sample, never at the same time.
        let writer = Arc::new(Mutex::new(Writer::create(directory)?));
        let sampling = Arc::clone(&writer);
        Self::start_sampling(
            directory.to_owned(),
            move |context| {
                writer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .capture_and_write(&context)
            },
            move || {
                sampling
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .sample_background_io();
            },
        )
    }

    #[cfg(test)]
    fn start(
        directory: PathBuf,
        capture: impl FnMut(SnapshotContext) -> Result<Snapshot> + Send + 'static,
    ) -> Result<Self> {
        Self::start_sampling(directory, capture, || {})
    }

    fn start_sampling(
        directory: PathBuf,
        mut capture: impl FnMut(SnapshotContext) -> Result<Snapshot> + Send + 'static,
        mut sample: impl FnMut() + Send + 'static,
    ) -> Result<Self> {
        let (requests, receiver) = mpsc::sync_channel(1);
        let (finished, completed) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("performance".to_owned())
            .spawn(move || loop {
                let context = match receiver.recv_timeout(BACKGROUND_IO_SAMPLE_INTERVAL) {
                    Ok(context) => context,
                    Err(RecvTimeoutError::Timeout) => {
                        sample();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                match capture(context) {
                    Ok(snapshot) => tracing::debug!(
                        event = "performance_snapshot_written",
                        sequence = snapshot.sequence,
                        interval_seconds = snapshot.interval_seconds
                    ),
                    Err(error) => tracing::error!(
                        event = "performance_snapshot_failed",
                        error = %format_args!("{error:#}")
                    ),
                }
                if finished.send(()).is_err() {
                    break;
                }
            })
            .context("start performance snapshot worker")?;
        Ok(Self {
            directory,
            requests: Some(requests),
            completed,
            thread: Some(thread),
            in_flight: false,
            schedule: Schedule::new(crate::clock::measurement()),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn begin_capture_window(&mut self, window: CaptureWindow) -> Result<()> {
        self.poll();
        if self.requests.is_none() {
            anyhow::bail!(
                "Performance recording has stopped. Restart SeedDesk to record new measurements."
            );
        }
        self.schedule.begin(window, crate::clock::measurement());
        Ok(())
    }

    /// Poll once; neither worker completion nor storage is waited for.
    pub fn snapshot_due(&mut self) -> bool {
        self.poll();
        let due = self.schedule.due(crate::clock::measurement());
        self.requests.is_some() && !self.in_flight && due
    }

    /// Returns None once stopped; polls SNAPSHOT_TICK while in_flight since worker completion has
    /// no wakeup.
    #[must_use]
    pub fn next_due_in(&self) -> Option<Duration> {
        self.requests.as_ref()?;
        if self.in_flight {
            return Some(super::SNAPSHOT_TICK);
        }
        Some(
            self.schedule
                .next()
                .saturating_duration_since(crate::clock::measurement()),
        )
    }

    /// The startup snapshot and ordinary timer use the same nonblocking path.
    /// A refused busy request leaves both cadence and measurements untouched.
    pub fn request(&mut self, context: SnapshotContext) -> bool {
        self.poll();
        if self.in_flight {
            return false;
        }
        let Some(sender) = &self.requests else {
            return false;
        };
        match sender.try_send(context) {
            Ok(()) => {
                self.in_flight = true;
                self.schedule.submitted(crate::clock::measurement());
                true
            }
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.stopped();
                false
            }
        }
    }

    fn poll(&mut self) {
        match self.completed.try_recv() {
            Ok(()) => self.in_flight = false,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.stopped(),
        }
    }

    fn stopped(&mut self) {
        if self.requests.take().is_some() {
            tracing::error!(
                event = "performance_snapshot_worker_stopped",
                "performance snapshots stopped; the desktop continues running"
            );
        }
    }
}

impl Drop for SnapshotWorker {
    fn drop(&mut self) {
        self.requests.take();
        // Do not block shutdown or unwind joining a worker that may be stuck on storage I/O.
        if let Some(thread) = self.thread.take() {
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These waits detect a broken handoff, not a performance regression. A
    // loaded test host is allowed to take its time; ordering is the assertion.
    const DEADLINE: Duration = Duration::from_secs(30);

    struct Fixture {
        worker: SnapshotWorker,
        release: Option<mpsc::Sender<()>>,
        thread: Option<JoinHandle<()>>,
    }

    impl Fixture {
        fn completed(&mut self) {
            if !self.worker.in_flight {
                return;
            }
            // The worker's own completion, which `poll` would take next.
            match self.worker.completed.recv_timeout(DEADLINE) {
                Ok(()) => self.worker.in_flight = false,
                Err(error) => panic!("snapshot worker did not complete: {error}"),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Also release and join on assertion failure; no test leaves its
            // simulated slow writer or its channel wait alive.
            self.release.take();
            self.worker.requests.take();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn desktop_keeps_dispatching_while_snapshot_is_held(publication: bool) {
        use calloop::{timer::Timer, EventLoop};

        let directory = tempfile::tempdir().unwrap();
        let mut writer = Writer::create(directory.path()).unwrap();
        let (entered, blocked) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let mut first = true;
        let mut worker = SnapshotWorker::start(directory.path().to_owned(), move |context| {
            // Hold each side of the real writer independently. Nothing in
            // the desktop loop may depend on either side returning.
            let mut pause = || -> Result<()> {
                if first {
                    first = false;
                    entered.send(())?;
                    released.recv_timeout(DEADLINE)?;
                }
                Ok(())
            };
            if !publication {
                pause()?;
            }
            let snapshot = writer.capture(&context);
            if publication {
                pause()?;
            }
            writer.write(&snapshot)?;
            Ok(snapshot)
        })
        .unwrap();
        let thread = worker.thread.take();
        let mut fixture = Fixture {
            worker,
            release: Some(release),
            thread,
        };

        let mut event_loop = EventLoop::<SnapshotWorker>::try_new().unwrap();
        event_loop.handle().insert_idle(|worker| {
            assert!(worker.request(SnapshotContext::default()));
        });
        event_loop
            .dispatch(Duration::ZERO, &mut fixture.worker)
            .unwrap();
        blocked.recv_timeout(DEADLINE).unwrap();
        assert!(!directory.path().join(super::super::CURRENT_FILE).exists());

        let (progress, progressed) = mpsc::channel();
        event_loop
            .handle()
            .insert_source(Timer::immediate(), move |_, _, worker| {
                // A faster capture requested during the stall must remain
                // pending without queuing another context or blocking a turn.
                worker
                    .begin_capture_window(CaptureWindow::declared(1, 5).unwrap())
                    .unwrap();
                assert!(!worker.snapshot_due());
                assert!(!worker.request(SnapshotContext::default()));
                progress.send(()).unwrap();
                calloop::timer::TimeoutAction::Drop
            })
            .unwrap();
        event_loop.dispatch(DEADLINE, &mut fixture.worker).unwrap();
        progressed.recv_timeout(DEADLINE).unwrap();
        assert!(matches!(
            fixture.worker.completed.try_recv(),
            Err(TryRecvError::Empty)
        ));

        fixture.release.take().unwrap().send(()).unwrap();
        fixture.completed();
        assert!(fixture.worker.snapshot_due());
        let context = SnapshotContext {
            generation_build_id: "next-generation".to_owned(),
            ..SnapshotContext::default()
        };
        assert!(fixture.worker.request(context));
        fixture.completed();
        let history =
            super::super::read_history(&directory.path().join(super::super::HISTORY_FILE)).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].sequence, 1);
        assert_eq!(history[1].sequence, 2);
        assert_eq!(history[1].generation_build_id, "next-generation");
        assert!(history[1].interval_seconds > 0.0);
        let current: Snapshot = serde_json::from_slice(
            &std::fs::read(directory.path().join(super::super::CURRENT_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(current, history[1]);
    }

    #[test]
    fn a_stalled_collection_does_not_block_desktop_dispatch() {
        desktop_keeps_dispatching_while_snapshot_is_held(false);
    }

    #[test]
    fn a_stalled_publication_does_not_block_desktop_dispatch() {
        desktop_keeps_dispatching_while_snapshot_is_held(true);
    }

    #[test]
    fn capture_expiry_stays_due_until_the_busy_worker_can_accept_it() {
        let now = crate::clock::measurement();
        let mut schedule = Schedule::new(now);
        schedule.ordinary = Duration::from_secs(60);
        assert!(!schedule.due(now + Duration::from_secs(5)));
        schedule.begin(CaptureWindow::declared(1, 5).unwrap(), now);
        assert!(schedule.due(now));
        schedule.submitted(now);
        assert!(!schedule.due(now));
        assert!(schedule.due(now + Duration::from_secs(1)));
        schedule.submitted(now + Duration::from_secs(4));
        assert!(schedule.due(now + Duration::from_secs(5)));
        assert!(schedule.capture.is_none());
        // Repeated busy polls cannot consume the forced tail capture.
        assert!(schedule.due(now + Duration::from_secs(6)));
        schedule.submitted(now + Duration::from_secs(6));
        assert!(!schedule.due(now + Duration::from_secs(65)));
        assert!(schedule.due(now + Duration::from_secs(66)));
        // Replacing a live window starts from the replacement request.
        schedule.begin(CaptureWindow::declared(2, 8).unwrap(), now);
        schedule.begin(
            CaptureWindow::declared(1, 4).unwrap(),
            now + Duration::from_secs(2),
        );
        schedule.submitted(now + Duration::from_secs(2));
        assert!(schedule.due(now + Duration::from_secs(6)));
        assert!(schedule.capture.is_none());
    }

    #[test]
    fn a_failed_publication_leaves_the_worker_available_for_the_next_capture() {
        let directory = tempfile::tempdir().unwrap();
        let mut writer = Writer::create(directory.path()).unwrap();
        let mut first = true;
        let mut worker = SnapshotWorker::start(directory.path().to_owned(), move |context| {
            let snapshot = writer.capture(&context);
            if first {
                first = false;
                anyhow::bail!("injected publication failure");
            }
            writer.write(&snapshot)?;
            Ok(snapshot)
        })
        .unwrap();
        let thread = worker.thread.take();
        let mut fixture = Fixture {
            worker,
            release: None,
            thread,
        };
        assert!(fixture.worker.request(SnapshotContext::default()));
        fixture.completed();
        assert!(!directory.path().join(super::super::CURRENT_FILE).exists());
        assert!(fixture.worker.request(SnapshotContext::default()));
        fixture.completed();
        let history =
            super::super::read_history(&directory.path().join(super::super::HISTORY_FILE)).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].sequence, 2);
    }

    #[test]
    fn an_exited_worker_refuses_capture_instead_of_collecting_on_the_caller() {
        let directory = tempfile::tempdir().unwrap();
        let mut worker = SnapshotWorker::create(directory.path()).unwrap();
        // Close an idle worker's queue, and wait for its actual exit. Polling
        // the resulting disconnected completion channel is the production
        // path for an unexpected exit as well.
        worker.requests.take();
        worker.thread.take().unwrap().join().unwrap();
        let error = worker
            .begin_capture_window(CaptureWindow::declared(1, 5).unwrap())
            .unwrap_err();
        assert!(error.to_string().contains("recording has stopped"));
        assert!(!worker.snapshot_due());
        assert!(!worker.request(SnapshotContext::default()));
        assert!(!directory.path().join(super::super::CURRENT_FILE).exists());
    }
}

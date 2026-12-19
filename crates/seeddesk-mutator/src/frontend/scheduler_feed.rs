//! Single shared subscription to `SDScheduler` (pushed on change and at least every 1.5s while work
//! runs) so chat status, sidebar, Merge Manager, and Test Jobs never disagree or wait on
//! host/manager relays. Held only while an active screen consumer needs it, read on a worker
//! thread.

use super::chat_state::AuthoritativeGateProgress;
use super::*;
use crate::events::mpsc::{self as events_mpsc, Receiver, SyncSender};
use seeddesk_workflow::live_gate::{self, LiveGateState};
use seeddesk_workflow::sdscheduler_ipc::{self, OverallStatus, StatusSubscription};
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const RECONNECT_AFTER: Duration = Duration::from_secs(2);
/// How long one pushed status may take to arrive whole once it began.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

enum Reading {
    Status(Arc<OverallStatus>),
    /// The stream is gone (or never came): nothing is known about any
    /// attempt until it is back.
    Lost,
}

struct Wanted {
    subscribed: bool,
    leaving: bool,
}

struct Shared {
    wanted: Mutex<Wanted>,
    reading: Mutex<Option<Reading>>,
    wake: seeddesk_wait::Wake,
}

pub(crate) struct SchedulerFeed {
    /// Where `SDScheduler` listens; `None` for a window that subscribes to
    /// nothing (a headless test, which shows the statuses it chooses).
    socket: Option<PathBuf>,
    shared: Option<Arc<Shared>>,
    worker: Option<JoinHandle<()>>,
    readings: Option<Receiver<()>>,
    wanted: bool,
    status: Option<Arc<OverallStatus>>,
    received_at: Option<Instant>,
}

impl SchedulerFeed {
    pub(crate) fn inert() -> Self {
        Self {
            socket: None,
            shared: None,
            worker: None,
            readings: None,
            wanted: false,
            status: None,
            received_at: None,
        }
    }

    /// A feed of the `SDScheduler` serving the repository whose shared state
    /// is `shared_state`. Its worker starts the first time the stream is
    /// wanted.
    pub(crate) fn subscribing(shared_state: &Path) -> Self {
        let mut feed = Self::inert();
        feed.socket = Some(sdscheduler_ipc::socket_path(shared_state));
        feed
    }

    pub(crate) fn status(&self) -> Option<&Arc<OverallStatus>> {
        self.status.as_ref()
    }

    /// Reject statuses older than within because SDScheduler does not push machine-metric updates.
    pub(crate) fn fresh_status(
        &self,
        now: Instant,
        within: Duration,
    ) -> Option<&Arc<OverallStatus>> {
        self.status.as_ref().filter(|_| {
            self.received_at
                .is_some_and(|at| now.saturating_duration_since(at) < within)
        })
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.readings.as_ref().is_some_and(Receiver::is_ready)
    }

    pub(crate) fn wanted(&self) -> bool {
        self.wanted
    }

    /// Hold the stream while `wanted`, and let it go otherwise. What it last
    /// showed is forgotten once it is no longer wanted.
    pub(crate) fn want(&mut self, wanted: bool) {
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        if !wanted {
            self.status = None;
            self.received_at = None;
            // Discard any buffered reading so re-subscribing never consumes a stale pre-release
            // snapshot.
            if let Some(shared) = &self.shared {
                *shared
                    .reading
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
            }
        }
        if wanted && self.shared.is_none() {
            self.start();
        }
        if let Some(shared) = &self.shared {
            shared
                .wanted
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .subscribed = wanted;
            let _ = shared.wake.wake();
        }
    }

    /// Take what the worker read since the last look: whether the status the
    /// window shows changed.
    pub(crate) fn take(&mut self) -> bool {
        let (Some(readings), Some(shared)) = (self.readings.as_ref(), self.shared.as_ref()) else {
            return false;
        };
        while readings.try_recv().is_ok() {}
        let reading = shared
            .reading
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match reading {
            Some(Reading::Status(status)) if self.wanted => {
                self.status = Some(status);
                self.received_at = Some(seeddesk_core::clock::behaviour());
                true
            }
            Some(Reading::Lost) => {
                self.received_at = None;
                self.status.take().is_some()
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn show_for_test(&mut self, status: OverallStatus) {
        self.status = Some(Arc::new(status));
        self.received_at = Some(seeddesk_core::clock::behaviour());
    }

    fn start(&mut self) {
        let Some(socket) = self.socket.clone() else {
            return;
        };
        let Ok(wake) = seeddesk_wait::Wake::new() else {
            return;
        };
        let shared = Arc::new(Shared {
            wanted: Mutex::new(Wanted {
                subscribed: false,
                leaving: false,
            }),
            reading: Mutex::new(None),
            wake,
        });
        let (sender, receiver) = events_mpsc::sync_channel(1);
        let worker_shared = shared.clone();
        let Ok(worker) = std::thread::Builder::new()
            .name("mutator-scheduler-feed".into())
            .spawn(move || follow(&socket, &worker_shared, &sender))
        else {
            return;
        };
        self.shared = Some(shared);
        self.readings = Some(receiver);
        self.worker = Some(worker);
    }
}

impl Drop for SchedulerFeed {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared
                .wanted
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .leaving = true;
            let _ = shared.wake.wake();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The worker: holds the stream while it is wanted and hands every status it
/// pushes to the window, keeping only the latest one.
fn follow(socket: &Path, shared: &Shared, readings: &SyncSender<()>) {
    let publish = |reading: Reading| {
        *shared
            .reading
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(reading);
        // A full channel already tells the window to look.
        let _ = readings.try_send(());
    };
    let mut subscription: Option<StatusSubscription> = None;
    // Whether the window has been told the stream is gone since it last saw a
    // status: it is told once, however often reconnecting fails.
    let mut said_lost = false;
    // Wait RECONNECT_AFTER after any failure; a stopping service accepts the socket then
    // immediately refuses the subscription.
    let mut pause_before_connecting = false;
    loop {
        let _ = shared.wake.clear();
        let wanted = {
            let wanted = shared
                .wanted
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if wanted.leaving {
                return;
            }
            wanted.subscribed
        };
        if !wanted {
            subscription = None;
            pause_before_connecting = false;
            if seeddesk_wait::ready(
                &shared.wake,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            )
            .is_err()
            {
                return;
            }
            continue;
        }
        if subscription.is_none() {
            if pause_before_connecting {
                pause_before_connecting = false;
                // Looked at again once the pause passes, or at once when the
                // window stops wanting the stream or closes.
                let pause = seeddesk_wait::Once::after(RECONNECT_AFTER);
                if seeddesk_wait::ready(&shared.wake, seeddesk_wait::Interest::Readable, &pause)
                    .is_err()
                {
                    return;
                }
                continue;
            }
            match StatusSubscription::connect(socket, Some(READ_TIMEOUT)) {
                Ok(connected) => subscription = Some(connected),
                Err(_) => {
                    if !said_lost {
                        said_lost = true;
                        publish(Reading::Lost);
                    }
                    pause_before_connecting = true;
                    continue;
                }
            }
        }
        let Some(stream) = subscription.as_mut() else {
            continue;
        };
        if !stream.has_buffered() {
            let watched = [
                (shared.wake.as_fd(), seeddesk_wait::Interest::Readable),
                (stream.as_fd(), seeddesk_wait::Interest::Readable),
            ];
            match seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever) {
                Ok(Some(1)) => {}
                Ok(_) => continue,
                Err(_) => return,
            }
        }
        match stream.next_status() {
            Ok(status) => {
                said_lost = false;
                publish(Reading::Status(Arc::new(status)));
            }
            Err(_) => {
                subscription = None;
                if !said_lost {
                    said_lost = true;
                    publish(Reading::Lost);
                }
                pause_before_connecting = true;
            }
        }
    }
}

impl Mutator {
    pub(super) fn scheduler_feed_wanted(&self) -> bool {
        self.test_jobs.is_some()
            || self.merge_manager_model.validation_attempt().is_some()
            || self
                .chats
                .iter()
                .any(|entry| entry.shared.authoritative_gate_progress.is_some())
    }

    pub(super) fn scheduler_feed_poll_needed(&self) -> bool {
        self.scheduler_feed.is_ready()
            || self.scheduler_feed.wanted() != self.scheduler_feed_wanted()
    }

    pub(super) fn poll_scheduler_feed(&mut self) {
        let wanted = self.scheduler_feed_wanted();
        self.scheduler_feed.want(wanted);
        if self.scheduler_feed.take() {
            self.show_scheduler_status();
        }
    }

    pub(super) fn show_scheduler_status(&mut self) {
        let status = self.scheduler_feed.status().cloned();
        let mut changed = false;
        for mut entry in self.chats.maintained_mut() {
            let shared = &mut entry.shared;
            let Some(progress) = shared.authoritative_gate_progress.as_mut() else {
                continue;
            };
            let live = progress
                .attempt_id
                .as_deref()
                .zip(status.as_deref())
                .and_then(|(attempt, status)| live_gate::observe_in(status, attempt));
            changed |= progress.show_attempt(live.as_ref());
            if let Some(flake) = shared.flake_gate.as_mut() {
                changed |= show_flake_run(flake, live.as_ref());
            }
        }
        if let Some(status) = status.as_deref() {
            changed |= self.merge_manager_model.observe_scheduler(status);
        } else {
            changed |= self.merge_manager_model.forget_scheduler();
        }
        if changed {
            self.frames.invalidate();
        }
    }
}

/// Update a running Flake Gate's capacity-wait, repetition, and ETA from the scheduler attempt (or
/// clear if unknown), returning whether display changed; check lists and verdicts still come from
/// the host's own Flake Gate record.
pub(super) fn show_flake_run(flake: &mut FlakeGateWire, live: Option<&LiveGateState>) -> bool {
    let Some(running) = flake.running.as_mut() else {
        return false;
    };
    let before = (running.queued, running.repetition, running.finish_unix_ms);
    let live = live.cloned().unwrap_or_default();
    running.queued = live.queued;
    running.repetition = live.repetition.map(|repetition| repetition.index);
    running.finish_unix_ms = live.finish_unix_ms;
    before != (running.queued, running.repetition, running.finish_unix_ms)
}

impl AuthoritativeGateProgress {
    /// Take in what this gate's attempt record says now, or that the window
    /// knows nothing of it (the record not opened yet, or the stream gone):
    /// whether what the line shows changed.
    pub(crate) fn show_attempt(&mut self, live: Option<&LiveGateState>) -> bool {
        let before = (
            self.jobs,
            self.eta_unix_ms,
            self.check_failures,
            self.queued,
            self.updating,
        );
        let live = live.cloned().unwrap_or_default();
        self.jobs = live.jobs;
        self.queued = live.queued;
        self.updating = live.updating;
        self.check_failures = live.failed_checks;
        // A queued gate has begun nothing to estimate, and a diagnostic names
        // no finish.
        self.eta_unix_ms = (self.authoritative && (!live.queued || live.updating))
            .then_some(live.finish_unix_ms)
            .flatten();
        before
            != (
                self.jobs,
                self.eta_unix_ms,
                self.check_failures,
                self.queued,
                self.updating,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    fn await_reading(feed: &SchedulerFeed) {
        let wake = feed
            .readings
            .as_ref()
            .expect("a wanted feed runs its worker")
            .subscribe()
            .unwrap();
        while !feed.is_ready() {
            assert!(
                seeddesk_wait::ready(
                    &*wake,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Once::after(Duration::from_secs(60)),
                )
                .unwrap(),
                "the worker hands over what SDScheduler pushed"
            );
            let _ = wake.clear();
        }
    }

    #[test]
    fn a_flake_run_stands_where_its_attempt_record_says() {
        let mut flake: FlakeGateWire = serde_json::from_value(serde_json::json!({
            "required_repetitions": 5, "checks": [], "omitted": 0,
            "running": {"elapsed_millis": 0, "check": "root:fixture::one",
                        "tests_done": 0, "tests_total": 1},
        }))
        .unwrap();
        let record: sdscheduler_ipc::AttemptStatus = serde_json::from_value(serde_json::json!({
            "attempt_id": "a", "repetition": 3, "repetitions": 5, "eta_unix_ms": 70_000,
        }))
        .unwrap();
        assert!(show_flake_run(
            &mut flake,
            Some(&LiveGateState::of_attempt(&record))
        ));
        let running = flake.running.as_ref().unwrap();
        assert_eq!(running.repetition, Some(3));
        assert_eq!(running.finish_unix_ms, Some(70_000));
        assert_eq!(
            running.check.as_deref(),
            Some("root:fixture::one"),
            "the check is the Flake Gate's own"
        );
        assert!(!show_flake_run(
            &mut flake,
            Some(&LiveGateState::of_attempt(&record))
        ));
        assert!(show_flake_run(&mut flake, None));
        assert_eq!(flake.running.as_ref().unwrap().repetition, None);
    }

    #[test]
    fn the_feed_shows_what_the_scheduler_pushes_and_forgets_it_when_the_stream_goes() {
        let shared = tempfile::tempdir().unwrap();
        let socket = sdscheduler_ipc::socket_path(shared.path());
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let mut feed = SchedulerFeed::subscribing(shared.path());
        assert!(
            feed.readings.is_none(),
            "nothing runs before the stream is wanted"
        );

        feed.want(true);
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert_eq!(request.trim_end(), r#"{"command":"subscribe"}"#);
        writeln!(
            stream,
            r#"{{"revision": 3, "features": ["attempt_progress_v1"], "attempts": [{{"attempt_id": "gate-1", "jobs": {{"passed": 2}}}}]}}"#
        )
        .unwrap();
        await_reading(&feed);
        assert!(feed.take());
        let shown = live_gate::observe_in(feed.status().unwrap(), "gate-1").unwrap();
        assert_eq!(shown.jobs.unwrap().passed, 2);

        drop(stream);
        await_reading(&feed);
        assert!(feed.take());
        assert!(feed.status().is_none());

        feed.want(false);
        assert!(feed.status().is_none());
    }
}

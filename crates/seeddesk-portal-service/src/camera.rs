//! Observed activity in the host's visible PipeWire graph: running Camera-role
//! nodes and active readers of open microphones.
//!
//! This is metadata, not camera permission or a device-off guarantee. Direct
//! device users, hidden globals, missing providers and actual transmitted frames
//! are outside this observer's coverage. No stream or device is opened.

use seeddesk_core::clock;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod graph;
pub mod pipewire;
mod watcher;
mod worker;

// Keep the existing façade's types available to the panel and its fixtures.
#[allow(unused_imports)]
pub use graph::{
    CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
    MicrophoneStarts, MicrophoneUse, RunningCameraNode,
};

/// How long the desktop remembers a camera start, in addition to requiring it
/// to have been read at least once.
pub const RECENT_START: Duration = Duration::from_secs(3);

#[cfg(not(test))]
static HOST: std::sync::OnceLock<CameraObserver> = std::sync::OnceLock::new();

/// Static caches do not drop on generation exit; dropping this guard stops and joins the watcher
/// thread.
pub struct Lifetime;

impl Drop for Lifetime {
    fn drop(&mut self) {
        #[cfg(not(test))]
        if let Some(host) = HOST.get() {
            host.shutdown();
        }
        #[cfg(test)]
        if let Some(host) = FIXTURE.with(|held| held.borrow().clone()) {
            host.shutdown();
        }
    }
}

/// Start this desktop's camera watcher once for this generation. Existing
/// desktop Clock events read the mailbox; camera observation adds no periodic
/// desktop wake.
#[cfg(not(test))]
pub fn adopt(uid: u32) {
    HOST.get_or_init(|| CameraObserver::start(uid));
}

#[cfg(test)]
pub fn adopt(_uid: u32) {}

pub fn snapshot() -> Arc<CameraSnapshot> {
    #[cfg(not(test))]
    {
        #[cfg(feature = "test-support")]
        if let Some(host) = FIXTURE.with(|held| held.borrow().clone()) {
            return host.snapshot();
        }
        HOST.get().map(CameraObserver::snapshot).unwrap_or_default()
    }
    #[cfg(test)]
    {
        FIXTURE.with(|held| {
            held.borrow()
                .as_ref()
                .map(|host| host.snapshot())
                .unwrap_or_default()
        })
    }
}

pub fn refresh() {
    #[cfg(feature = "test-support")]
    if let Some(host) = FIXTURE.with(|held| held.borrow().clone()) {
        host.refresh();
        return;
    }
    #[cfg(not(test))]
    if let Some(host) = HOST.get() {
        host.refresh();
    }
    #[cfg(test)]
    FIXTURE.with(|held| {
        if let Some(host) = held.borrow().as_ref() {
            host.refresh();
        }
    });
}

/// A failed worker launch has no receiver for retry commands. Keep that
/// distinct from an unavailable endpoint whose watcher thread can reconnect.
pub fn can_refresh() -> bool {
    #[cfg(not(test))]
    {
        #[cfg(feature = "test-support")]
        if FIXTURE.with(|held| held.borrow().is_some()) {
            return true;
        }
        HOST.get().is_some_and(CameraObserver::can_refresh)
    }
    #[cfg(test)]
    {
        FIXTURE.with(|held| held.borrow().is_some())
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FIXTURE: std::cell::RefCell<Option<Arc<CameraObserver>>> = const { std::cell::RefCell::new(None) };
}

/// Thread-local shell fixture; dropping restores the prior observation. No
/// fixture invokes PipeWire or depends on worker scheduling or machine time.
#[cfg(any(test, feature = "test-support"))]
pub fn stand_in(snapshot: CameraSnapshot) -> StandIn {
    let mailbox = Arc::new(Mailbox::new());
    mailbox.publish(
        snapshot,
        false,
        MicrophoneStarts::default(),
        clock::behaviour(),
    );
    let host = Arc::new(CameraObserver {
        mailbox: Arc::clone(&mailbox),
        worker: Mutex::new(None),
    });
    let previous = FIXTURE.with(|held| held.replace(Some(host)));
    StandIn { previous, mailbox }
}

#[cfg(any(test, feature = "test-support"))]
pub struct StandIn {
    previous: Option<Arc<CameraObserver>>,
    mailbox: Arc<Mailbox>,
}

#[cfg(any(test, feature = "test-support"))]
impl StandIn {
    pub fn publish(&self, snapshot: CameraSnapshot) {
        self.publish_started(snapshot, false, MicrophoneStarts::default());
    }

    pub fn publish_started(
        &self,
        snapshot: CameraSnapshot,
        started: bool,
        microphone_starts: MicrophoneStarts,
    ) {
        self.mailbox
            .publish(snapshot, started, microphone_starts, clock::behaviour());
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for StandIn {
    fn drop(&mut self) {
        FIXTURE.with(|held| {
            held.replace(self.previous.take());
        });
    }
}

/// One camera watcher per desktop generation. Starting and refreshing return
/// at once; connecting to PipeWire, spawning the watcher process, reading its
/// reports and restarting after failures run on the watcher thread.
pub struct CameraObserver {
    mailbox: Arc<Mailbox>,
    worker: Mutex<Option<worker::Worker>>,
}

impl CameraObserver {
    #[cfg(not(test))]
    pub fn start(uid: u32) -> Self {
        let mailbox = Arc::new(Mailbox::new());
        let worker = match watcher::start(uid, Arc::clone(&mailbox)) {
            Ok(worker) => Some(worker),
            Err(reason) => {
                mailbox.publish(
                    CameraSnapshot {
                        coverage: CameraCoverage::Unavailable { reason },
                        ..CameraSnapshot::default()
                    },
                    false,
                    MicrophoneStarts::default(),
                    clock::behaviour(),
                );
                None
            }
        };
        Self {
            mailbox,
            worker: Mutex::new(worker),
        }
    }

    pub fn snapshot(&self) -> Arc<CameraSnapshot> {
        self.mailbox.read(clock::behaviour())
    }

    /// Ask the watcher thread to try again immediately when nothing is being
    /// watched. Ignored while the standing report is covered; repeated
    /// requests coalesce into one pending wake.
    pub fn refresh(&self) {
        if let Some(worker) = self.worker.lock().unwrap().as_ref() {
            worker.refresh();
        }
    }

    fn can_refresh(&self) -> bool {
        self.worker
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(worker::Worker::is_running)
    }

    fn shutdown(&self) {
        // Drop worker lock before joining so reads and refreshes never block on shutdown.
        let worker = self.worker.lock().unwrap().take();
        drop(worker);
    }
}

impl Drop for CameraObserver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, Debug)]
struct Start {
    at: Instant,
    read: bool,
}

struct Published {
    latest: Arc<CameraSnapshot>,
    camera_start: Option<Start>,
    recording_start: Option<Start>,
    unlisted_start: Option<Start>,
}

fn advance_start(slot: &mut Option<Start>, now: Instant) -> bool {
    match slot.as_mut() {
        Some(start) if start.read && now.saturating_duration_since(start.at) >= RECENT_START => {
            *slot = None;
            false
        }
        Some(start) => {
            start.read = true;
            true
        }
        None => false,
    }
}

struct Mailbox {
    held: seeddesk_wait::Shared<Published>,
}

impl Mailbox {
    fn new() -> Self {
        Self {
            held: seeddesk_wait::Shared::new(Published {
                latest: Arc::new(CameraSnapshot::default()),
                camera_start: None,
                recording_start: None,
                unlisted_start: None,
            }),
        }
    }

    fn publish(
        &self,
        mut snapshot: CameraSnapshot,
        started: bool,
        microphone_starts: MicrophoneStarts,
        now: Instant,
    ) {
        snapshot.recent = false;
        snapshot.microphones.recording_recent = false;
        snapshot.microphones.unlisted_recent = false;
        let snapshot = Arc::new(snapshot);
        self.held.update(|held| {
            held.latest = snapshot;
            if started {
                held.camera_start = Some(Start {
                    at: now,
                    read: false,
                });
            }
            if microphone_starts.recording {
                held.recording_start = Some(Start {
                    at: now,
                    read: false,
                });
            }
            if microphone_starts.unlisted {
                held.unlisted_start = Some(Start {
                    at: now,
                    read: false,
                });
            }
        });
    }

    /// Return the latest snapshot with each recent-start flag set while its
    /// start has not yet reached [`RECENT_START`] age and been read at least
    /// once.
    fn read(&self, now: Instant) -> Arc<CameraSnapshot> {
        let mut held = self.held.lock();
        let recent = advance_start(&mut held.camera_start, now);
        let recording_recent = advance_start(&mut held.recording_start, now);
        let unlisted_recent = advance_start(&mut held.unlisted_start, now);
        if held.latest.recent == recent
            && held.latest.microphones.recording_recent == recording_recent
            && held.latest.microphones.unlisted_recent == unlisted_recent
        {
            Arc::clone(&held.latest)
        } else {
            let mut snapshot = (*held.latest).clone();
            snapshot.recent = recent;
            snapshot.microphones.recording_recent = recording_recent;
            snapshot.microphones.unlisted_recent = unlisted_recent;
            Arc::new(snapshot)
        }
    }

    fn is_covered(&self) -> bool {
        self.held.lock().latest.covered()
    }
}

#[cfg(test)]
mod tests;

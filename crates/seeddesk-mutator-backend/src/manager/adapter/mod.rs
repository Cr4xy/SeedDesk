use super::{
    limits::{MANAGER_HEALTH_CHECK_INTERVAL, MAX_QUEUED_MANAGER_EVENTS},
    model::ManagerFeedMessage,
};
use crate::diagnostic_line;
use crate::events::mpsc::{self, Receiver, SyncSender};
use seeddesk_workflow::merge_manager_protocol::{ManagerRequest, ManagerResponse};
use std::{
    path::{Path, PathBuf},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Instant,
};

mod actions;
mod lifecycle;
mod transport;

pub use actions::*;
pub use lifecycle::*;
#[cfg(test)]
pub(super) use transport::read_manager_response_with_retries;
pub use transport::*;

pub struct MergeManagerAdapter {
    pub executable: Option<PathBuf>,
    pub canonical_root: PathBuf,
    pub socket_path: Option<PathBuf>,
    pub feed_sender: mpsc::SyncSender<ManagerFeedMessage>,
    pub feed: Receiver<ManagerFeedMessage>,
    pub child: Option<Child>,
    pub subscription_started: bool,
    /// Owned by the in-flight snapshot-refresh worker until it exits (even on refusal, timeout, or
    /// panic) so a failed fetch never leaves the window thinking one is still active.
    pub snapshot_refresh_active: Arc<AtomicBool>,
    pub next_restart_at: Option<Instant>,
    pub restart_backoff: ManagerRestartBackoff,
    pub consecutive_health_failures: u32,
    pub orphan_owner: Option<ManagerOwnerIdentity>,
    pub lifecycle_sender: SyncSender<ManagerLifecycleResult>,
    pub lifecycle_receiver: Receiver<ManagerLifecycleResult>,
    pub lifecycle_pending: Option<u64>,
    pub next_lifecycle_serial: u64,
}

/// The snapshot-refresh worker's claim on its window's single fetch slot.
/// Releasing it on drop is what makes a fetch that answers nothing — refused,
/// timed out, or unwound — still end as a fetch that is over.
pub struct SnapshotRefreshSlot(pub Arc<AtomicBool>);

impl Drop for SnapshotRefreshSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl MergeManagerAdapter {
    pub fn start(executable: Option<&Path>, canonical_root: &Path) -> Self {
        let (sender, feed) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
        let (lifecycle_sender, lifecycle_receiver) = mpsc::sync_channel(1);
        let adapter = Self {
            executable: executable.map(Path::to_path_buf),
            canonical_root: canonical_root.to_path_buf(),
            socket_path: None,
            feed_sender: sender,
            feed,
            child: None,
            subscription_started: false,
            snapshot_refresh_active: Arc::new(AtomicBool::new(false)),
            next_restart_at: executable.map(|_| seeddesk_core::clock::behaviour()),
            restart_backoff: ManagerRestartBackoff::default(),
            consecutive_health_failures: 0,
            orphan_owner: None,
            lifecycle_sender,
            lifecycle_receiver,
            lifecycle_pending: None,
            next_lifecycle_serial: 1,
        };
        if executable.is_none() {
            adapter.report_offline(
                "SEEDDESK_MERGE_MANAGER_PATH is not available in this generation".to_owned(),
            );
        }
        adapter
    }

    pub fn poll_lifecycle(&mut self) {
        // Restart backoff, health cadence and refresh holds are the
        // adapter's own schedule: behaviour time.
        self.poll_lifecycle_at(seeddesk_core::clock::behaviour());
    }

    pub fn lifecycle_poll_needed(&self, now: Instant, child_exited: bool) -> bool {
        (child_exited && self.child.is_some())
            || self.lifecycle_receiver.is_ready()
            || (self.socket_path.is_some() && !self.subscription_started)
            || (self.executable.is_some()
                && self.lifecycle_pending.is_none()
                && self.next_restart_at.is_none_or(|deadline| now >= deadline))
    }

    pub fn poll_lifecycle_at(&mut self, now: Instant) {
        if self.reap_exited_child(now) {
            return;
        }
        self.poll_lifecycle_result(now);
        if self.socket_path.is_some() {
            self.start_subscription();
        }
        if self.executable.is_none() || self.lifecycle_pending.is_some() {
            return;
        }
        if self.next_restart_at.is_some_and(|deadline| now < deadline) {
            return;
        }
        let serial = self.allocate_lifecycle_serial();
        let Some(executable) = self.executable.clone() else {
            return;
        };
        match spawn_manager_health_observation(
            serial,
            executable,
            self.canonical_root.clone(),
            self.socket_path.clone(),
            self.child.is_some(),
            self.lifecycle_sender.clone(),
        ) {
            Ok(()) => self.lifecycle_pending = Some(serial),
            Err(error) => self.schedule_restart(now, format!("{error:#}")),
        }
    }

    /// Reap non-blockingly; returning true stops this poll from immediately triggering the new
    /// restart delay.
    pub fn reap_exited_child(&mut self, now: Instant) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                self.orphan_owner = None;
                self.schedule_restart(now, format!("merge manager exited with {status}"));
                true
            }
            Ok(None) => false,
            Err(error) => {
                self.orphan_owner = None;
                let _ =
                    diagnostic_line(format!("mutator_merge_manager_reap_failed error={error}\n"));
                self.start_child_termination(
                    now,
                    format!("inspect merge-manager process: {error}"),
                );
                true
            }
        }
    }

    pub fn record_manager_contact(&mut self, now: Instant) {
        self.restart_backoff.reset();
        self.consecutive_health_failures = 0;
        self.orphan_owner = None;
        self.next_restart_at = Some(now + MANAGER_HEALTH_CHECK_INTERVAL);
    }

    pub fn note_feed(&mut self, message: &ManagerFeedMessage) {
        if matches!(
            message,
            ManagerFeedMessage::Payload(_) | ManagerFeedMessage::Events(_)
        ) {
            self.restart_backoff.reset();
            self.consecutive_health_failures = 0;
            self.orphan_owner = None;
        }
    }

    /// Fetches a fresh snapshot off the frame loop (needed mid-stream because subscriptions only
    /// re-snapshot on reconnect); failed fetches emit nothing since reconnects handle recovery.
    /// Returns whether a worker is active; callers must bound holds by time because refusals,
    /// timeouts, or panics end the worker silently.
    pub fn request_snapshot_refresh(&self) -> bool {
        let Some(socket_path) = self.socket_path.clone() else {
            return false;
        };
        if self.snapshot_refresh_active.swap(true, Ordering::AcqRel) {
            return true;
        }
        let sender = self.feed_sender.clone();
        let active = Arc::clone(&self.snapshot_refresh_active);
        match thread::Builder::new()
            .name("mutator-merge-manager-snapshot".to_owned())
            .spawn(move || {
                let _slot = SnapshotRefreshSlot(active);
                if let Ok(response @ ManagerResponse::Snapshot { .. }) =
                    manager_round_trip(&socket_path, &ManagerRequest::Snapshot)
                {
                    let _ = sender.send(ManagerFeedMessage::Payload(response));
                }
            }) {
            Ok(_) => true,
            Err(error) => {
                self.snapshot_refresh_active.store(false, Ordering::Release);
                let _ = diagnostic_line(format!(
                    "mutator_merge_manager_snapshot_start_failed error={}\n",
                    serde_json::to_string(&error.to_string()).unwrap_or_default()
                ));
                false
            }
        }
    }
}

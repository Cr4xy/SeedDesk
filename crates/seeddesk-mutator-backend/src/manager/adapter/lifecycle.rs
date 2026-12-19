use super::super::{
    limits::{
        MANAGER_ACTION_TIMEOUT, MANAGER_HEALTH_CHECK_INTERVAL, MANAGER_HEALTH_FAILURE_LIMIT,
        MANAGER_OWNER_RECORD_SCHEMA, MANAGER_OWNER_STATUS_SCHEMA, MANAGER_RESTART_INITIAL_BACKOFF,
        MANAGER_RESTART_MAX_BACKOFF, MANAGER_SNAPSHOT_REFRESH_HOLD,
    },
    model::ManagerFeedMessage,
};
use super::{manager_ping, manager_subscription_loop, MergeManagerAdapter};
use crate::events::mpsc::SyncSender;
use crate::{command_stdout_with_timeout, mutator_panic_detail, terminate_process_tree};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Computes the next snapshot-refresh hold where `start()` launches the fetch and reports whether
/// it actually left the window. Active holds suppress new requests, while an unstarted fetch sets
/// no hold so the next event retries immediately.
pub fn next_snapshot_refresh_hold(
    hold: Option<Instant>,
    now: Instant,
    start: impl FnOnce() -> bool,
) -> Option<Instant> {
    if hold.is_some_and(|until| now < until) {
        return hold;
    }
    start().then(|| now + MANAGER_SNAPSHOT_REFRESH_HOLD)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManagerOwnerIdentity {
    pub schema: u32,
    pub uid: u32,
    pub pid: u32,
    pub process_group_id: i32,
    pub start_ticks: u64,
    pub executable_device: u64,
    pub executable_inode: u64,
    pub socket_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerOwnerStatus {
    Free {
        schema: u32,
    },
    Owned {
        schema: u32,
        owner: ManagerOwnerIdentity,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerOwnerRecovery {
    Recovered {
        schema: u32,
        pid: u32,
    },
    NoOwner {
        schema: u32,
    },
    Responsive {
        schema: u32,
        owner: ManagerOwnerIdentity,
    },
    Refused {
        schema: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnownedManagerDecision {
    Spawn,
    Wait(ManagerOwnerIdentity),
    Recover(ManagerOwnerIdentity),
}

pub enum ManagerHealthObservation {
    Contact(PathBuf),
    OwnedChildUnresponsive(PathBuf),
    Unowned {
        socket_path: PathBuf,
        owner_status: ManagerOwnerStatus,
    },
}

pub enum ManagerLifecycleOutcome {
    Health(Result<ManagerHealthObservation>),
    Recovery {
        expected: ManagerOwnerIdentity,
        outcome: Result<ManagerOwnerRecovery>,
    },
    Terminated {
        reason: String,
    },
}

pub struct ManagerLifecycleResult {
    serial: u64,
    outcome: ManagerLifecycleOutcome,
}

pub fn resolve_manager_socket_path(executable: &Path, canonical_root: &Path) -> Result<PathBuf> {
    let path = command_stdout_with_timeout(
        Command::new(executable)
            .arg("--repo")
            .arg(canonical_root)
            .arg("socket-path"),
        "ask merge manager for its socket path",
        MANAGER_ACTION_TIMEOUT,
    )?;
    let path = PathBuf::from(path.trim());
    if !path.is_absolute() {
        bail!(
            "merge manager returned non-absolute socket path {}",
            path.display()
        );
    }
    Ok(path)
}

pub fn spawn_manager_health_observation(
    serial: u64,
    executable: PathBuf,
    canonical_root: PathBuf,
    socket_path: Option<PathBuf>,
    owned_child: bool,
    sender: SyncSender<ManagerLifecycleResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-merge-manager-health".to_owned())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let socket_path = match socket_path {
                    Some(path) => path,
                    None => resolve_manager_socket_path(&executable, &canonical_root)?,
                };
                if manager_ping(&socket_path).is_ok() {
                    return Ok(ManagerHealthObservation::Contact(socket_path));
                }
                if owned_child {
                    return Ok(ManagerHealthObservation::OwnedChildUnresponsive(
                        socket_path,
                    ));
                }
                let owner_status = manager_owner_status(&executable, &canonical_root)?;
                if let ManagerOwnerStatus::Owned { owner, .. } = &owner_status {
                    if manager_ping(&owner.socket_path).is_ok() {
                        return Ok(ManagerHealthObservation::Contact(owner.socket_path.clone()));
                    }
                }
                Ok(ManagerHealthObservation::Unowned {
                    socket_path,
                    owner_status,
                })
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "merge-manager health observation panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(ManagerLifecycleResult {
                serial,
                outcome: ManagerLifecycleOutcome::Health(outcome),
            });
        })
        .map(|_| ())
        .context("start merge-manager health observation")
}

pub fn spawn_manager_recovery(
    serial: u64,
    executable: PathBuf,
    canonical_root: PathBuf,
    expected: ManagerOwnerIdentity,
    sender: SyncSender<ManagerLifecycleResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-merge-manager-recovery".to_owned())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recover_manager_owner(&executable, &canonical_root, &expected)
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "merge-manager recovery panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(ManagerLifecycleResult {
                serial,
                outcome: ManagerLifecycleOutcome::Recovery { expected, outcome },
            });
        })
        .map(|_| ())
        .context("start merge-manager recovery")
}

pub fn spawn_manager_termination(
    serial: u64,
    child: Child,
    reason: String,
    sender: SyncSender<ManagerLifecycleResult>,
) -> Result<()> {
    // Hold second Arc outside closure so failed thread::Builder::spawn does not drop and orphan
    // Child.
    let child = Arc::new(Mutex::new(Some(child)));
    let worker_child = Arc::clone(&child);
    let result = thread::Builder::new()
        .name("mutator-merge-manager-termination".to_owned())
        .spawn(move || {
            let child = worker_child.lock().ok().and_then(|mut child| child.take());
            let Some(mut child) = child else {
                return;
            };
            terminate_process_tree(&mut child);
            let _ = sender.send(ManagerLifecycleResult {
                serial,
                outcome: ManagerLifecycleOutcome::Terminated { reason },
            });
        });
    match result {
        Ok(_) => Ok(()),
        Err(error) => {
            if let Ok(mut child) = child.lock() {
                if let Some(mut child) = child.take() {
                    terminate_process_tree(&mut child);
                }
            }
            Err(error).context("start merge-manager termination")
        }
    }
}

pub fn decide_unowned_manager(
    status: ManagerOwnerStatus,
    observed_owner: &mut Option<ManagerOwnerIdentity>,
    consecutive_failures: &mut u32,
) -> UnownedManagerDecision {
    match status {
        ManagerOwnerStatus::Free { .. } => {
            *observed_owner = None;
            *consecutive_failures = 0;
            UnownedManagerDecision::Spawn
        }
        ManagerOwnerStatus::Owned { owner, .. } => {
            if observed_owner.as_ref() == Some(&owner) {
                *consecutive_failures = consecutive_failures.saturating_add(1);
            } else {
                *observed_owner = Some(owner.clone());
                *consecutive_failures = 1;
            }
            if *consecutive_failures >= MANAGER_HEALTH_FAILURE_LIMIT {
                UnownedManagerDecision::Recover(owner)
            } else {
                UnownedManagerDecision::Wait(owner)
            }
        }
    }
}

#[derive(Debug)]
pub struct ManagerRestartBackoff {
    pub next_delay: Duration,
}

impl Default for ManagerRestartBackoff {
    fn default() -> Self {
        Self {
            next_delay: MANAGER_RESTART_INITIAL_BACKOFF,
        }
    }
}

impl ManagerRestartBackoff {
    pub fn failure_delay(&mut self) -> Duration {
        let delay = self.next_delay;
        self.next_delay = self
            .next_delay
            .saturating_mul(2)
            .min(MANAGER_RESTART_MAX_BACKOFF);
        delay
    }

    pub fn reset(&mut self) {
        self.next_delay = MANAGER_RESTART_INITIAL_BACKOFF;
    }
}

impl MergeManagerAdapter {
    pub(super) fn allocate_lifecycle_serial(&mut self) -> u64 {
        let serial = self.next_lifecycle_serial;
        self.next_lifecycle_serial = self.next_lifecycle_serial.wrapping_add(1).max(1);
        serial
    }

    pub(super) fn poll_lifecycle_result(&mut self, now: Instant) {
        let Ok(result) = self.lifecycle_receiver.try_recv() else {
            return;
        };
        if self.lifecycle_pending != Some(result.serial) {
            return;
        }
        // Clear before handling outcome so a panic caught by frontend recovery does not strand the
        // slot.
        self.lifecycle_pending = None;
        match result.outcome {
            ManagerLifecycleOutcome::Health(Err(error)) => {
                self.schedule_restart(now, format!("{error:#}"));
            }
            ManagerLifecycleOutcome::Health(Ok(ManagerHealthObservation::Contact(path))) => {
                if self.socket_path.as_ref() != Some(&path) {
                    self.socket_path = Some(path);
                    self.subscription_started = false;
                    self.start_subscription();
                }
                self.record_manager_contact(now);
            }
            ManagerLifecycleOutcome::Health(Ok(
                ManagerHealthObservation::OwnedChildUnresponsive(path),
            )) => {
                self.socket_path.get_or_insert(path);
                // Child may exit before worker result arrives; schedule immediate restart instead
                // of applying to orphan.
                if self.child.is_none() {
                    self.next_restart_at = Some(now);
                    return;
                }
                self.consecutive_health_failures =
                    self.consecutive_health_failures.saturating_add(1);
                if self.consecutive_health_failures < MANAGER_HEALTH_FAILURE_LIMIT {
                    self.next_restart_at = Some(now + MANAGER_HEALTH_CHECK_INTERVAL);
                    self.report_offline(format!(
                        "merge manager health check failed ({}/{}); retrying before restart",
                        self.consecutive_health_failures, MANAGER_HEALTH_FAILURE_LIMIT
                    ));
                } else {
                    self.start_unhealthy_child_termination(now);
                }
            }
            ManagerLifecycleOutcome::Health(Ok(ManagerHealthObservation::Unowned {
                socket_path,
                owner_status,
            })) => {
                self.socket_path.get_or_insert(socket_path);
                if self.child.is_some() {
                    self.next_restart_at = Some(now);
                    return;
                }
                match decide_unowned_manager(
                    owner_status,
                    &mut self.orphan_owner,
                    &mut self.consecutive_health_failures,
                ) {
                    UnownedManagerDecision::Spawn => self.spawn_manager(now),
                    UnownedManagerDecision::Wait(owner) => {
                        self.next_restart_at = Some(now + MANAGER_HEALTH_CHECK_INTERVAL);
                        self.report_offline(format!(
                            "orphan merge manager {} failed health check ({}/{}); recovery requires repeated failure of this exact process",
                            owner.pid,
                            self.consecutive_health_failures,
                            MANAGER_HEALTH_FAILURE_LIMIT
                        ));
                    }
                    UnownedManagerDecision::Recover(owner) => {
                        self.start_orphan_recovery(now, owner)
                    }
                }
            }
            ManagerLifecycleOutcome::Recovery { expected, outcome } => {
                if self.orphan_owner.as_ref() != Some(&expected) {
                    self.next_restart_at = Some(now);
                    return;
                }
                self.apply_orphan_recovery(now, outcome);
            }
            ManagerLifecycleOutcome::Terminated { reason } => {
                self.consecutive_health_failures = 0;
                self.orphan_owner = None;
                self.schedule_restart(now, reason);
            }
        }
    }

    fn spawn_manager(&mut self, now: Instant) {
        let Some(executable) = self.executable.as_ref() else {
            self.report_offline("merge-manager executable is unavailable".to_owned());
            return;
        };
        match Command::new(executable)
            .arg("--repo")
            .arg(&self.canonical_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
        {
            Ok(child) => {
                self.child = Some(child);
                self.orphan_owner = None;
                self.consecutive_health_failures = 0;
                self.next_restart_at = Some(now + MANAGER_HEALTH_CHECK_INTERVAL);
            }
            Err(error) => {
                self.schedule_restart(now, format!("start merge manager: {error}"));
            }
        }
    }

    fn start_orphan_recovery(&mut self, now: Instant, expected: ManagerOwnerIdentity) {
        let Some(executable) = self.executable.clone() else {
            self.report_offline("merge-manager executable is unavailable".to_owned());
            return;
        };
        let serial = self.allocate_lifecycle_serial();
        match spawn_manager_recovery(
            serial,
            executable,
            self.canonical_root.clone(),
            expected,
            self.lifecycle_sender.clone(),
        ) {
            Ok(()) => self.lifecycle_pending = Some(serial),
            Err(error) => self.schedule_restart(now, format!("{error:#}")),
        }
    }

    fn apply_orphan_recovery(&mut self, now: Instant, recovery: Result<ManagerOwnerRecovery>) {
        match recovery {
            Ok(ManagerOwnerRecovery::Recovered { pid, .. }) => {
                self.orphan_owner = None;
                self.consecutive_health_failures = 0;
                self.schedule_restart(now, format!("recovered orphan merge manager {pid}"));
            }
            Ok(ManagerOwnerRecovery::NoOwner { .. }) => {
                self.orphan_owner = None;
                self.consecutive_health_failures = 0;
                self.spawn_manager(now);
            }
            Ok(ManagerOwnerRecovery::Responsive { owner, .. }) => {
                if self.socket_path.as_ref() != Some(&owner.socket_path) {
                    self.socket_path = Some(owner.socket_path);
                    self.subscription_started = false;
                    self.start_subscription();
                }
                self.record_manager_contact(now);
            }
            Ok(ManagerOwnerRecovery::Refused { reason, .. }) => {
                self.orphan_owner = None;
                self.consecutive_health_failures = 0;
                self.next_restart_at = Some(now + MANAGER_HEALTH_CHECK_INTERVAL);
                self.report_offline(format!(
                    "merge-manager orphan recovery safely refused: {reason}"
                ));
            }
            Err(error) => {
                self.orphan_owner = None;
                self.consecutive_health_failures = 0;
                self.schedule_restart(now, format!("recover orphan merge manager: {error:#}"));
            }
        }
    }

    pub(super) fn start_subscription(&mut self) {
        if self.subscription_started {
            return;
        }
        let Some(path) = self.socket_path.clone() else {
            return;
        };
        let sender = self.feed_sender.clone();
        match thread::Builder::new()
            .name("mutator-merge-manager-feed".to_owned())
            .spawn(move || manager_subscription_loop(&path, &sender))
        {
            Ok(_) => self.subscription_started = true,
            Err(error) => {
                self.report_offline(format!("start merge-manager status subscription: {error}"))
            }
        }
    }

    pub(super) fn schedule_restart(&mut self, now: Instant, detail: String) {
        let delay = self.restart_backoff.failure_delay();
        self.next_restart_at = Some(now + delay);
        self.report_offline(format!(
            "{detail}; retrying merge manager in {} second(s)",
            delay.as_secs()
        ));
    }

    fn start_unhealthy_child_termination(&mut self, now: Instant) {
        self.start_child_termination(
            now,
            format!(
                "merge manager failed {MANAGER_HEALTH_FAILURE_LIMIT} consecutive health checks"
            ),
        );
    }

    pub(super) fn start_child_termination(&mut self, now: Instant, reason: String) {
        let Some(child) = self.child.take() else {
            return;
        };
        let serial = self.allocate_lifecycle_serial();
        match spawn_manager_termination(serial, child, reason, self.lifecycle_sender.clone()) {
            Ok(()) => self.lifecycle_pending = Some(serial),
            Err(error) => {
                // `spawn_manager_termination` kills and queues the child for
                // reaping even when it cannot start its worker.
                self.child = None;
                self.schedule_restart(now, format!("{error:#}"));
            }
        }
    }

    pub(super) fn report_offline(&self, detail: String) {
        // Use try_send so Wayland never blocks; a full channel already has newer manager events.
        let _ = self
            .feed_sender
            .try_send(ManagerFeedMessage::Offline(detail));
    }
}

pub fn manager_owner_status(
    executable: &Path,
    canonical_root: &Path,
) -> Result<ManagerOwnerStatus> {
    let output = command_stdout_with_timeout(
        Command::new(executable)
            .arg("--repo")
            .arg(canonical_root)
            .arg("owner-status"),
        "inspect merge-manager owner",
        MANAGER_ACTION_TIMEOUT,
    )?;
    let status: ManagerOwnerStatus =
        serde_json::from_str(output.trim()).context("decode merge-manager owner status")?;
    match &status {
        ManagerOwnerStatus::Free { schema } | ManagerOwnerStatus::Owned { schema, .. }
            if *schema != MANAGER_OWNER_STATUS_SCHEMA =>
        {
            bail!(
                "merge-manager owner status schema is {schema}, expected {MANAGER_OWNER_STATUS_SCHEMA}"
            );
        }
        ManagerOwnerStatus::Owned { owner, .. } if owner.schema != MANAGER_OWNER_RECORD_SCHEMA => {
            bail!(
                "merge-manager owner record schema is {}, expected {MANAGER_OWNER_RECORD_SCHEMA}",
                owner.schema
            );
        }
        _ => {}
    }
    Ok(status)
}

pub fn recover_manager_owner(
    executable: &Path,
    canonical_root: &Path,
    expected: &ManagerOwnerIdentity,
) -> Result<ManagerOwnerRecovery> {
    if expected.schema != MANAGER_OWNER_RECORD_SCHEMA {
        bail!(
            "refusing recovery for owner schema {}, expected {MANAGER_OWNER_RECORD_SCHEMA}",
            expected.schema
        );
    }
    let expected_json = serde_json::to_string(expected).context("encode expected manager owner")?;
    let output = command_stdout_with_timeout(
        Command::new(executable)
            .arg("--repo")
            .arg(canonical_root)
            .arg("recover-unresponsive")
            .arg("--expected-owner-json")
            .arg(expected_json),
        "recover unresponsive merge-manager owner",
        MANAGER_ACTION_TIMEOUT + Duration::from_secs(6),
    )?;
    let recovery: ManagerOwnerRecovery =
        serde_json::from_str(output.trim()).context("decode merge-manager recovery result")?;
    let schema = match &recovery {
        ManagerOwnerRecovery::Recovered { schema, .. }
        | ManagerOwnerRecovery::NoOwner { schema }
        | ManagerOwnerRecovery::Responsive { schema, .. }
        | ManagerOwnerRecovery::Refused { schema, .. } => *schema,
    };
    if schema != MANAGER_OWNER_STATUS_SCHEMA {
        bail!("merge-manager recovery schema is {schema}, expected {MANAGER_OWNER_STATUS_SCHEMA}");
    }
    if matches!(
        &recovery,
        ManagerOwnerRecovery::Responsive { owner, .. }
            if owner.schema != MANAGER_OWNER_RECORD_SCHEMA
    ) {
        bail!("merge-manager recovery returned an unsupported owner schema");
    }
    Ok(recovery)
}

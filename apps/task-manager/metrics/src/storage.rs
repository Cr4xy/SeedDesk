//! Lifetime information reported by the machine's built-in solid-state drives.
//!
//! Linux' ordinary block counters start again at boot, so they cannot answer
//! how much an SSD has written in its life.  UDisks keeps the drive's own
//! SMART data on the system bus: NVMe defines lifetime bytes, percentage used,
//! powered-on time, and critical warnings; ATA exposes a less uniform table of
//! manufacturer attributes.  This module reads that unprivileged interface
//! without invoking a SMART update; ATA attribute reads explicitly request
//! that a sleeping drive not be woken.
//!
//! The read runs on its own slow worker.  A disk service that has stopped
//! answering must not hold up the one-second processor and memory measurement.

use std::sync::mpsc::{self, Receiver, TryRecvError, TrySendError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// A desktop machine cannot usefully present an unbounded firmware inventory.
pub const MAX_DRIVES: usize = 16;
pub const MAX_MODEL_BYTES: usize = 80;

/// Which command set supplied the lifetime figures.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Nvme,
    Ata,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nvme => "NVMe",
            Self::Ata => "ATA",
        }
    }
}

/// The drive's own present health assessment, not a prediction.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    #[default]
    Unknown,
    NoWarning,
    Warning,
}

/// One physical, non-removable SSD.  No serial, WWN, object path, device path,
/// or other persistent identity is retained in the measurement document.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SolidStateDrive {
    /// The kernel's name for the drive's whole disk, such as `nvme0n1`, which
    /// is what gives it the same "Disk N" as the disk activity graph. A name,
    /// never a path; nothing when the disk service did not say.
    pub device: Option<String>,
    pub model: String,
    pub size: u64,
    pub kind: Kind,
    /// Host data written over the drive's life, in bytes.
    pub lifetime_writes: Option<u64>,
    /// NVMe permits values above 100.
    pub endurance_used_percent: Option<u16>,
    /// Time the drive itself reports having been powered, in seconds.
    pub power_on_seconds: Option<u64>,
    pub available_spare_percent: Option<u8>,
    /// NVMe media/data-integrity errors, or ATA bad sectors when reported.
    pub media_errors: Option<u64>,
    pub health: Health,
}

impl SolidStateDrive {
    #[must_use]
    pub fn plausible(&self) -> bool {
        self.device.as_deref().is_none_or(crate::disks::valid_name)
            && !self.model.trim().is_empty()
            && self.model.trim() == self.model
            && self.model.len() <= MAX_MODEL_BYTES
            && !self.model.chars().any(char::is_control)
            && self
                .endurance_used_percent
                .is_none_or(|percent| percent <= u16::from(u8::MAX))
            && self
                .available_spare_percent
                .is_none_or(|percent| percent <= 100)
            && self.power_on_seconds.is_none_or(|seconds| seconds > 0)
            && !(self.health == Health::NoWarning
                && self.media_errors.is_some_and(|errors| errors > 0))
    }

    /// Average host writes for each full day the drive has actually been
    /// powered.  This is deliberately not per calendar day.
    #[must_use]
    pub fn writes_per_powered_day(&self) -> Option<u64> {
        let writes = u128::from(self.lifetime_writes?);
        let seconds = u128::from(self.power_on_seconds?);
        if seconds == 0 {
            return None;
        }
        Some(u64::try_from(writes.saturating_mul(86_400) / seconds).unwrap_or(u64::MAX))
    }

    /// Extrapolate the manufacturer's used percentage at its lifetime average
    /// rate.  It is powered-on time to rated endurance, never a failure date.
    #[must_use]
    pub fn endurance_estimate(&self) -> EnduranceEstimate {
        let Some(used) = self.endurance_used_percent else {
            return EnduranceEstimate::NotReported;
        };
        if used == 0 {
            return EnduranceEstimate::NotEnoughWear;
        }
        if used >= 100 {
            return EnduranceEstimate::RatedEnduranceReached;
        }
        let Some(powered) = self.power_on_seconds.filter(|seconds| *seconds > 0) else {
            return EnduranceEstimate::NotReported;
        };
        let remaining =
            u128::from(powered).saturating_mul(u128::from(100 - used)) / u128::from(used);
        EnduranceEstimate::Remaining(u64::try_from(remaining).unwrap_or(u64::MAX))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnduranceEstimate {
    NotReported,
    NotEnoughWear,
    RatedEnduranceReached,
    Remaining(u64),
}

/// The age of the values, independently of the recorder's fresh outer time.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessState {
    #[default]
    NotYetRead,
    Available,
    CollectionFailed,
    WorkerStopped,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StorageFreshness {
    pub stopped_at: Option<u64>,
    pub last_success: Option<u64>,
    pub failed_since: Option<u64>,
    pub state: FreshnessState,
}
impl StorageFreshness {
    pub fn plausible(self, has_values: bool) -> bool {
        use FreshnessState::*;
        match self.state {
            NotYetRead => self.last_success.is_none() && !has_values && self.stopped_at.is_none(),
            Available => {
                self.last_success.is_some()
                    && self.failed_since.is_none()
                    && has_values
                    && self.stopped_at.is_none()
            }
            CollectionFailed => {
                self.last_success.is_some()
                    && self.failed_since.is_some()
                    && has_values
                    && self.stopped_at.is_none()
            }
            WorkerStopped => {
                self.failed_since.is_some()
                    && self.stopped_at.is_some()
                    && self.last_success.is_some() == has_values
            }
        }
    }
    pub fn retained(self) -> bool {
        matches!(
            self.state,
            FreshnessState::CollectionFailed | FreshnessState::WorkerStopped
        )
    }
}

pub struct Collection {
    taken: u64,
    outcome: Result<Vec<SolidStateDrive>, ()>,
}

/// A nonblocking view of the slow UDisks worker.
pub struct Monitor {
    receiver: Receiver<Collection>,
    freshness: StorageFreshness,
    current: Option<Vec<SolidStateDrive>>,
}

impl Monitor {
    /// A monitor whose own worker asks `collect` for the drives every few
    /// minutes. This machine's is Task Manager's `udisks::collect`.
    #[must_use]
    pub fn new(collect: fn() -> Result<Vec<SolidStateDrive>, String>) -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        let _ = thread::Builder::new()
            .name("task-manager-storage".to_owned())
            .spawn(move || loop {
                let outcome = collect().map_err(|_| ());
                let reading = Collection {
                    taken: crate::history::now_seconds(),
                    outcome,
                };
                match sender.try_send(reading) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => return,
                }
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt this reader subscribes to nothing, so a
                // drive's health changes without a word to it, and only
                // asking UDisks again shows the change
                thread::sleep(REFRESH_INTERVAL);
            });
        Self {
            receiver,
            current: None,
            freshness: StorageFreshness::default(),
        }
    }

    /// A monitor that never asks the disk service, for a machine whose disk
    /// service is not this one's to ask.
    #[must_use]
    pub fn without_provider() -> Self {
        let (_sender, receiver) = mpsc::sync_channel(1);
        Self {
            receiver,
            current: None,
            freshness: StorageFreshness::default(),
        }
    }

    /// Take every completed worker answer without ever waiting for one.  A
    /// transient failure leaves the last truthful drive reading in place.
    pub fn refresh(&mut self) -> Option<Vec<SolidStateDrive>> {
        self.refresh_at(crate::history::now_seconds())
    }

    pub fn freshness(&self) -> StorageFreshness {
        self.freshness
    }

    fn refresh_at(&mut self, now: u64) -> Option<Vec<SolidStateDrive>> {
        loop {
            match self.receiver.try_recv() {
                Ok(Collection {
                    taken,
                    outcome: Ok(drives),
                }) => {
                    self.current = Some(drives);
                    self.freshness = StorageFreshness {
                        stopped_at: None,
                        last_success: Some(taken),
                        failed_since: None,
                        state: FreshnessState::Available,
                    };
                }
                Ok(Collection {
                    taken,
                    outcome: Err(()),
                }) => {
                    self.freshness.failed_since.get_or_insert(taken);
                    self.freshness.state = if self.current.is_some() {
                        FreshnessState::CollectionFailed
                    } else {
                        FreshnessState::NotYetRead
                    };
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.freshness.failed_since.get_or_insert(now);
                    self.freshness.stopped_at.get_or_insert(now);
                    self.freshness.state = FreshnessState::WorkerStopped;
                    break;
                }
            }
        }
        self.current.clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn worker_outcomes_keep_the_values_and_first_failure_time_and_distinguish_empty_success() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let mut monitor = super::Monitor {
            receiver,
            current: None,
            freshness: Default::default(),
        };
        assert_eq!(monitor.refresh_at(10), None);
        assert_eq!(monitor.freshness().state, super::FreshnessState::NotYetRead);
        sender
            .send(super::Collection {
                taken: 20,
                outcome: Ok(Vec::new()),
            })
            .unwrap();
        assert_eq!(monitor.refresh_at(21), Some(Vec::new()));
        assert_eq!(monitor.freshness().last_success, Some(20));
        assert_eq!(monitor.freshness().state, super::FreshnessState::Available);
        for taken in [30, 40, 5] {
            sender
                .send(super::Collection {
                    taken,
                    outcome: Err(()),
                })
                .unwrap();
            assert_eq!(monitor.refresh_at(taken), Some(Vec::new()));
            assert_eq!(monitor.freshness().failed_since, Some(30));
            assert_eq!(monitor.freshness().last_success, Some(20));
            assert_eq!(
                monitor.freshness().state,
                super::FreshnessState::CollectionFailed
            );
        }
        sender
            .send(super::Collection {
                taken: 15,
                outcome: Ok(Vec::new()),
            })
            .unwrap();
        monitor.refresh_at(15);
        assert_eq!(
            monitor.freshness().last_success,
            Some(15),
            "a clock step preserves the reading"
        );
        assert_eq!(monitor.freshness().failed_since, None);
        drop(sender);
        assert_eq!(monitor.refresh_at(50), Some(Vec::new()));
        assert_eq!(
            monitor.freshness().state,
            super::FreshnessState::WorkerStopped
        );
        assert_eq!(monitor.freshness().failed_since, Some(50));
        assert_eq!(monitor.freshness().stopped_at, Some(50));
        monitor.refresh_at(60);
        assert_eq!(monitor.freshness().failed_since, Some(50));
        assert!(monitor.freshness().plausible(true));
    }

    #[test]
    fn a_failure_before_disconnection_keeps_both_distinct_times() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let mut monitor = super::Monitor {
            receiver,
            current: None,
            freshness: Default::default(),
        };
        sender
            .send(super::Collection {
                taken: 20,
                outcome: Ok(Vec::new()),
            })
            .unwrap();
        monitor.refresh_at(20);
        sender
            .send(super::Collection {
                taken: 30,
                outcome: Err(()),
            })
            .unwrap();
        monitor.refresh_at(30);
        drop(sender);
        monitor.refresh_at(40);
        assert_eq!(monitor.freshness().last_success, Some(20));
        assert_eq!(monitor.freshness().failed_since, Some(30));
        assert_eq!(monitor.freshness().stopped_at, Some(40));
        assert!(monitor.freshness().plausible(true));
    }

    #[test]
    fn disconnection_before_any_collection_has_one_fixed_failure_and_stop_time() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let mut monitor = super::Monitor {
            receiver,
            current: None,
            freshness: Default::default(),
        };
        drop(sender);
        assert_eq!(monitor.refresh_at(40), None);
        monitor.refresh_at(30);
        assert_eq!(monitor.freshness().last_success, None);
        assert_eq!(monitor.freshness().failed_since, Some(40));
        assert_eq!(monitor.freshness().stopped_at, Some(40));
        assert_eq!(
            monitor.freshness().state,
            super::FreshnessState::WorkerStopped
        );
        assert!(monitor.freshness().plausible(false));
    }

    #[test]
    fn freshness_refuses_impossible_value_state_combinations() {
        use super::{FreshnessState as State, StorageFreshness};
        for (freshness, values, expected) in [
            (StorageFreshness::default(), false, true),
            (StorageFreshness::default(), true, false),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: None,
                    failed_since: Some(9),
                    state: State::NotYetRead,
                },
                false,
                true,
            ),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: Some(8),
                    failed_since: None,
                    state: State::Available,
                },
                true,
                true,
            ),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: Some(8),
                    failed_since: Some(9),
                    state: State::Available,
                },
                true,
                false,
            ),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: None,
                    failed_since: Some(9),
                    state: State::CollectionFailed,
                },
                false,
                false,
            ),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: Some(8),
                    failed_since: Some(9),
                    state: State::CollectionFailed,
                },
                false,
                false,
            ),
            (
                StorageFreshness {
                    stopped_at: Some(12),
                    last_success: None,
                    failed_since: Some(9),
                    state: State::WorkerStopped,
                },
                false,
                true,
            ),
            (
                StorageFreshness {
                    stopped_at: None,
                    last_success: Some(8),
                    failed_since: None,
                    state: State::WorkerStopped,
                },
                true,
                false,
            ),
        ] {
            assert_eq!(freshness.plausible(values), expected, "{freshness:?}");
        }
    }
}

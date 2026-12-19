//! Giving one of the desktop user's programs whole processor cores of its own.
//!
//! **High priority** decides how a program shares the cores every other
//! program uses too. Dedicating cores takes some of them away from everything
//! else: the fixed root service makes a control group for the program, makes
//! that group a cpuset partition of whole cores, and moves the program and
//! every process it has already started into it. The kernel then keeps every
//! other process off those cores — the desktop's, the system's and background
//! work's alike — and whatever the program starts afterwards is born inside.
//!
//! The installed fixed root service keeps protected origin records while the
//! kernel holds the partitions. The broker selects the CPU division and sends
//! bounded transactions; it never mutates the hierarchy itself. The cores come
//! back when the program they were given to ends, or its person gives them back, and whatever the program left running goes back to the control group
//! the program came from. The next start of the same program is an ordinary
//! one. A broker that ends takes its dedications with it: the service's exit
//! hook returns the programs they held to the login before it ends the login's
//! programs, and a broker that starts ends whatever an earlier one left.
//!
//! Which cores is the broker's choice, because it owns the division of the
//! machine they are taken from ([`CoreMap`]); how many, and for which program,
//! is the asking application's.
//!
//! A request names its process by PID and start time, as a priority request
//! does, and travels over the same endpoint (`crate::process_priority`): the
//! two are one authority over the desktop user's own processes. It has a
//! priority request's length, so the broker reads both the same way and tells
//! them apart by their magic.

mod hierarchy;
mod manager;
mod plan;
mod privileged;
#[cfg(test)]
mod tests;

pub use hierarchy::{Hierarchy, SystemHierarchy};
pub use manager::{end_every_group, is_dedication_group, DedicatedCores, Dedication, Refused};
pub use plan::{Allocation, CoreMap};

use crate::process_priority::REQUEST_BYTES;

pub const DEDICATED_CORES_REQUEST_MAGIC: [u8; 4] = *b"SDC1";

/// The number of cores a request names to be told how many it holds and how
/// many it could have, and to change nothing.
pub const ASK_ONLY: u32 = u32::MAX;
pub const GIVE_BACK: u32 = 0;
/// The most cores one request may name: the answer carries counts in single
/// bytes.
pub const MOST_CORES_A_REQUEST_NAMES: u32 = 255;

/// The answer's fixed length: the outcome, the cores held and the most there
/// could be.
pub const ANSWER_BYTES: usize = 3;

/// Prefix for dedication cgroups; must sit directly under the cgroup root because cgroup v2
/// partitions require partition ancestors.
pub const DEDICATED_CORES_GROUP_PREFIX: &str = "seeddesk-dedicated-cores-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Ask,
    GiveBack,
    /// That many whole cores, for the process and everything it started.
    Cores(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoresRequest {
    pub pid: u32,
    /// The process's start time in clock ticks since boot, field 22 of
    /// `/proc/<pid>/stat`.
    pub start_ticks: u64,
    pub wanted: Wanted,
}

impl CoresRequest {
    /// The request as it is written to the endpoint: the magic, then the PID,
    /// the start ticks and the number of cores, each little-endian.
    #[must_use]
    pub fn encode(self) -> [u8; REQUEST_BYTES] {
        let cores = match self.wanted {
            Wanted::Ask => ASK_ONLY,
            Wanted::GiveBack => GIVE_BACK,
            Wanted::Cores(cores) => u32::from(cores),
        };
        let mut bytes = [0; REQUEST_BYTES];
        bytes[..4].copy_from_slice(&DEDICATED_CORES_REQUEST_MAGIC);
        bytes[4..8].copy_from_slice(&self.pid.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.start_ticks.to_le_bytes());
        bytes[16..].copy_from_slice(&cores.to_le_bytes());
        bytes
    }

    /// A request the broker may act on, or nothing.
    ///
    /// Process numbers zero and one are refused, as a priority request's are.
    #[must_use]
    pub fn decode(bytes: &[u8; REQUEST_BYTES]) -> Option<Self> {
        if bytes[..4] != DEDICATED_CORES_REQUEST_MAGIC {
            return None;
        }
        let pid = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        let start_ticks = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let cores = u32::from_le_bytes(bytes[16..].try_into().ok()?);
        let wanted = match cores {
            ASK_ONLY => Wanted::Ask,
            GIVE_BACK => Wanted::GiveBack,
            cores if cores <= MOST_CORES_A_REQUEST_NAMES => {
                Wanted::Cores(u8::try_from(cores).ok()?)
            }
            _ => return None,
        };
        (pid > 1 && i32::try_from(pid).is_ok()).then_some(Self {
            pid,
            start_ticks,
            wanted,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CoresOutcome {
    Applied = 1,
    /// No process with that PID and start time is running.
    Gone = 2,
    /// The process runs as another user, the machine's own services included.
    NotYours = 3,
    /// The process is SeedDesk's background work, whose cores are the
    /// group's.
    BackgroundWork = 4,
    Malformed = 5,
    Failed = 6,
    NotThatMany = 7,
    Unavailable = 8,
}

impl CoresOutcome {
    #[must_use]
    pub const fn byte(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Applied),
            2 => Some(Self::Gone),
            3 => Some(Self::NotYours),
            4 => Some(Self::BackgroundWork),
            5 => Some(Self::Malformed),
            6 => Some(Self::Failed),
            7 => Some(Self::NotThatMany),
            8 => Some(Self::Unavailable),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoresAnswer {
    pub outcome: CoresOutcome,
    pub held: u8,
    /// The most whole cores the process could hold now, counting those it
    /// holds: what every other dedication leaves.
    pub most: u8,
}

impl CoresAnswer {
    #[must_use]
    pub const fn refused(outcome: CoresOutcome) -> Self {
        Self {
            outcome,
            held: 0,
            most: 0,
        }
    }

    #[must_use]
    pub const fn encode(self) -> [u8; ANSWER_BYTES] {
        [self.outcome.byte(), self.held, self.most]
    }

    #[must_use]
    pub const fn decode(bytes: [u8; ANSWER_BYTES]) -> Option<Self> {
        match CoresOutcome::from_byte(bytes[0]) {
            Some(outcome) => Some(Self {
                outcome,
                held: bytes[1],
                most: bytes[2],
            }),
            None => None,
        }
    }
}

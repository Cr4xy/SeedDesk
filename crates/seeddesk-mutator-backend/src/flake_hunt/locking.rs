//! Claims lock and coordinator lease, held via HeldFlock whose drop releases the
//! open-file-description lock across copies. Each acquisition publishes a bounded, content-free
//! purpose record.

use crate::store::{
    acquire_private_flock, try_acquire_private_flock, PrivateFlockGuard, PrivateFlockSpec,
    PrivateLockPurpose,
};
use anyhow::Result;
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    /// Start a repair chat for a report, or finish starting one.
    PrepareChat,
    /// Record what became of a repair: forwarded, joined by another job of
    /// its report's group, landed, released, or left for the person.
    Settle,
    /// Act on the hunt for every window: the coordinator lease.
    Coordinate,
}

impl PrivateLockPurpose for Purpose {
    fn label(self) -> &'static str {
        match self {
            Self::PrepareChat => "start a repair chat",
            Self::Settle => "record what became of a repair",
            Self::Coordinate => "act on the flake hunt for every window",
        }
    }
}

pub(super) type Guard = PrivateFlockGuard;

pub(super) const COORDINATOR_LOCK: &str = "coordinator.lock";

const NOT_PRIVATE_FILE: &str = "A flake hunt lock is not a private regular file.";

const CLAIMS_SPEC: PrivateFlockSpec = PrivateFlockSpec {
    file_name: "claims.lock",
    not_private_file: NOT_PRIVATE_FILE,
    lock_error: "Could not lock the flake hunt claims",
    contended_event: "mutator_flake_hunt_lock_contended",
    busy_subject: "The flake hunt claims are busy",
    core_purpose: Some(CrossProcessLockPurpose::FlakeHuntClaims),
};

/// Hold `name` for as long as the guard stands, or answer `None` at once while
/// another process holds it. The lease is long-lived and asked for on every
/// pass, so contention is the ordinary answer and is not reported.
pub(super) fn try_hold(directory: &Path, name: &str) -> Result<Option<Guard>> {
    Ok(try_acquire_private_flock(
        directory,
        name,
        Purpose::Coordinate,
        NOT_PRIVATE_FILE,
        "Could not take the flake hunt coordinator lease",
        Some(CrossProcessLockPurpose::FlakeHuntCoordinator),
    )?
    .ok())
}

/// Hold the claims lock for one change. Contention is answered at once; the
/// automation asks again on its next pass.
pub(super) fn acquire(directory: &Path, purpose: Purpose) -> Result<Guard> {
    acquire_private_flock(directory, purpose, &CLAIMS_SPEC)
}

//! Stop and cleanup hold the same kernel lock as setup and uninstall.
use crate::lock_diagnostics::{self, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance};
use anyhow::Result;
use std::{fs::File, path::Path};

fn acquire(file: File, purpose: CrossProcessLockPurpose, nonblocking: bool) -> Result<HeldFlock> {
    let held = match HeldFlock::acquire(file, LockMode::Exclusive, nonblocking, purpose)? {
        Ok(held) => held,
        Err((file, _)) => {
            let detail = lock_diagnostics::read_lock_context(&file)
                .ok()
                .flatten()
                .map(|context| context.describe())
                .unwrap_or_else(|| "unavailable".to_owned());
            anyhow::bail!("SeedDesk is being installed, started or stopped; wait and retry. Published acquisition: {detail}");
        }
    };
    lock_diagnostics::publish_lock_context(
        held.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
        crate::clock::wall(),
    )?;
    Ok(held)
}

fn run(
    file: File,
    cleanup: bool,
    stop: impl FnOnce() -> Result<()>,
    recover: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let purpose = if cleanup {
        CrossProcessLockPurpose::LauncherCleanup
    } else {
        CrossProcessLockPurpose::LauncherStop
    };
    let _held = acquire(file, purpose, true)?;
    stop()?;
    if cleanup {
        recover()?;
    }
    Ok(())
}

pub fn stop_or_cleanup(
    owners: crate::operation_lock::LockOwners,
    cleanup: bool,
    stop: impl FnOnce() -> Result<()>,
    recover: impl FnOnce() -> Result<()>,
) -> Result<()> {
    run(
        crate::operation_lock::open(
            Path::new(crate::locations::LAUNCH_OPERATION_LOCK_PATH),
            owners,
        )?,
        cleanup,
        stop,
        recover,
    )
}

#[cfg(test)]
#[path = "operations_tests.rs"]
mod tests;

use anyhow::{bail, Context, Result};
use seeddesk::lock_diagnostics::{
    publish_lock_context, read_lock_context, CrossProcessLockPurpose, HeldFlock,
    LockAcquisitionContext, LockAttempt, LockMode, LockProvenance,
};
use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
const LOCK_PATH: &str = seeddesk::locations::LAUNCH_OPERATION_LOCK_PATH;

/// Notified whenever an acquisition begins waiting for a short holder of the
/// launch-operation lock to let it go, so a test can let go at exactly that
/// moment.
#[cfg(test)]
pub(crate) static LAUNCH_LOCK_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

pub(crate) fn lock_launcher(purpose: CrossProcessLockPurpose) -> Result<HeldFlock> {
    try_lock_file(Path::new(LOCK_PATH), purpose)
}

/// Staging and root launch share this lock; a root-owned lock file may be read-only to the desktop
/// user, so acquisition context goes into the file if writable or retained output otherwise
/// (diagnostic only; `flock` decides).
pub(crate) fn try_lock_file(path: &Path, purpose: CrossProcessLockPurpose) -> Result<HeldFlock> {
    try_lock_file_as(path, purpose, unsafe { libc::geteuid() })
}

/// Root creates the lock and hands it to the desktop account; only those two
/// may own it. Another account's file would be one root does not lock, and
/// its owner could hold it for ever or forge the acquisition record.
pub(crate) fn try_lock_file_as(
    path: &Path,
    purpose: CrossProcessLockPurpose,
    account: u32,
) -> Result<HeldFlock> {
    let (file, writable) = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => (file, true),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => (
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(path)?,
            false,
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(path)?,
            true,
        ),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("lock path {} is not a regular file", path.display());
    }
    if metadata.uid() != 0 && metadata.uid() != account {
        bail!(
            "the SeedDesk launch-operation lock {} belongs to another account (UID {}), so SeedDesk \
             cannot use it. Restart the computer, or remove the file as root, then try again.",
            path.display(),
            metadata.uid()
        );
    }
    let lock = match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
        .with_context(|| format!("lock SeedDesk launch operation {}", path.display()))?
    {
        Ok(lock) => {
            publish_acquisition(&lock, purpose, writable, path)?;
            lock
        }
        Err((file, LockAttempt::Contended)) => {
            let published = read_lock_context(&file).ok().flatten();
            let Some(holder) = published
                .as_ref()
                .filter(|context| waits_out(purpose, context.purpose))
            else {
                let detail = published.map_or_else(
                    || "published acquisition context is unavailable".to_owned(),
                    |context| format!("published acquisition: {}", context.describe()),
                );
                bail!(
                    "the SeedDesk launch-operation lock {} is held; {detail}",
                    path.display()
                );
            };
            eprintln!(
                "Waiting for the launch-operation lock {} (requested purpose={}); its published \
                 acquisition names a short canonical-bundle inspection, and this continues \
                 automatically once the lock is released. Published acquisition: {}.",
                path.display(),
                purpose.as_str(),
                holder.describe()
            );
            #[cfg(test)]
            LAUNCH_LOCK_AWAITED.notify();
            // Kernel `flock` wait returning as soon as the holder exits; Mutator and merge manager
            // cap inspections at their deadlines, whereas manual runs hold it until exit.
            match HeldFlock::acquire(file, LockMode::Exclusive, false, purpose)
                .with_context(|| format!("lock SeedDesk launch operation {}", path.display()))?
            {
                Ok(lock) => {
                    publish_acquisition(&lock, purpose, writable, path)?;
                    lock
                }
                Err(_interrupted) => {
                    return Err(io::Error::from(io::ErrorKind::Interrupted)).with_context(|| {
                        format!("lock SeedDesk launch operation {}", path.display())
                    })
                }
            }
        }
        Err(_interrupted) => {
            return Err(io::Error::from(io::ErrorKind::Interrupted))
                .with_context(|| format!("lock SeedDesk launch operation {}", path.display()))
        }
    };
    Ok(lock)
}

fn publish_acquisition(
    lock: &HeldFlock,
    purpose: CrossProcessLockPurpose,
    writable: bool,
    path: &Path,
) -> Result<()> {
    if writable {
        publish_lock_context(
            lock.file(),
            purpose,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )
        .with_context(|| format!("publish SeedDesk launch acquisition {}", path.display()))?;
    } else {
        let context = LockAcquisitionContext::capture(
            purpose,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )
        .context("capture SeedDesk launch acquisition")?;
        eprintln!(
            "seeddesk_lock_acquired context={}",
            serde_json::to_string(&context)?
        );
    }
    Ok(())
}

/// Only staging and Try publication wait, and only on short bounded-read holders
/// (`CanonicalBundleInspect`); others or unreadable records fail fast. Because the record is
/// advisory, a holder before publishing inherits its predecessor's record and concurrent waiters
/// serialize on `flock` without breaking exclusion.
const fn waits_out(requester: CrossProcessLockPurpose, holder: CrossProcessLockPurpose) -> bool {
    use CrossProcessLockPurpose as Purpose;
    if !matches!(
        requester,
        Purpose::CanonicalBuild | Purpose::PreviewGenerationPublish
    ) {
        return false;
    }
    match holder {
        // Checks the canonical ref and bundle in <1s for Mutator's 5s reload probe and the merge
        // manager; callers kill it at 120s and 30s deadlines, releasing the lock.
        Purpose::CanonicalBundleInspect => true,
        // Rewrites the canonical reference that a staging is about.
        Purpose::CanonicalBundlePromote => false,
        // Another staging, or a Try publication: copies, probes and hashes a
        // whole generation.
        Purpose::CanonicalBuild | Purpose::PreviewGenerationPublish => false,
        Purpose::LauncherLaunch
        | Purpose::LauncherSessionStart
        | Purpose::LauncherStop
        | Purpose::LauncherCleanup
        | Purpose::LauncherUninstall => false,
        _ => false,
    }
}

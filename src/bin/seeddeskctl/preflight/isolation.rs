use anyhow::{bail, Context, Result};
use seeddesk::lock_diagnostics::{
    probe_ofd_write_lock_byte, read_slot_context, CrossProcessLockPurpose,
};
use seeddesk::vm_slots::MAX_VM_SLOT_COUNT;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::{env, fs};
use uuid::Uuid;
pub(crate) const ISOLATED_VALIDATION_ENV: &str = "SEEDDESK_ISOLATED_VALIDATION";
const VALIDATION_VM_CACHE_ENV: &str = "SEEDDESK_VALIDATION_VM_CACHE";
const VALIDATION_VM_LOCK_ENV: &str = "SEEDDESK_VALIDATION_VM_LOCK";
const VALIDATION_REQUIRE_FREE_VM_SLOT_ENV: &str = "SEEDDESK_VALIDATION_REQUIRE_FREE_VM_SLOT";
pub(crate) fn verify_isolated_validation_mounts() -> Result<()> {
    let cache = PathBuf::from(
        env::var_os(VALIDATION_VM_CACHE_ENV)
            .with_context(|| format!("{VALIDATION_VM_CACHE_ENV} is required"))?,
    );
    let lock_path = PathBuf::from(
        env::var_os(VALIDATION_VM_LOCK_ENV)
            .with_context(|| format!("{VALIDATION_VM_LOCK_ENV} is required"))?,
    );
    if !lock_path.is_absolute() {
        bail!("isolated VM acceptance lock must be absolute");
    }
    let require_free_vm_slot =
        env::var_os(VALIDATION_REQUIRE_FREE_VM_SLOT_ENV).is_some_and(|value| value == "1");
    // Every guest on this host holds one byte of the lock for its forwarding
    // ports, whatever started it, so the ranges there are fixed rather than a
    // capacity anybody configures.
    verify_isolated_validation_mounts_at(
        Path::new("/etc/resolv.conf"),
        &cache,
        &lock_path,
        MAX_VM_SLOT_COUNT,
        require_free_vm_slot,
    )
}

pub(crate) fn verify_isolated_validation_mounts_at(
    resolver_path: &Path,
    cache: &Path,
    lock_path: &Path,
    slots: usize,
    require_free_vm_slot: bool,
) -> Result<()> {
    let resolver = fs::read(resolver_path).with_context(|| {
        format!(
            "isolated validation cannot read resolver configuration {}",
            resolver_path.display()
        )
    })?;
    if resolver.is_empty() {
        bail!("isolated validation resolver configuration is empty");
    }

    let cache_metadata = fs::symlink_metadata(cache)
        .with_context(|| format!("inspect isolated VM cache {}", cache.display()))?;
    if !cache.is_absolute() || cache_metadata.file_type().is_symlink() || !cache_metadata.is_dir() {
        bail!(
            "isolated VM cache {} must be an absolute real directory",
            cache.display()
        );
    }
    let mut probe = tempfile::Builder::new()
        .prefix(".seeddesk-prerequisite-")
        .tempfile_in(cache)
        .with_context(|| format!("create a probe in isolated VM cache {}", cache.display()))?;
    probe.write_all(b"seeddesk validation cache probe\n")?;
    probe.as_file().sync_all()?;
    let renamed = cache.join(format!(".seeddesk-prerequisite-{}.ready", Uuid::new_v4()));
    fs::rename(probe.path(), &renamed)
        .with_context(|| format!("rename a probe in isolated VM cache {}", cache.display()))?;
    let renamed_result = (|| -> Result<()> {
        let contents = fs::read(&renamed)?;
        if contents != b"seeddesk validation cache probe\n" {
            bail!("isolated VM cache probe changed during its atomic rename");
        }
        fs::remove_file(&renamed)?;
        Ok(())
    })();
    if renamed_result.is_err() {
        let _ = fs::remove_file(&renamed);
    }
    renamed_result.context("verify isolated VM cache write and rename")?;

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(lock_path)
        .with_context(|| {
            format!(
                "open isolated VM acceptance lock {} for reading and writing",
                lock_path.display()
            )
        })?;
    if !lock.metadata()?.is_file() {
        bail!(
            "isolated VM acceptance lock {} is not a regular file",
            lock_path.display()
        );
    }
    let mut free = false;
    for slot in 0..slots {
        if vm_acceptance_slot_is_free(&lock, slot)? {
            free = true;
            break;
        }
    }
    if require_free_vm_slot && !free {
        // Reports what holds each booked VM slot so operators can distinguish actionable holds
        // (such as a human-granted interactive VM) from transient runs they must wait out.
        let mut published = Vec::new();
        for slot in 0..slots {
            if let Ok(Some(context)) = read_slot_context(&lock, slot as u64) {
                published.push(format!("slot {}: {}", slot + 1, context.describe()));
            }
        }
        bail!(
            "every one of the {slots} isolated VM acceptance slots in {} is currently busy. \
             Published acquisitions: {}",
            lock_path.display(),
            if published.is_empty() {
                "unavailable".to_owned()
            } else {
                published.join("; ")
            }
        );
    }
    Ok(())
}

/// Probes one byte of the shared acceptance lock via OFD lock: the harness reserves slots per-byte,
/// so a whole-file `flock` would miss reservations and falsely report a booked host free.
fn vm_acceptance_slot_is_free(lock: &File, slot: usize) -> Result<bool> {
    probe_ofd_write_lock_byte(
        lock,
        u64::try_from(slot).context("VM acceptance slot index exceeds u64")?,
        CrossProcessLockPurpose::VmAcceptanceAvailabilityProbe,
    )
    .context("probe isolated VM acceptance slot")
}

//! Short source-catalog leases, independent of the copies consumers keep.
//!
//! Readers hold this from before resolving canonical through their last source
//! read. A preview or promotion holds it across publication and consumption.
//! Collection takes it exclusively only while retiring a directory, never while
//! deleting payloads. Account installation has its own transaction lock.
use crate::lock_diagnostics::{
    publish_lock_holder_at, CrossProcessLockPurpose, HeldFlock, LockHolderSetEntry, LockMode,
};
use crate::runtime_installation::{descriptor_path, open_directory};
use anyhow::{ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

#[cfg(test)]
mod tests;

pub const LOCK_NAME: &str = ".bundle-lifetime.lock";
pub const VERSION: u32 = 1;

pub struct CatalogLease {
    // Remove the advisory member while its descriptor-relative path still works.
    _context: LockHolderSetEntry,
    _lock: HeldFlock,
    _catalog: File,
}

impl CatalogLease {
    pub fn current() -> Result<Self> {
        let layout = crate::locations::RuntimeLocations::from_session_or_host()?;
        let catalog =
            open_directory(&layout.resolve(crate::locations::GENERATION_CATALOG_DIRECTORY))?;
        Self::acquire(&catalog)
    }

    pub fn acquire(catalog: &File) -> Result<Self> {
        // Own the anchor used by the holder-set entry until that entry drops.
        let catalog = catalog.try_clone()?;
        let metadata = catalog.metadata()?;
        let uid = unsafe { libc::geteuid() };
        ensure!(
            metadata.is_dir() && metadata.uid() == uid,
            "bundle catalog must be account owned"
        );
        let path = descriptor_path(&catalog).join(LOCK_NAME);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == uid
                && metadata.nlink() == 1
                && metadata.mode() & 0o7777 == 0o600,
            "unsafe bundle lifetime lock"
        );
        let purpose = CrossProcessLockPurpose::GenerationBundleRead;
        let lock = HeldFlock::acquire(file, LockMode::Shared, false, purpose)?
            .map_err(|(_, why)| anyhow::anyhow!("bundle lifetime lease: {why:?}"))?;
        let named = std::fs::symlink_metadata(&path)?;
        ensure!(
            (named.dev(), named.ino()) == (metadata.dev(), metadata.ino()),
            "bundle lifetime lock changed"
        );
        let context = publish_lock_holder_at(&path, purpose, LockMode::Shared)
            .context("publish bundle source reader provenance")?;
        Ok(Self {
            _context: context,
            _lock: lock,
            _catalog: catalog,
        })
    }
}

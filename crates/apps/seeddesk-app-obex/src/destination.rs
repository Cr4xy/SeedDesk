//! Held chosen-directory authority and publication of closed received data.
//! All filesystem work in this module belongs on the retained native worker.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use seeddesk_app_services::obex_protocol::{
    domain::PublicationResult, valid_received_name, Destination, DirectoryId, StageId, TransferId,
};
use seeddesk_atomic_file::{FileIdentity, NewFile, PublishDirectory, Published};

use super::owned_provider::ClosedStage;

/// A receipt of the earlier file-chooser selection is required. A remembered
/// path alone cannot establish that an earlier selected object is still there.
pub(super) struct DirectoryLease {
    identity: DirectoryId,
    directory: Arc<PublishDirectory>,
}

impl DirectoryLease {
    /// Adopt the actual selected file authority through the reviewed handoff.
    /// A pathname reopen is never a replacement for that owned file.
    pub(super) fn from_held(file: File, expected: FileIdentity, lease: u64) -> io::Result<Self> {
        if lease == 0 {
            return Err(invalid("The selected folder has no valid identity."));
        }
        let directory = PublishDirectory::from_file(file)?;
        if directory.identity() != expected {
            return Err(invalid(
                "The selected folder changed before it could be held.",
            ));
        }
        Ok(Self {
            identity: DirectoryId {
                lease,
                device: expected.device,
                inode: expected.inode,
            },
            directory: Arc::new(directory),
        })
    }

    pub(super) fn identity(&self) -> &DirectoryId {
        &self.identity
    }
}

/// A publication attempt retains every partial destination stage for retry or
/// explicit cleanup. Dropping it never deletes data. The provider's original
/// closed stage remains owned separately until final accounting accepts cleanup.
pub(super) struct Publication {
    transfer: TransferId,
    stage: StageId,
    destination: Destination,
    copy: Option<NewFile>,
    copied: u64,
    receipt: Option<Published>,
    reservation_error: Option<io::Error>,
    committed_directory: Option<Arc<PublishDirectory>>,
    namespace_synced: bool,
}

impl Publication {
    /// Cached irreversible commit observation, including when later ledger
    /// acceptance or cleanup unwinds. Reading it performs no filesystem work.
    pub(super) fn committed_bytes(&self) -> Option<u64> {
        self.receipt.as_ref().map(|receipt| receipt.bytes)
    }

    pub(super) fn new(
        transfer: TransferId,
        stage: StageId,
        destination: Destination,
    ) -> io::Result<Self> {
        if !transfer.valid() || stage.lease == 0 || !valid_received_name(&destination.name) {
            return Err(invalid("The received-data publication is no longer valid."));
        }
        Ok(Self {
            transfer,
            stage,
            destination,
            copy: None,
            copied: 0,
            receipt: None,
            reservation_error: None,
            committed_directory: None,
            namespace_synced: false,
        })
    }

    /// A retry may choose another leaf in the same approved held directory.
    pub(super) fn retarget(&mut self, destination: Destination) -> io::Result<()> {
        if self.receipt.is_some()
            || self.destination.directory != destination.directory
            || !valid_received_name(&destination.name)
        {
            return Err(invalid("Choose another name in the approved folder."));
        }
        self.destination = destination;
        Ok(())
    }

    /// Called only for an exact domain Publish effect after all provider writers
    /// are closed. Cancellation is checked before work and immediately before
    /// each commit; a successful publication receipt always wins later Stop.
    pub(super) fn attempt(
        &mut self,
        directory: &DirectoryLease,
        source: &mut ClosedStage,
        stopped: &AtomicBool,
    ) -> PublicationResult {
        self.attempt_with_sync(directory, source, stopped, File::sync_all)
    }

    fn attempt_with_sync(
        &mut self,
        directory: &DirectoryLease,
        source: &mut ClosedStage,
        stopped: &AtomicBool,
        mut sync: impl FnMut(&File) -> io::Result<()>,
    ) -> PublicationResult {
        if let Some(receipt) = &self.receipt {
            return PublicationResult::Published {
                bytes: receipt.bytes,
            };
        }
        if directory.identity != self.destination.directory
            || source.offer().transfer != self.transfer
            || source.identity().device != self.stage.device
            || source.identity().inode != self.stage.inode
            || source.bytes != self.stage.bytes
        {
            return PublicationResult::Failed(
                "The received file or selected folder changed identity.".into(),
            );
        }
        if let Some(error) = &self.reservation_error {
            return PublicationResult::Failed(error.to_string());
        }
        if stopped.load(Ordering::Acquire) {
            return PublicationResult::Cancelled;
        }
        // Keep the same selected authority before either irreversible commit.
        // An Arc clone retains the actual directory without another FD/open.
        self.committed_directory = Some(Arc::clone(&directory.directory));
        if self.copy.is_none() {
            if let Err(error) = sync(source.payload()) {
                return publication_error(error);
            }
            if stopped.load(Ordering::Acquire) {
                return PublicationResult::Cancelled;
            }
            match try_publish_held(
                &directory.directory,
                source.source_directory(),
                source.source_name(),
                source.payload(),
                FileIdentity {
                    device: self.stage.device,
                    inode: self.stage.inode,
                },
                self.stage.bytes,
                &self.destination.name,
            ) {
                Ok(Some(receipt)) => {
                    // Publication already committed. Any ledger error remains
                    // cleanup-pending and cannot turn that fact into failure.
                    // Cleanup retries acceptance and reports any refusal.
                    let bytes = receipt.bytes;
                    self.receipt = Some(receipt);
                    let _ = source.accept_publication(self.receipt.as_ref().unwrap());
                    let _ = self.sync_committed_directory_with(&mut sync);
                    return PublicationResult::Published { bytes };
                }
                Ok(None) => {}
                Err(error) => return publication_error(error),
            }
            match directory.directory.stage() {
                Ok(stage) => self.copy = Some(stage),
                Err(error) => {
                    let detail = error.to_string();
                    // Keep typed ReservationFailure, including its held FDs and
                    // exact names. Never lose recovery authority in a string.
                    if error
                        .get_ref()
                        .is_some_and(|inner| inner.is::<seeddesk_atomic_file::ReservationFailure>())
                    {
                        self.reservation_error = Some(error);
                    }
                    return PublicationResult::Failed(detail);
                }
            }
        }
        let copy = self.copy.as_mut().expect("reserved copy stage");
        match copy_held(
            source.payload(),
            copy,
            &mut self.copied,
            self.stage.bytes,
            stopped,
        ) {
            Ok(false) => return PublicationResult::Cancelled,
            Err(error) => return publication_error(error),
            Ok(true) => {}
        }
        if let Err(error) = sync(copy.file()) {
            return publication_error(error);
        }
        if stopped.load(Ordering::Acquire) {
            return PublicationResult::Cancelled;
        }
        match copy.publish(&self.destination.name) {
            Ok(receipt) => {
                // The generic publisher has committed. Keep this source's
                // exact copied-publication receipt before any later cleanup
                // checkpoints; a ledger error cannot reverse that commit.
                let bytes = receipt.bytes;
                self.receipt = Some(receipt);
                let _ =
                    source.accept_copied_publication(&self.stage, self.receipt.as_ref().unwrap());
                let _ = self.sync_committed_directory_with(&mut sync);
                PublicationResult::Published { bytes }
            }
            Err(error) => publication_error(error),
        }
    }

    /// RetainStage removes only redundant destination copies. The exact
    /// provider data stays available for Save received data or explicit Discard.
    pub(super) fn cleanup_copy(&mut self) -> io::Result<()> {
        self.cleanup_copy_with(|error| {
            error
                .get_mut()
                .and_then(|source| {
                    source.downcast_mut::<seeddesk_atomic_file::ReservationFailure>()
                })
                .ok_or_else(|| invalid("The retained reservation has no exact cleanup authority."))?
                .cleanup_empty()
        })
    }

    fn cleanup_copy_with(
        &mut self,
        cleanup_reservation: impl FnOnce(&mut io::Error) -> io::Result<()>,
    ) -> io::Result<()> {
        self.sync_committed_directory_with(File::sync_all)?;
        if let Some(error) = &mut self.reservation_error {
            // Keep the original error and its held capabilities until the
            // exact shared reservation reports successful cleanup. A refusal
            // must leave both it and any partial copy available for retry.
            cleanup_reservation(error)?;
            self.reservation_error = None;
        }
        if let Some(copy) = &mut self.copy {
            copy.discard()?;
        }
        self.copy = None;
        self.copied = 0;
        Ok(())
    }

    /// The caller records Published before cleanup. Its final outcome remains
    /// pending until this succeeds; a retry cannot publish or overwrite again.
    pub(super) fn cleanup_published(&mut self, source: &mut ClosedStage) -> io::Result<()> {
        self.cleanup_published_with_sync(source, File::sync_all)
    }

    fn cleanup_published_with_sync(
        &mut self,
        source: &mut ClosedStage,
        sync: impl FnMut(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        // Post-commit fsync errors preserve Published and the exact original
        // data. Retry the durability barrier, never the irreversible publish.
        self.sync_committed_directory_with(sync)?;
        let receipt = self
            .receipt
            .as_ref()
            .ok_or_else(|| invalid("The received data has not been published."))?;
        // Retry the cached receipt acceptance rather than making an earlier
        // error permanent. ClosedStage separately retries durable disposition
        // updates after exact source cleanup, without publishing again.
        let accepted =
            if receipt.file.device == self.stage.device && receipt.file.inode == self.stage.inode {
                source.accept_publication(receipt)
            } else {
                source.accept_copied_publication(&self.stage, receipt)
            };
        accepted?;
        self.cleanup_copy()?;
        source.discard()
    }

    fn sync_committed_directory_with(
        &mut self,
        mut sync: impl FnMut(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.receipt.is_some() && !self.namespace_synced {
            let directory = self.committed_directory.as_ref().ok_or_else(|| {
                invalid("The committed publication has no held destination authority.")
            })?;
            sync(directory.file())?;
            self.namespace_synced = true;
        }
        Ok(())
    }
}

/// Streams via the held payload FD if the provider payload was unlinked by its abort path instead
/// of relying on the vanished name.
/// All other rename refusals (destination collision, replaced source) still fail.
fn try_publish_held(
    directory: &PublishDirectory,
    source_directory: &File,
    source_name: &OsStr,
    payload: &File,
    expected: FileIdentity,
    bytes: u64,
    target_name: &str,
) -> io::Result<Option<Published>> {
    let metadata = payload.metadata()?;
    if !metadata.is_file()
        || metadata.dev() != expected.device
        || metadata.ino() != expected.inode
        || metadata.len() != bytes
    {
        return Err(invalid(
            "The closed received data changed identity or size.",
        ));
    }
    if metadata.nlink() == 0 {
        return Ok(None);
    }
    match directory.publish_held(source_directory, source_name, payload, target_name) {
        Ok(receipt) => Ok(Some(receipt)),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn copy_held(
    source: &File,
    destination: &mut NewFile,
    copied: &mut u64,
    bytes: u64,
    stopped: &AtomicBool,
) -> io::Result<bool> {
    if source.metadata()?.len() != bytes || destination.file().metadata()?.len() != *copied {
        return Err(invalid(
            "The closed received data or its private copy changed size.",
        ));
    }
    copy_stream(
        |buffer, offset| source.read_at(buffer, offset),
        |buffer| destination.write(buffer),
        copied,
        bytes,
        || stopped.load(Ordering::Acquire),
    )
}

fn copy_stream(
    mut read_at: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    copied: &mut u64,
    bytes: u64,
    mut stopped: impl FnMut() -> bool,
) -> io::Result<bool> {
    // Cross-filesystem or already-unlinked publication uses this bounded
    // buffer. No payload is queued in memory; each partial write is accounted.
    let mut buffer = [0u8; 64 * 1024];
    while *copied < bytes {
        if stopped() {
            return Ok(false);
        }
        let count = (bytes - *copied).min(buffer.len() as u64) as usize;
        let read = loop {
            match read_at(&mut buffer[..count], *copied) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => break result?,
            }
        };
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The received data ended before the closed-stage receipt.",
            ));
        }
        let mut written = 0;
        while written < read {
            if stopped() {
                return Ok(false);
            }
            match write(&buffer[written..read]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "The destination could not accept the received data.",
                    ))
                }
                Ok(count) => {
                    written += count;
                    *copied += count as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(true)
}

fn publication_error(error: io::Error) -> PublicationResult {
    if error.kind() == io::ErrorKind::AlreadyExists {
        PublicationResult::Exists
    } else {
        PublicationResult::Failed(error.to_string())
    }
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

#[cfg(test)]
#[path = "destination_tests.rs"]
mod tests;

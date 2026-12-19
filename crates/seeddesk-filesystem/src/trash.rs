//! Shared non-replacing Trash transaction boundary: writers must sync reserved metadata before
//! Ready, perform one same-mount NOREPLACE rename, then check Moved (restoring without replacement
//! or returning RecoveryRequired with the receipt if postcheck fails, since Linux has no
//! compare-inode rename).
//! Cancellation and lost replies after commit are never reasons to replay or undo a verified move.
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::entry::{CheckedEntry, EntryError, FileIdentity};
use crate::metadata::{self, MetadataError};
use crate::mounts::{normalized_absolute, MountError, MountIdentity, MountTable};
use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};

#[derive(Clone, Debug)]
pub struct Context {
    data_home: PathBuf,
    uid: u32,
    deletion_date: String,
}
impl Context {
    /// Desktop-owned configuration only; no portal options or environment
    /// lookups belong here. The caller supplies local civil time explicitly.
    pub fn new(data_home: PathBuf, uid: u32, deletion_date: String) -> Result<Self, Error> {
        if !normalized_absolute(&data_home) || data_home == Path::new("/") {
            return Err(Error::InvalidContext);
        }
        metadata::validate_deletion_date(&deletion_date).map_err(Error::Metadata)?;
        Ok(Self {
            data_home,
            uid,
            deletion_date,
        })
    }
    #[must_use]
    pub fn data_home(&self) -> &Path {
        &self.data_home
    }
    #[must_use]
    pub fn uid(&self) -> u32 {
        self.uid
    }
    #[must_use]
    pub fn deletion_date(&self) -> &str {
        &self.deletion_date
    }
}

/// Native callers retain their own admission policy; Checked is the stricter
/// scoped operation. Neither variant turns a descriptor into dentry authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Native,
    Checked,
}
impl Admission {
    pub(crate) fn read_table(self) -> Result<MountTable, Error> {
        match self {
            Self::Native => MountTable::read_native(),
            Self::Checked => MountTable::read_current(),
        }
        .map_err(Error::Mount)
    }
    pub(crate) fn allows(self, mount: &MountIdentity) -> bool {
        match self {
            Self::Native => true,
            Self::Checked => mount.supports_local_files(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    OpenParent,
    InspectParent,
    ObserveLocation,
    ReserveMetadata,
    WriteMetadata,
    SyncMetadata,
    Rename,
    SyncDirectories,
    Restore,
    CleanupMetadata,
}
#[derive(Debug)]
pub enum Error {
    Entry(EntryError),
    Mount(MountError),
    Metadata(MetadataError),
    Io {
        operation: Operation,
        source: io::Error,
    },
    InvalidContext,
    UnsafeLocation,
    /// A private Trash directory has the wrong owner or allows others to write.
    PrivateDirectoryPermissions,
    ParentChanged,
    CrossMount,
    Cancelled,
    RecoveryUnavailable,
    PayloadChanged,
    Limit,
    Recovery {
        cause: Box<Error>,
        restore: Box<Error>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    Source,
    Mount,
    Metadata,
    Io,
    InvalidContext,
    UnsafeLocation,
    ParentChanged,
    CrossMount,
    Cancelled,
    RecoveryUnavailable,
    PayloadChanged,
    Limit,
    Recovery,
}
impl Error {
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Entry(_) => ErrorCode::Source,
            Self::Mount(_) => ErrorCode::Mount,
            Self::Metadata(_) => ErrorCode::Metadata,
            Self::Io { .. } => ErrorCode::Io,
            Self::InvalidContext => ErrorCode::InvalidContext,
            Self::UnsafeLocation | Self::PrivateDirectoryPermissions => ErrorCode::UnsafeLocation,
            Self::ParentChanged => ErrorCode::ParentChanged,
            Self::CrossMount => ErrorCode::CrossMount,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::RecoveryUnavailable => ErrorCode::RecoveryUnavailable,
            Self::PayloadChanged => ErrorCode::PayloadChanged,
            Self::Limit => ErrorCode::Limit,
            Self::Recovery { .. } => ErrorCode::Recovery,
        }
    }
    #[must_use]
    pub fn errno(&self) -> Option<i32> {
        match self {
            Self::Io { source, .. } => source.raw_os_error(),
            Self::Entry(EntryError::Io(source)) | Self::Mount(MountError::Io(source)) => {
                source.raw_os_error()
            }
            Self::Recovery { restore, .. } => restore.errno(),
            _ => None,
        }
    }
    pub fn io(operation: Operation, source: impl Into<io::Error>) -> Self {
        Self::Io {
            operation,
            source: source.into(),
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entry(error) => write!(out, "source check: {error}"),
            Self::Mount(error) => write!(out, "{error}"),
            Self::Metadata(error) => write!(out, "{error}"),
            Self::Io { operation, source } => write!(out, "{operation:?}: {source}"),
            Self::Recovery { cause, restore } => write!(out, "{cause}; restoration: {restore}"),
            other => write!(out, "Trash transaction: {:?}", other.code()),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Entry(error) => Some(error),
            Self::Mount(error) => Some(error),
            Self::Metadata(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            Self::Recovery { restore, .. } => Some(restore.as_ref()),
            _ => None,
        }
    }
}

/// A raw basename and a held parent, never a reconstructed authority by path.
/// The logical path is a label; all transaction I/O uses the held parent.
#[derive(Debug)]
pub struct HeldLocation {
    parent: File,
    basename: OsString,
    logical_path: PathBuf,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocationObservation {
    Named(PathBuf),
    /// The parent was unlinked. The descriptor remains held, but this label
    /// must never be offered as a reachable recovery pathname.
    Detached {
        last_parent_name: PathBuf,
        basename: OsString,
    },
}
impl HeldLocation {
    pub fn new(parent: File, basename: OsString, logical_path: PathBuf) -> Result<Self, Error> {
        let bytes = basename.as_bytes();
        if bytes.is_empty()
            || bytes == b"."
            || bytes == b".."
            || bytes.contains(&0)
            || bytes.contains(&b'/')
            || !normalized_absolute(&logical_path)
            || logical_path.file_name() != Some(basename.as_os_str())
        {
            return Err(Error::UnsafeLocation);
        }
        Ok(Self {
            parent,
            basename,
            logical_path,
        })
    }
    #[must_use]
    pub fn parent(&self) -> &File {
        &self.parent
    }
    #[must_use]
    pub fn basename(&self) -> &OsStr {
        &self.basename
    }
    #[must_use]
    pub fn logical_path(&self) -> &Path {
        &self.logical_path
    }

    /// Observe the held parent's current name, including a rename of a Trash
    /// ancestor. A failure is unknown, never permission to substitute a label.
    pub fn observe(&self) -> Result<LocationObservation, Error> {
        self.observe_with(Admission::Checked)
    }
    pub fn observe_with(&self, admission: Admission) -> Result<LocationObservation, Error> {
        // descriptor-path: in-process reads where this process's own held parent is now
        let parent = std::fs::read_link(format!("/proc/self/fd/{}", self.parent.as_raw_fd()))
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?;
        let mounts = admission.read_table()?;
        self.admit_with(&mounts, admission)?;
        let metadata = self
            .parent
            .metadata()
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?;
        if !metadata.is_dir() {
            return Err(Error::UnsafeLocation);
        }
        if metadata.nlink() == 0 {
            Ok(LocationObservation::Detached {
                last_parent_name: parent,
                basename: self.basename.clone(),
            })
        } else if normalized_absolute(&parent) {
            Ok(LocationObservation::Named(parent.join(&self.basename)))
        } else {
            Err(Error::RecoveryUnavailable)
        }
    }

    /// Recovery may use a held parent whose logical name was replaced. Admit
    /// its actual mount from kernel fdinfo before asking it for any metadata.
    pub(crate) fn admit_with(
        &self,
        mounts: &MountTable,
        admission: Admission,
    ) -> Result<u64, Error> {
        let mount_id = crate::entry::descriptor_mount_id(&self.parent)
            .map_err(|error| Error::io(Operation::InspectParent, error))?;
        let mount = mounts
            .mounts()
            .iter()
            .find(|mount| mount.id == mount_id)
            .ok_or(Error::RecoveryUnavailable)?;
        if !admission.allows(mount) {
            return Err(Error::RecoveryUnavailable);
        }
        Ok(mount_id)
    }

    /// Classify before any path I/O, then prove the logical parent still names
    /// the held directory in this mount namespace. No links are followed.
    pub fn verify_parent(&self, mounts: &MountTable) -> Result<FileIdentity, Error> {
        let logical_parent = self.logical_path.parent().ok_or(Error::UnsafeLocation)?;
        let mount = mounts.mount_for(logical_parent).map_err(Error::Mount)?;
        if !mount.supports_checked_trash() {
            return Err(Error::Mount(if mount.read_only {
                MountError::ReadOnly
            } else {
                MountError::Unsupported
            }));
        }
        if crate::entry::descriptor_mount_id(&self.parent)
            .map_err(|error| Error::io(Operation::InspectParent, error))?
            != mount.id
        {
            return Err(Error::ParentChanged);
        }
        let actual = FileIdentity::read_fd(&self.parent)
            .map_err(|error| Error::io(Operation::InspectParent, error))?;
        if actual.mount_id != mount.id {
            return Err(Error::ParentChanged);
        }
        let current =
            crate::entry::open_checked_directory(logical_parent, mounts).map_err(Error::Entry)?;
        if FileIdentity::read_fd(&current)
            .map_err(|error| Error::io(Operation::InspectParent, error))?
            != actual
        {
            return Err(Error::ParentChanged);
        }
        Ok(actual)
    }
}

/// Post-rename observation of the inode currently at the held payload name.
/// This is not an atomic receipt from rename: another writer can change that
/// name before observation. Keep the pin and report that uncertainty honestly.
#[derive(Debug)]
pub struct ObservedPayload {
    file: File,
    identity: FileIdentity,
    observed_location: LocationObservation,
}
impl ObservedPayload {
    pub fn at(location: &HeldLocation, mounts: &MountTable) -> Result<Self, Error> {
        Self::at_with(location, mounts, Admission::Checked)
    }
    pub fn at_with(
        location: &HeldLocation,
        mounts: &MountTable,
        admission: Admission,
    ) -> Result<Self, Error> {
        let parent_mount = location.admit_with(mounts, admission)?;
        // Opens one raw basename under the admitted held parent with NO_XDEV (refusing new mounts)
        // and O_PATH|NOFOLLOW (pinning symlinks without reading through them).
        // Native recovery must preserve any unexpected file kind instead of assuming the requested
        // regular file.
        let file: File = openat2(
            location.parent(),
            location.basename(),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|error| Error::io(Operation::ObserveLocation, error))?
        .into();
        if crate::entry::descriptor_mount_id(&file)
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?
            != parent_mount
        {
            return Err(Error::CrossMount);
        }
        let identity = FileIdentity::read_fd(&file)
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?;
        if identity.mount_id != parent_mount {
            return Err(Error::CrossMount);
        }
        let observed_location = location.observe_with(admission)?;
        Ok(Self {
            file,
            identity,
            observed_location,
        })
    }
    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }
    #[must_use]
    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// The raw location observed with this pin before transaction postchecks.
    /// A later rename/replacement may change it; this is timestamped-by-order
    /// evidence, never an atomic rename receipt or a promise of reachability.
    #[must_use]
    pub fn observed_location(&self) -> &LocationObservation {
        &self.observed_location
    }

    /// Use before AND after a restoration. Even two successful observations
    /// cannot close the rename gap; a subsequent mismatch requires retained
    /// recovery evidence rather than a claim that nothing was changed.
    pub fn verify_at(&self, location: &HeldLocation, mounts: &MountTable) -> Result<(), Error> {
        self.verify_at_with(location, mounts, Admission::Checked)
    }
    pub fn verify_at_with(
        &self,
        location: &HeldLocation,
        mounts: &MountTable,
        admission: Admission,
    ) -> Result<(), Error> {
        let mount_id = crate::entry::descriptor_mount_id(&self.file)
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?;
        let mount = mounts
            .mounts()
            .iter()
            .find(|mount| mount.id == mount_id)
            .ok_or(Error::RecoveryUnavailable)?;
        if !admission.allows(mount) {
            return Err(Error::RecoveryUnavailable);
        }
        if mount_id != self.identity.mount_id {
            return Err(Error::PayloadChanged);
        }
        let pinned = FileIdentity::read_fd(&self.file)
            .map_err(|error| Error::io(Operation::ObserveLocation, error))?;
        if pinned != self.identity
            || Self::at_with(location, mounts, admission)?.identity != self.identity
        {
            return Err(Error::PayloadChanged);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum PayloadEvidence {
    /// A rename happened but no destination inode could be observed safely.
    Unobserved,
    Observed(ObservedPayload),
}

/// Retain this evidence on every outcome after a successful rename, including
/// restoration. A lost reply does not dispose of recovery handles/metadata.
#[derive(Debug)]
pub struct Receipt {
    pub source: HeldLocation,
    pub payload: HeldLocation,
    pub metadata: HeldLocation,
    /// Pins the original inode even after the source capability is dropped.
    pub source_file: File,
    pub source_identity: FileIdentity,
    pub metadata_bytes: Vec<u8>,
    /// Kept separately from the requested source: the moved/observed payload
    /// may be a different inode after replacement in the rename gap.
    pub payload_evidence: PayloadEvidence,
}
#[derive(Debug)]
pub enum Outcome {
    /// This transaction performed no rename. Other writers may still have
    /// changed the source; this does not assert it is untouched or unchanged.
    NotMoved { error: Error },
    Moved {
        receipt: Receipt,
        warnings: Vec<Error>,
    },
    /// A no-replacing restoration was verified after a move. Side effects
    /// happened even when the final source location is again the original.
    Restored {
        receipt: Receipt,
        error: Error,
        warnings: Vec<Error>,
    },
    /// At least one rename occurred and its final result needs inspection.
    /// Retain both locations and metadata, and never try another store/replay.
    RecoveryRequired { receipt: Receipt, error: Error },
}
impl Outcome {
    #[must_use]
    pub fn receipt(&self) -> Option<&Receipt> {
        match self {
            Self::NotMoved { .. } => None,
            Self::Moved { receipt, .. }
            | Self::Restored { receipt, .. }
            | Self::RecoveryRequired { receipt, .. } => Some(receipt),
        }
    }
    #[must_use]
    pub fn renamed(&self) -> bool {
        !matches!(self, Self::NotMoved { .. })
    }
}

pub enum TransferPhase<'a> {
    Ready(&'a HeldLocation),
    Moved(&'a HeldLocation),
    Restoring(&'a HeldLocation),
    Restored,
}
/// The extracted shared writer calls these checkpoints at its real rename
/// boundaries. Native transfers supply their existing observer; portal
/// transfers use CheckedTransfer and cannot forge an admitted source.
pub trait TransferObserver {
    fn check(&mut self, phase: TransferPhase<'_>) -> Result<(), Error>;
}

pub struct CheckedTransfer<'a> {
    entry: &'a CheckedEntry,
    cancelled: &'a AtomicBool,
}
impl<'a> CheckedTransfer<'a> {
    #[must_use]
    pub fn new(entry: &'a CheckedEntry, cancelled: &'a AtomicBool) -> Self {
        Self { entry, cancelled }
    }
    #[must_use]
    pub fn entry(&self) -> &CheckedEntry {
        self.entry
    }

    /// A table parameter makes deterministic mount fixtures possible. The
    /// production observer always reads fresh kernel evidence below.
    pub fn check_with_table(
        &self,
        phase: TransferPhase<'_>,
        mounts: &MountTable,
    ) -> Result<(), Error> {
        match phase {
            TransferPhase::Ready(destination) => {
                if self.cancelled.load(Ordering::Acquire) {
                    return Err(Error::Cancelled);
                }
                self.entry.revalidate(mounts).map_err(Error::Entry)?;
                self.check_destination(destination, mounts)?;
                if self.cancelled.load(Ordering::Acquire) {
                    return Err(Error::Cancelled);
                }
                Ok(())
            }
            TransferPhase::Moved(destination) => {
                self.entry
                    .verify_source_parent(mounts)
                    .map_err(Error::Entry)?;
                self.check_destination(destination, mounts)?;
                self.entry
                    .verify_at(destination.parent(), destination.basename())
                    .map_err(Error::Entry)
            }
            TransferPhase::Restoring(destination) => {
                self.entry
                    .verify_source_parent(mounts)
                    .map_err(Error::Entry)?;
                self.check_destination(destination, mounts)
            }
            TransferPhase::Restored => self.entry.revalidate(mounts).map_err(Error::Entry),
        }
    }
    fn check_destination(
        &self,
        destination: &HeldLocation,
        mounts: &MountTable,
    ) -> Result<(), Error> {
        let identity = destination.verify_parent(mounts)?;
        if identity.mount_id != self.entry.identity().mount_id
            || identity.device != self.entry.identity().device
        {
            return Err(Error::CrossMount);
        }
        Ok(())
    }
}
impl TransferObserver for CheckedTransfer<'_> {
    fn check(&mut self, phase: TransferPhase<'_>) -> Result<(), Error> {
        let table = MountTable::read_current().map_err(Error::Mount)?;
        self.check_with_table(phase, &table)
    }
}

#[cfg(test)]
#[path = "trash_tests.rs"]
mod tests;

/// One scoped operation. Admission is checked again using a fresh namespace
/// before any store lookup and at every actual transfer boundary.
pub fn put_checked(entry: &CheckedEntry, context: &Context, cancelled: &AtomicBool) -> Outcome {
    let prepared = (|| {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let mounts = MountTable::read_current().map_err(Error::Mount)?;
        entry.revalidate(&mounts).map_err(Error::Entry)?;
        let source = crate::storage::Source::checked(entry)?;
        let mut dirs = crate::storage::CheckedDirectories;
        let stores = crate::storage::checked_stores(entry, context, &mut dirs)?;
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        Ok((source, stores))
    })();
    match prepared {
        Err(error) => Outcome::NotMoved { error },
        Ok((source, stores)) => crate::storage::put_from(
            source,
            context,
            &stores,
            &mut crate::storage::CheckedDirectories,
            &mut CheckedTransfer::new(entry, cancelled),
            Admission::Checked,
        ),
    }
}

//! Stream a new file into a private stage and publish it without replacement.
//!
//! Directory descriptors, not remembered paths, authorize every operation. A
//! stage lives in a new private directory within the chosen directory. Its
//! payload is created exclusively and both identities are checked before
//! publication or explicit removal. There is no automatic removal on drop:
//! failed or abandoned writes remain available for the caller's recovery policy.
//!
//! A filesystem without Unix permissions of its own — FAT, exFAT or NTFS, as a
//! USB drive is usually mounted — shows every directory with the permissions
//! its mount chose, whatever mode it was made with. There a stage cannot be
//! more private than the file finally published beside it; it is taken when
//! no other account can write in it, which is what keeps another account from
//! changing or swapping the payload. See [`Permissions`].

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const PAYLOAD: &str = "payload";
const RESERVATION_ATTEMPTS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl FileIdentity {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permissions {
    Kept,
    /// FAT, exFAT, and NTFS (including via FUSE) keep no Unix permissions: the mount sets every
    /// entry's owner and mode, and `chmod` cannot change a new owner-only directory.
    SetByMount,
}

impl Permissions {
    pub fn of(directory: impl AsFd) -> io::Result<Self> {
        Ok(if permissions_set_by_mount(directory.as_fd())? {
            Self::SetByMount
        } else {
            Self::Kept
        })
    }

    /// Checks whether `metadata` has the tightest privacy this filesystem allows (owner-only, or
    /// non-other-writable on `SetByMount`); `false` means it is not the directory we created, while
    /// a world-writable mount returns `Err`.
    pub fn private(self, metadata: &Metadata) -> io::Result<bool> {
        if !metadata.is_dir() {
            return Ok(false);
        }
        if metadata.mode() & 0o077 == 0 {
            return Ok(true);
        }
        match self {
            Self::Kept => Ok(false),
            Self::SetByMount if metadata.mode() & 0o022 != 0 => Err(shared_drive()),
            Self::SetByMount => Ok(metadata.mode() & 0o7000 == 0),
        }
    }
}

/// `statfs(2)` magic numbers for filesystems without Unix permissions; FUSE covers
/// `ntfs-3g`/`exfat-fuse`, while permission-keeping FUSE already shows new directories owner-only
/// and needs no exclusion.
const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
const EXFAT_SUPER_MAGIC: u64 = 0x2011_bab0;
const NTFS3_SUPER_MAGIC: u64 = 0x7366_746e;
const NTFS_SB_MAGIC: u64 = 0x5346_544e;
const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;

#[cfg(target_os = "linux")]
fn permissions_set_by_mount(directory: std::os::fd::BorrowedFd<'_>) -> io::Result<bool> {
    Ok(matches!(
        u64::try_from(fs::fstatfs(directory)?.f_type),
        Ok(MSDOS_SUPER_MAGIC
            | EXFAT_SUPER_MAGIC
            | NTFS3_SUPER_MAGIC
            | NTFS_SB_MAGIC
            | FUSE_SUPER_MAGIC)
    ))
}

#[cfg(not(target_os = "linux"))]
fn permissions_set_by_mount(_directory: std::os::fd::BorrowedFd<'_>) -> io::Result<bool> {
    Ok(false)
}

/// How private a held stage directory was when it was taken, and must stay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protection {
    OwnerOnly,
    OthersCannotWrite,
}

impl Protection {
    fn observed(metadata: &Metadata, permissions: Permissions) -> io::Result<Self> {
        if !permissions.private(metadata)? {
            return Err(changed_stage());
        }
        Ok(if metadata.mode() & 0o077 == 0 {
            Self::OwnerOnly
        } else {
            Self::OthersCannotWrite
        })
    }

    fn check(self, metadata: &Metadata) -> io::Result<()> {
        let refused = match self {
            Self::OwnerOnly => 0o077,
            Self::OthersCannotWrite => 0o7022,
        };
        if !metadata.is_dir() || metadata.mode() & refused != 0 {
            return Err(changed_stage());
        }
        Ok(())
    }
}

/// Receipt returned only after `RENAME_NOREPLACE` succeeds, identifying destination and payload at
/// that instant even if paths later change. Makes no durability or transfer-completeness claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub directory: FileIdentity,
    pub target_name: OsString,
    pub file: FileIdentity,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct PublishDirectory {
    directory: File,
    identity: FileIdentity,
}

impl PublishDirectory {
    /// Adopt an already chosen directory. A regular file is refused.
    /// Linux is required; other platforms return `Unsupported`.
    pub fn from_file(directory: File) -> io::Result<Self> {
        supported()?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the destination is not a directory",
            ));
        }
        Ok(Self {
            directory,
            identity: FileIdentity::of(&metadata),
        })
    }

    /// Open a directory chosen by the caller, refusing a final symlink.
    /// Use `from_file` when a chooser already supplied the authority.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        supported()?;
        let directory = fs::open(
            path.as_ref(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Self::from_file(directory.into())
    }

    /// Open an already resolved absolute directory, refusing symbolic links
    /// in every component. Retain this descriptor through later path changes.
    pub fn open_exact(path: impl AsRef<Path>) -> io::Result<Self> {
        use std::path::Component;
        let path = path.as_ref();
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "an exact directory must be absolute",
            ));
        }
        // O_PATH allows traversing execute-only (unreadable) ancestor directories.
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory: File = fs::open("/", flags, Mode::empty())?.into();
        for part in path.components() {
            match part {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    directory = fs::openat(&directory, name, flags, Mode::empty())?.into()
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "an exact directory contains a parent component",
                    ))
                }
            }
        }
        let directory = fs::openat(
            &directory,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Self::from_file(directory.into())
    }

    /// Descriptor-only producers can stage replacements in non-sticky shared directories because
    /// the held owner-only stage blocks other accounts and swapped names refuse publication/cleanup
    /// without recursive removal. On `SetByMount`, others cannot write the stage and readability
    /// matches the replaced file.
    pub(crate) fn stage_for_replacement(&self) -> io::Result<NewFile> {
        let mut entropy = File::open("/dev/urandom")?;
        self.stage_with_policy(
            (0..RESERVATION_ATTEMPTS).map(|_| random_stage_name(&mut entropy)),
            |_, _| Ok(()),
            true,
            None,
        )
    }

    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    pub fn file(&self) -> &File {
        &self.directory
    }

    /// Stop/reap all external writers first; requires single-component names, a private source dir,
    /// and an exact regular-file match, leaving source ownership and cleanup to the caller.
    /// Pre-allocates the receipt so `RENAME_NOREPLACE` is the commit point (`EXDEV` and all errors
    /// leave source untouched for `stage()` fallback).
    pub fn publish_held(
        &self,
        source_directory: &File,
        source_name: impl AsRef<OsStr>,
        payload: &File,
        target_name: impl AsRef<OsStr>,
    ) -> io::Result<Published> {
        let source_name = source_name.as_ref();
        let target_name = target_name.as_ref();
        component(source_name)?;
        component(target_name)?;
        let directory = source_directory.metadata()?;
        private_directory(&directory)?;
        let metadata = payload.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != directory.uid() {
            return Err(changed_stage());
        }
        protected_parent(&self.directory.metadata()?, metadata.uid())?;
        let identity = FileIdentity::of(&metadata);
        named_identity(
            source_directory,
            source_name,
            identity,
            FileType::RegularFile,
        )?;
        let receipt = Published {
            directory: self.identity,
            target_name: target_name.to_owned(),
            file: identity,
            bytes: metadata.len(),
        };
        rename_new(source_directory, source_name, &self.directory, target_name)?;
        Ok(receipt)
    }

    /// Uses 128-bit `/dev/urandom` names (failing before `mkdir` if entropy fails) to prevent
    /// preoccupation, never adopts existing entries/symlinks, and requires sticky bit plus
    /// self/root ownership on other-writable dirs to block mkdir-to-open swaps. Enforces no
    /// other-account access (including inherited ACLs, or no-write on `SetByMount`), returning
    /// `ReservationFailure` on uncleaned failures.
    pub fn stage(&self) -> io::Result<NewFile> {
        let mut entropy = File::open("/dev/urandom")?;
        self.stage_with(
            (0..RESERVATION_ATTEMPTS).map(|_| random_stage_name(&mut entropy)),
            |_, _| Ok(()),
        )
    }

    #[cfg(test)]
    fn stage_with_names(&self, names: impl IntoIterator<Item = OsString>) -> io::Result<NewFile> {
        self.stage_with(names.into_iter().map(Ok), |_, _| Ok(()))
    }

    fn stage_with(
        &self,
        names: impl IntoIterator<Item = io::Result<OsString>>,
        checkpoint: impl FnMut(ReservationStep, &PendingReservation) -> io::Result<()>,
    ) -> io::Result<NewFile> {
        self.stage_with_policy(names, checkpoint, false, None)
    }

    fn stage_with_policy(
        &self,
        names: impl IntoIterator<Item = io::Result<OsString>>,
        mut checkpoint: impl FnMut(ReservationStep, &PendingReservation) -> io::Result<()>,
        replacement: bool,
        permissions: Option<Permissions>,
    ) -> io::Result<NewFile> {
        let parent = self.directory.metadata()?;
        if !replacement && parent.mode() & 0o022 != 0 && parent.mode() & 0o1000 == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the destination allows other accounts to replace private stages",
            ));
        }
        for name in names {
            let name = name?;
            component(&name)?;
            // Clone before mkdir: a descriptor shortage must leave no unnamed
            // reservation for which even the destination authority was lost.
            let destination = Self {
                directory: self.directory.try_clone()?,
                identity: self.identity,
            };
            match fs::mkdirat(&destination.directory, &name, Mode::RWXU) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            }
            let mut reservation = PendingReservation {
                replacement,
                permissions,
                protection: None,
                destination,
                name,
                directory: None,
                identity: None,
                owner: None,
                file: None,
                file_identity: None,
                // Without account-ID syscalls, an early error in a sticky
                // directory owned by another account cannot prove ownership.
                // Retain it explicitly rather than remove an uncertain entry.
                cleanup_authorized: parent.mode() & 0o022 == 0 || parent.uid() == 0,
            };
            if let Err(cause) = reservation.prepare(&mut checkpoint) {
                return Err(reservation.failure(cause));
            }
            return Ok(reservation.into_new_file());
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve a fresh private stage",
        ))
    }
}

fn random_stage_name(entropy: &mut impl Read) -> io::Result<OsString> {
    let mut bytes = [0u8; 16];
    entropy.read_exact(&mut bytes)?;
    Ok(format!(".seeddesk-new.{:032x}", u128::from_be_bytes(bytes)).into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReservationStep {
    Created,
    DirectoryHeld,
    DirectoryOpened,
    PayloadOpened,
    Verified,
}

/// Initialization error when a reservation could not be safely removed (extract via
/// `downcast_ref::<ReservationFailure>()`). Does not auto-delete or recursively clean up on drop;
/// captured identities may be absent or no longer match their names.
#[derive(Debug)]
pub struct ReservationFailure {
    pub cause: io::Error,
    pub cleanup_error: io::Error,
    retained: PendingReservation,
    cleaned: bool,
}

impl ReservationFailure {
    /// Stop external writers first; rechecks held identities, names, and protected parent, refusing
    /// nonempty payloads, replaced entries, or foreign recursion. Caches completion so later
    /// same-name entries are untouched, and requires the held original to be unlinked.
    pub fn cleanup_empty(&mut self) -> io::Result<()> {
        if !self.cleaned {
            self.retained.cleanup_empty()?;
            self.cleaned = true;
        }
        Ok(())
    }

    pub fn destination(&self) -> &File {
        &self.retained.destination.directory
    }

    pub fn destination_identity(&self) -> FileIdentity {
        self.retained.destination.identity
    }

    pub fn stage_directory_name(&self) -> &OsStr {
        &self.retained.name
    }

    pub fn stage_identity(&self) -> Option<FileIdentity> {
        self.retained.identity
    }

    /// May be an `O_PATH` descriptor after an early initialization failure.
    /// It retains identity and supports directory-relative inspection.
    pub fn stage_directory(&self) -> Option<&File> {
        self.retained.directory.as_ref()
    }

    pub fn payload_identity(&self) -> Option<FileIdentity> {
        self.retained.file_identity
    }

    pub fn payload(&self) -> Option<&File> {
        self.retained.file.as_ref()
    }
}

impl std::fmt::Display for ReservationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.cleaned {
            return write!(
                formatter,
                "could not prepare a private stage; its empty reservation was subsequently removed: {}",
                self.cause
            );
        }
        write!(
            formatter,
            "could not prepare a private stage; its reservation was retained: {}; cleanup failed: {}",
            self.cause, self.cleanup_error
        )
    }
}

impl std::error::Error for ReservationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[derive(Debug)]
struct PendingReservation {
    replacement: bool,
    /// How the filesystem keeps permissions, when known in advance; otherwise
    /// read only for a stage that turned out not owner-only.
    permissions: Option<Permissions>,
    protection: Option<Protection>,
    destination: PublishDirectory,
    name: OsString,
    directory: Option<File>,
    identity: Option<FileIdentity>,
    owner: Option<u32>,
    file: Option<File>,
    file_identity: Option<FileIdentity>,
    cleanup_authorized: bool,
}

impl PendingReservation {
    fn prepare(
        &mut self,
        checkpoint: &mut impl FnMut(ReservationStep, &Self) -> io::Result<()>,
    ) -> io::Result<()> {
        checkpoint(ReservationStep::Created, self)?;
        // O_PATH holds identity even when umask removed owner read permission.
        // If acquisition itself fails, return the reservation name explicitly.
        self.directory = Some(open_reservation(&self.destination.directory, &self.name)?);
        let directory = self.directory.as_ref().expect("reservation directory held");
        let metadata = directory.metadata()?;
        self.identity = Some(FileIdentity::of(&metadata));
        self.owner = Some(metadata.uid());
        named_identity(
            &self.destination.directory,
            &self.name,
            FileIdentity::of(&metadata),
            FileType::Directory,
        )?;
        checkpoint(ReservationStep::DirectoryHeld, self)?;
        let metadata = directory.metadata()?;
        let permissions = match self.permissions {
            Some(permissions) => permissions,
            None if metadata.mode() & 0o077 == 0 => Permissions::Kept,
            None => Permissions::of(&self.destination.directory)?,
        };
        let protection = Protection::observed(&metadata, permissions)?;
        self.protection = Some(protection);
        // Opening "." RDONLY proves owner/root read access (zero ACL mask blocks named entries).
        let opened: File = fs::openat(
            directory,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into();
        self.directory = Some(opened);
        let parent = self.destination.directory.metadata()?;
        if !self.replacement {
            protected_parent(&parent, metadata.uid())?;
        }
        self.cleanup_authorized = true;
        checkpoint(ReservationStep::DirectoryOpened, self)?;
        self.file = Some(
            fs::openat(
                self.directory
                    .as_ref()
                    .expect("reservation directory opened"),
                PAYLOAD,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                if self.replacement {
                    Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH
                } else {
                    Mode::RUSR | Mode::WUSR
                },
            )?
            .into(),
        );
        let file_metadata = self
            .file
            .as_ref()
            .expect("reservation payload opened")
            .metadata()?;
        self.file_identity = Some(FileIdentity::of(&file_metadata));
        if metadata.uid() != file_metadata.uid() {
            return Err(changed_stage());
        }
        checkpoint(ReservationStep::PayloadOpened, self)?;
        self.verify_empty()?;
        checkpoint(ReservationStep::Verified, self)
    }

    fn verify_empty(&self) -> io::Result<()> {
        if !self.cleanup_authorized {
            return Err(changed_stage());
        }
        let directory = self.directory.as_ref().ok_or_else(changed_stage)?;
        let metadata = directory.metadata()?;
        let identity = self.identity.ok_or_else(changed_stage)?;
        if FileIdentity::of(&metadata) != identity || Some(metadata.uid()) != self.owner {
            return Err(changed_stage());
        }
        if !self.replacement {
            protected_parent(&self.destination.directory.metadata()?, metadata.uid())?;
        }
        named_identity(
            &self.destination.directory,
            &self.name,
            identity,
            FileType::Directory,
        )?;
        if let Some(file) = &self.file {
            self.protection
                .ok_or_else(changed_stage)?
                .check(&metadata)?;
            let metadata = file.metadata()?;
            let identity = self.file_identity.ok_or_else(changed_stage)?;
            if !metadata.is_file()
                || metadata.len() != 0
                || metadata.nlink() != 1
                || FileIdentity::of(&metadata) != identity
            {
                return Err(changed_stage());
            }
            named_identity(
                directory,
                OsStr::new(PAYLOAD),
                identity,
                FileType::RegularFile,
            )?;
        }
        Ok(())
    }

    fn cleanup_empty(&mut self) -> io::Result<()> {
        self.cleanup_empty_with(|parent, name, flags| {
            fs::unlinkat(parent, name, flags).map_err(Into::into)
        })
    }

    fn cleanup_empty_with(
        &mut self,
        mut remove: impl FnMut(&File, &OsStr, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.cleanup_authorized {
            return Err(changed_stage());
        }
        let directory = self.directory.as_ref().ok_or_else(changed_stage)?;
        let identity = self.identity.ok_or_else(changed_stage)?;
        let metadata = directory.metadata()?;
        if Some(metadata.uid()) != self.owner {
            return Err(changed_stage());
        }
        if !self.replacement {
            protected_parent(&self.destination.directory.metadata()?, metadata.uid())?;
        }
        if !held_removed(directory, identity, FileType::Directory)? {
            named_identity(
                &self.destination.directory,
                &self.name,
                identity,
                FileType::Directory,
            )?;
        }
        if let Some(file) = &self.file {
            let file_identity = self.file_identity.ok_or_else(changed_stage)?;
            // Initialization cleanup never discards nonempty bytes, even if
            // another owner has already unlinked the captured payload.
            if file.metadata()?.len() != 0 {
                return Err(changed_stage());
            }
            if !held_removed(file, file_identity, FileType::RegularFile)? {
                self.verify_empty()?;
                remove(directory, OsStr::new(PAYLOAD), AtFlags::empty())?;
            }
            if !held_removed(file, file_identity, FileType::RegularFile)? {
                return Err(changed_stage());
            }
            self.file = None;
            self.file_identity = None;
        }
        if !held_removed(directory, identity, FileType::Directory)? {
            self.verify_empty()?;
            remove(&self.destination.directory, &self.name, AtFlags::REMOVEDIR)?;
        }
        if !held_removed(directory, identity, FileType::Directory)? {
            return Err(changed_stage());
        }
        Ok(())
    }

    fn failure(mut self, cause: io::Error) -> io::Error {
        match self.cleanup_empty() {
            Ok(()) => cause,
            Err(cleanup_error) => io::Error::new(
                cause.kind(),
                ReservationFailure {
                    cause,
                    cleanup_error,
                    retained: self,
                    cleaned: false,
                },
            ),
        }
    }

    fn into_new_file(self) -> NewFile {
        NewFile {
            replacement: self.replacement,
            protection: self.protection.expect("prepared reservation protection"),
            destination: self.destination,
            stage_directory: self.directory.expect("prepared reservation directory"),
            stage_directory_name: self.name,
            stage_identity: self.identity.expect("prepared reservation identity"),
            owner: self.owner.expect("prepared reservation owner"),
            file: self.file.expect("prepared reservation payload"),
            file_identity: self.file_identity.expect("prepared payload identity"),
            file_present: true,
            directory_present: true,
            published: None,
        }
    }
}

#[cfg(target_os = "linux")]
fn open_reservation(parent: &File, name: &OsStr) -> io::Result<File> {
    Ok(fs::openat(
        parent,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

#[cfg(not(target_os = "linux"))]
fn open_reservation(_parent: &File, _name: &OsStr) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private staging requires Linux",
    ))
}

/// Dropping `NewFile` closes descriptors but deliberately leaves its stage; only `discard` deletes
/// an unpublished payload. Stop and reap external writers before `publish`/`discard` (writers must
/// keep the payload inode and not replace stage entries).
#[derive(Debug)]
pub struct NewFile {
    replacement: bool,
    protection: Protection,
    destination: PublishDirectory,
    stage_directory: File,
    stage_directory_name: OsString,
    stage_identity: FileIdentity,
    owner: u32,
    file: File,
    file_identity: FileIdentity,
    file_present: bool,
    directory_present: bool,
    published: Option<Published>,
}

impl NewFile {
    /// The payload descriptor, for reading, metadata, explicit sync or a
    /// producer that accepts a descriptor. Do not write after publication.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// The held private directory. A pathname-only producer can use its own
    /// descriptor handoff; the original destination pathname is not authority.
    pub fn stage_directory(&self) -> &File {
        &self.stage_directory
    }

    pub fn stage_directory_name(&self) -> &OsStr {
        &self.stage_directory_name
    }

    pub fn staged_name(&self) -> &OsStr {
        OsStr::new(PAYLOAD)
    }

    pub fn stage_identity(&self) -> FileIdentity {
        self.stage_identity
    }

    pub fn file_identity(&self) -> FileIdentity {
        self.file_identity
    }

    /// A successful receipt remains observable after cleanup or a later Stop.
    pub fn published(&self) -> Option<&Published> {
        self.published.as_ref()
    }

    /// Commits via Linux `RENAME_NOREPLACE` (refuses any existing entry including dangling
    /// symlinks; returns `Unsupported` with no fallback). Retains payload on failure for retry, and
    /// leaves the empty stage dir for explicit `discard` so cleanup failure cannot masquerade as
    /// publication failure.
    pub fn publish(&mut self, target_name: impl AsRef<OsStr>) -> io::Result<Published> {
        self.publish_entry(target_name.as_ref(), false)
    }

    pub(crate) fn publish_replacing(&mut self, target_name: &OsStr) -> io::Result<Published> {
        self.publish_entry(target_name, true)
    }

    fn publish_entry(&mut self, target_name: &OsStr, replace: bool) -> io::Result<Published> {
        component(target_name)?;
        self.require_payload()?;
        self.verify_directory()?;
        let metadata = self.verify_payload()?;
        let receipt = Published {
            directory: self.destination.identity,
            target_name: target_name.to_owned(),
            file: self.file_identity,
            bytes: metadata.len(),
        };
        // Allocate the retained receipt before committing, too.
        let retained = receipt.clone();
        if replace {
            fs::renameat(
                &self.stage_directory,
                OsStr::new(PAYLOAD),
                &self.destination.directory,
                target_name,
            )?;
        } else {
            rename_new(
                &self.stage_directory,
                OsStr::new(PAYLOAD),
                &self.destination.directory,
                target_name,
            )?;
        }
        self.file_present = false;
        self.published = Some(retained);
        Ok(receipt)
    }

    /// Removes the unpublished payload and stage dir—or only the empty stage dir after publication,
    /// never touching the target—without recursion, refusing swapped/foreign entries and requiring
    /// held-object link-count evidence. Partial errors are retryable without losing the receipt.
    pub fn discard(&mut self) -> io::Result<()> {
        self.discard_with(|parent, name, flags| {
            fs::unlinkat(parent, name, flags).map_err(Into::into)
        })
    }

    fn discard_with(
        &mut self,
        mut remove: impl FnMut(&File, &OsStr, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.directory_present {
            return Ok(());
        }
        if !held_removed(
            &self.stage_directory,
            self.stage_identity,
            FileType::Directory,
        )? {
            self.verify_directory()?;
        }
        if self.file_present {
            if !held_removed(&self.file, self.file_identity, FileType::RegularFile)? {
                self.verify_payload()?;
                remove(&self.stage_directory, OsStr::new(PAYLOAD), AtFlags::empty())?;
            }
            if !held_removed(&self.file, self.file_identity, FileType::RegularFile)? {
                return Err(changed_stage());
            }
            self.file_present = false;
        }
        if !held_removed(
            &self.stage_directory,
            self.stage_identity,
            FileType::Directory,
        )? {
            self.verify_directory()?;
            remove(
                &self.destination.directory,
                &self.stage_directory_name,
                AtFlags::REMOVEDIR,
            )?;
        }
        if !held_removed(
            &self.stage_directory,
            self.stage_identity,
            FileType::Directory,
        )? {
            return Err(changed_stage());
        }
        self.directory_present = false;
        Ok(())
    }

    fn require_payload(&self) -> io::Result<()> {
        if self.file_present {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the stage was already published or discarded",
            ))
        }
    }

    fn verify_directory(&self) -> io::Result<()> {
        let parent = self.destination.directory.metadata()?;
        let metadata = self.stage_directory.metadata()?;
        // Recheck protection for cleanup too: an identity comparison followed
        // by unlink is safe from other accounts only while they cannot rename
        // this account's directory entry.
        if !self.replacement {
            protected_parent(&parent, self.owner)?;
        }
        self.protection.check(&metadata)?;
        if FileIdentity::of(&metadata) != self.stage_identity || metadata.uid() != self.owner {
            return Err(changed_stage());
        }
        named_identity(
            &self.destination.directory,
            &self.stage_directory_name,
            self.stage_identity,
            FileType::Directory,
        )
    }

    fn verify_payload(&self) -> io::Result<Metadata> {
        let metadata = self.file.metadata()?;
        if !metadata.is_file()
            || FileIdentity::of(&metadata) != self.file_identity
            || metadata.nlink() != 1
        {
            return Err(changed_stage());
        }
        named_identity(
            &self.stage_directory,
            OsStr::new(PAYLOAD),
            self.file_identity,
            FileType::RegularFile,
        )?;
        Ok(metadata)
    }
}

impl Write for NewFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.require_payload()?;
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.require_payload()?;
        self.file.flush()
    }
}

fn component(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes == b"."
        || bytes == b".."
        || bytes.contains(&b'/')
        || bytes.contains(&0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a file name must be one nonempty component without a slash or NUL",
        ));
    }
    Ok(())
}

/// Account-owned code is trusted to preserve the private namespace. A named
/// unlink nevertheless proves nothing about a moved original: retain its FD
/// and ledger until this exact held object positively reports retirement.
fn held_removed(file: &File, expected: FileIdentity, kind: FileType) -> io::Result<bool> {
    let metadata = file.metadata()?;
    if FileIdentity::of(&metadata) != expected || FileType::from_raw_mode(metadata.mode()) != kind {
        return Err(changed_stage());
    }
    Ok(metadata.nlink() == 0)
}

fn protected_parent(metadata: &Metadata, owner: u32) -> io::Result<()> {
    if metadata.mode() & 0o022 != 0
        && (metadata.mode() & 0o1000 == 0 || (metadata.uid() != 0 && metadata.uid() != owner))
    {
        return Err(changed_stage());
    }
    Ok(())
}

fn private_directory(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_dir() || metadata.mode() & 0o077 != 0 {
        return Err(changed_stage());
    }
    Ok(())
}

fn named_identity(
    directory: &File,
    name: &OsStr,
    identity: FileIdentity,
    kind: FileType,
) -> io::Result<()> {
    let stat = fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if stat.st_dev != identity.device
        || stat.st_ino != identity.inode
        || FileType::from_raw_mode(stat.st_mode) != kind
    {
        return Err(changed_stage());
    }
    Ok(())
}

fn shared_drive() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "this drive lets every account on this computer change its files, \
         so nothing is written here where another account could swap it",
    )
}

fn changed_stage() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the private stage's identity or protection changed",
    )
}

fn supported() -> io::Result<()> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "publishing without replacement requires Linux",
        ))
    }
}

/// Rename without replacing an entry at `target`. Directories are held
/// descriptors, or `rustix::fs::CWD` for paths. A kernel or filesystem that
/// cannot rename this way answers [`io::ErrorKind::Unsupported`].
#[cfg(target_os = "linux")]
pub(crate) fn rename_new(
    from: impl std::os::fd::AsFd,
    source: &OsStr,
    to: impl std::os::fd::AsFd,
    target: &OsStr,
) -> io::Result<()> {
    fs::renameat_with(from, source, to, target, fs::RenameFlags::NOREPLACE)
        .map_err(publication_error)
}

#[cfg(target_os = "linux")]
fn publication_error(error: rustix::io::Errno) -> io::Error {
    match error {
        rustix::io::Errno::NOSYS | rustix::io::Errno::INVAL | rustix::io::Errno::OPNOTSUPP => {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("the filesystem or kernel cannot publish without replacement: {error}"),
            )
        }
        error => error.into(),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn rename_new(
    _from: impl std::os::fd::AsFd,
    _source: &OsStr,
    _to: impl std::os::fd::AsFd,
    _target: &OsStr,
) -> io::Result<()> {
    supported()
}

#[cfg(all(test, target_os = "linux"))]
#[path = "publish_new_tests.rs"]
mod tests;

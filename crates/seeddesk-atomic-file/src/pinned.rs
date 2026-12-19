//! Descriptor-authorized replacement for user documents. Existing `Replacing`
//! callers keep their established behavior; these APIs preserve the exact
//! chosen parent and private payload through pathname changes.
use crate::{NewFile, PublishDirectory};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use std::ffi::OsString;
use std::fs::{File, Metadata, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The access policy of an existing file, read from its held descriptor.
/// Raw ACL and label values make consent exact rather than a blanket bypass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessSettings {
    pub owner: u32,
    pub group: u32,
    pub mode: u32,
    pub acl: Option<Vec<u8>>,
    pub security_label: Option<Vec<u8>>,
}

impl AccessSettings {
    fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            owner: metadata.uid(),
            group: metadata.gid(),
            mode: metadata.mode() & 0o7777,
            acl: attribute(file, crate::ACCESS_ACL)?,
            security_label: attribute(file, "security.selinux")?,
        })
    }
}

/// What the person must be told before accepting a changed access policy.
/// Consent to one pair does not authorize a later, different pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessChange {
    pub before: AccessSettings,
    pub after: AccessSettings,
    pub reason: String,
}

impl std::fmt::Display for AccessChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (owner {} → {}, group {} → {}, permissions {:o} → {:o})",
            self.reason,
            self.before.owner,
            self.after.owner,
            self.before.group,
            self.after.group,
            self.before.mode,
            self.after.mode
        )
    }
}

#[derive(Clone, Debug)]
pub struct AccessChangeRequired {
    pub change: AccessChange,
}
impl std::fmt::Display for AccessChangeRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The file's original access settings could not be kept. Saving needs confirmation: {}",
            self.change.reason
        )
    }
}
impl std::error::Error for AccessChangeRequired {}

/// Inspect the typed refusal without interpreting translated error text.
pub fn access_change(error: &io::Error) -> Option<&AccessChange> {
    error
        .get_ref()?
        .downcast_ref::<AccessChangeRequired>()
        .map(|reason| &reason.change)
}

#[derive(Clone, Copy, Debug)]
pub struct DestinationChanged;
impl std::fmt::Display for DestinationChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The file changed while saving. Check the newer file before trying again.")
    }
}
impl std::error::Error for DestinationChanged {}

pub fn destination_changed(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|error| error.is::<DestinationChanged>())
}
fn changed() -> io::Error {
    io::Error::other(DestinationChanged)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Version {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
    fn matches_named(self, directory: &File, name: &std::ffi::OsStr) -> io::Result<bool> {
        let stat = match fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_dev != self.device
            || stat.st_ino != self.inode
        {
            return Ok(false);
        }
        // Reopen only for a metadata observation, never for writing. NOFOLLOW
        // and the held directory keep this check within the same authority.
        let named = open_at(directory, name, OFlags::RDONLY)?;
        Ok(Version::of(&named.metadata()?) == self)
    }
}

fn destination(path: &Path) -> io::Result<(PublishDirectory, OsString)> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an exact file must be absolute",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "choose a file name"))?
        .to_owned();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "choose a file directory"))?;
    Ok((PublishDirectory::open_exact(parent)?, name))
}

fn open_at(directory: &File, name: &std::ffi::OsStr, flags: OFlags) -> io::Result<File> {
    let file: File = fs::openat(
        directory,
        name,
        flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH,
    )?
    .into();
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose a regular file",
        ));
    }
    Ok(file)
}

/// Opened without truncation; verify expected content/version and call `validate` before mutating
/// bytes, then reuse this same descriptor for truncation, write, sync, and receipt. Cannot
/// atomically exclude a non-cooperating concurrent writer.
#[derive(Debug)]
pub struct PinnedFile {
    directory: PublishDirectory,
    name: OsString,
    file: File,
    version: Version,
}
impl PinnedFile {
    pub fn open_exact(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open(path.as_ref(), OFlags::RDWR)
    }
    pub fn create_new(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open(path.as_ref(), OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)
    }
    fn open(path: &Path, flags: OFlags) -> io::Result<Self> {
        let (directory, name) = destination(path)?;
        let file = open_at(directory.file(), &name, flags)?;
        let version = Version::of(&file.metadata()?);
        Ok(Self {
            directory,
            name,
            file,
            version,
        })
    }
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }
    pub fn validate(&self) -> io::Result<()> {
        if Version::of(&self.file.metadata()?) != self.version
            || !self
                .version
                .matches_named(self.directory.file(), &self.name)?
        {
            return Err(changed());
        }
        Ok(())
    }
    pub fn sync_directory(&self) -> io::Result<()> {
        self.directory.file().sync_all()
    }
}

/// Metadata is read from the held payload after publication, never from a
/// destination pathname which could have been replaced by another writer.
#[derive(Debug)]
pub struct ReplacementReceipt {
    pub metadata: Metadata,
    /// The published inode, retained for a caller's stable content validation.
    pub file: File,
}

#[derive(Debug)]
pub struct PinnedReplacing {
    target: PathBuf,
    name: OsString,
    directory: PublishDirectory,
    stage: NewFile,
    original: Option<(File, Version, AccessSettings)>,
    consent: Option<AccessChange>,
}
impl PinnedReplacing {
    /// The path must already be resolved. Every directory component and the
    /// final existing entry refuse links. A private stage is held by descriptor.
    pub fn create_exact(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let (directory, name) = destination(path)?;
        let original = match open_at(directory.file(), &name, OFlags::RDONLY) {
            Ok(file) => {
                let version = Version::of(&file.metadata()?);
                let access = AccessSettings::read(&file)?;
                Some((file, version, access))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let stage = directory.stage_for_replacement()?;
        Ok(Self {
            target: path.to_owned(),
            name,
            directory,
            stage,
            original,
            consent: None,
        })
    }
    pub fn target(&self) -> &Path {
        &self.target
    }
    pub fn file(&self) -> &File {
        self.stage.file()
    }
    /// Use this exact file for the application's expected-version check.
    pub fn original_file(&self) -> Option<&File> {
        self.original.as_ref().map(|(file, _, _)| file)
    }
    pub fn with_access_consent(mut self, consent: AccessChange) -> Self {
        self.consent = Some(consent);
        self
    }
    fn validate_original(&self) -> io::Result<()> {
        match &self.original {
            Some((file, version, _)) => {
                if Version::of(&file.metadata()?) != *version
                    || !version.matches_named(self.directory.file(), &self.name)?
                {
                    return Err(changed());
                }
            }
            None => {
                match fs::statat(self.directory.file(), &self.name, AtFlags::SYMLINK_NOFOLLOW) {
                    Err(rustix::io::Errno::NOENT) => {}
                    Ok(_) => return Err(changed()),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }
    pub fn commit_synced(self) -> io::Result<ReplacementReceipt> {
        self.commit(true)
    }
    pub fn commit_new_synced(self) -> io::Result<ReplacementReceipt> {
        self.commit(false)
    }
    fn commit(mut self, replace: bool) -> io::Result<ReplacementReceipt> {
        if replace {
            if let Some((_, _, wanted)) = &self.original {
                preserve_access(
                    self.stage.file(),
                    wanted,
                    self.consent.as_ref(),
                    |file, owner, group| std::os::unix::fs::fchown(file, Some(owner), Some(group)),
                )?;
            }
        }
        crate::sync_file(self.stage.file(), &self.target)?;
        if replace {
            self.validate_original()?;
            self.stage.publish_replacing(&self.name)?;
        } else {
            self.stage.publish(&self.name)?;
        }
        // Sync source removal and destination publication by held descriptor.
        // A sync failure remains an error even after bytes were published.
        sync_directory(self.stage.stage_directory(), &self.target)?;
        sync_directory(self.directory.file(), &self.target)?;
        let metadata = self.stage.file().metadata()?;
        let file = self.stage.file().try_clone()?;
        // Empty-stage cleanup never changes a successful publication receipt.
        let _ = self.stage.discard();
        Ok(ReplacementReceipt { metadata, file })
    }
}
impl Write for PinnedReplacing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stage.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stage.flush()
    }
}
impl Drop for PinnedReplacing {
    fn drop(&mut self) {
        let _ = self.stage.discard();
    }
}

fn sync_directory(directory: &File, diagnostic_path: &Path) -> io::Result<()> {
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = diagnostic_path;
    #[cfg(any(test, feature = "test-support"))]
    crate::test_support::before_sync(crate::test_support::SyncKind::Directory, diagnostic_path)?;
    directory.sync_all()
}

fn attribute(file: &File, name: &str) -> io::Result<Option<Vec<u8>>> {
    let size = match fs::fgetxattr_query(file, name) {
        Ok(size) => size,
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(io::Error::other)?;
    bytes.resize(size, 0);
    let count = fs::fgetxattr(file, name, &mut bytes)?;
    bytes.truncate(count);
    Ok(Some(bytes))
}

fn preserve_access(
    file: &File,
    wanted: &AccessSettings,
    consent: Option<&AccessChange>,
    set_owner: impl FnOnce(&File, u32, u32) -> io::Result<()>,
) -> io::Result<()> {
    let mut failures = Vec::new();
    let before = file.metadata()?;
    if (before.uid(), before.gid()) != (wanted.owner, wanted.group) {
        if let Err(error) = set_owner(file, wanted.owner, wanted.group) {
            failures.push(format!("owner or group: {error}"));
        }
    }
    if let Err(error) = crate::apply_access_acl(file, wanted.acl.clone(), wanted.mode) {
        failures.push(format!("access list: {error}"));
    }
    if let Err(error) = file.set_permissions(Permissions::from_mode(wanted.mode)) {
        failures.push(format!("permissions: {error}"));
    }
    if attribute(file, "security.selinux")? != wanted.security_label {
        let applied = match &wanted.security_label {
            Some(label) => fs::fsetxattr(file, "security.selinux", label, fs::XattrFlags::empty()),
            None => match fs::fremovexattr(file, "security.selinux") {
                Ok(()) | Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => Ok(()),
                Err(error) => Err(error),
            },
        };
        if let Err(error) = applied {
            failures.push(format!("security label: {error}"));
        }
    }
    let after = AccessSettings::read(file)?;
    if *wanted == after {
        return Ok(());
    }
    if consent.is_some_and(|consent| consent.before == *wanted && consent.after == after) {
        return Ok(());
    }
    if failures.is_empty() {
        failures.push("the resulting access settings differ".into());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        AccessChangeRequired {
            change: AccessChange {
                before: wanted.clone(),
                after,
                reason: failures.join("; "),
            },
        },
    ))
}

#[cfg(test)]
#[path = "pinned_tests.rs"]
mod tests;

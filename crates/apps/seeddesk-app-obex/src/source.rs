//! Acquire each outgoing source once from Settings' held selection under a helper-owned alias with
//! the approved remote basename so obexd opens that inode.
//! This pins the inode, not its bytes against concurrent modification by another writer.

use rustix::fs::{AtFlags, Mode, OFlags};
use seeddesk_atomic_file::FileIdentity;
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use seeddesk_app_services::file_question::{SelectionKind, SelectionReceipt};
use seeddesk_app_services::obex_protocol::{valid_file_name, SourceId};
use serde::{Deserialize, Serialize};

/// Local alias resolution does not prove provider traversal; native admission only observes the
/// process/account/namespace boundary and never grants access.
/// The provider's own file open may still refuse the send.
pub(super) const SEND_UNAVAILABLE: &str =
    "The Bluetooth service may refuse access to the selected file.";
pub(super) const RECEIVE_UNAVAILABLE: &str =
    "The Bluetooth service may refuse incoming-file admission.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Admission {
    pub selection: SelectionReceipt,
    pub descriptor: i32,
    pub display_name: String,
}

/// Anchored at startup from the kernel parent (never command metadata); a numeric FD label is valid
/// only while Settings retains the selected File through its acquisition receipt, with the owned
/// child chain holding custody.
/// Native admission checks the execution/namespace boundary separately; neither an observed label
/// nor a local alias open substitutes for the provider's per-operation open.
pub(super) struct ParentDescriptors {
    directory: File,
    runtime: Arc<File>,
    uid: u32,
}

impl ParentDescriptors {
    pub(super) fn open() -> Result<Self, String> {
        let parent = actual_parent()?;
        let flags = rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC;
        let process: File =
            rustix::fs::open(format!("/proc/{parent}"), flags, rustix::fs::Mode::empty())
                .map_err(|error| format!("The Settings parent could not be anchored: {error}"))?
                .into();
        require_procfs(&process)?;
        // The parent and this helper must be the same installed executable.
        // Read the held proc directory; do not re-resolve a caller PID/path.
        let executable: File = rustix::fs::openat(
            &process,
            "exe",
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| format!("The Settings parent executable could not be checked: {error}"))?
        .into();
        let expected = fs::metadata("/proc/self/exe").map_err(|error| error.to_string())?;
        let actual = executable.metadata().map_err(|error| error.to_string())?;
        if actual.dev() != expected.dev() || actual.ino() != expected.ino() {
            return Err("The selected-file helper has no matching Settings parent.".into());
        }
        let directory: File = rustix::fs::openat(&process, "fd", flags, rustix::fs::Mode::empty())
            .map_err(|error| format!("The Settings descriptors could not be anchored: {error}"))?
            .into();
        require_procfs(&directory)?;
        if actual_parent()? != parent {
            return Err("The Settings parent ended during descriptor admission.".into());
        }
        let uid = account_uid()?;
        let runtime: File = rustix::fs::open(format!("/run/user/{uid}"), flags, Mode::empty())
            .map_err(|error| error.to_string())?
            .into();
        let metadata = runtime.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err("The account's private runtime directory is unavailable.".into());
        }
        Ok(Self {
            directory,
            runtime: Arc::new(runtime),
            uid,
        })
    }

    // Controlled filesystem fixtures acquire their own process's actual held
    // source descriptor. This does not replace the runtime parent proof.
    #[cfg(test)]
    pub(super) fn from_current_test_process(runtime: File) -> Result<Self, String> {
        let directory = File::open("/proc/self/fd").map_err(|error| error.to_string())?;
        require_procfs(&directory)?;
        let uid = runtime.metadata().map_err(|error| error.to_string())?.uid();
        Ok(Self {
            directory,
            runtime: Arc::new(runtime),
            uid,
        })
    }

    /// Duplicate only a retained parent slot. The caller must compare the held
    /// result with the actual shared chooser receipt before acknowledging it.
    /// This operation never examines or opens the original selected pathname.
    pub(super) fn duplicate(&self, descriptor: i32) -> Result<File, String> {
        if descriptor < 0 {
            return Err("The selected descriptor label is invalid.".into());
        }
        rustix::fs::openat(
            &self.directory,
            descriptor.to_string(),
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map(File::from)
        .map_err(|error| format!("The retained selected descriptor could not be acquired: {error}"))
    }

    /// Shared by real sends and the explicit, non-transfer file-access check.
    /// The chosen pathname is descriptive only, including after replacement.
    pub(super) fn acquire(&self, admission: &Admission) -> Result<File, String> {
        if !valid_file_name(&admission.display_name)
            || admission.selection.kind() != SelectionKind::File
            || !admission.selection.path().is_absolute()
        {
            return Err("Choose a regular file with a valid display name.".into());
        }
        let file = self.duplicate(admission.descriptor)?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        validate_identity(
            admission,
            metadata.dev(),
            metadata.ino(),
            metadata.is_file(),
        )?;
        Ok(file)
    }
}

fn require_procfs(file: &File) -> Result<(), String> {
    let kind = rustix::fs::fstatfs(file)
        .map_err(|error| error.to_string())?
        .f_type;
    if kind != rustix::fs::PROC_SUPER_MAGIC {
        return Err("The selected-file descriptor anchor is not on procfs.".into());
    }
    Ok(())
}

pub(super) fn actual_parent() -> Result<u32, String> {
    fs::read_to_string("/proc/self/status")
        .map_err(|error| error.to_string())?
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|parent| *parent > 1)
        .ok_or_else(|| "The selected-file helper has no live Settings parent.".into())
}

pub(super) struct Lease {
    identity: SourceId,
    file: Option<File>,
    alias: PathBuf,
    runtime: Option<Arc<File>>,
    directory: Option<File>,
    link: Option<File>,
    link_identity: Option<FileIdentity>,
    directory_name: String,
    directory_identity: Option<FileIdentity>,
    target: String,
    cleanup_retired: bool,
    creation: AliasCreation,
    admission_error: Option<String>,
    stamp: Stamp,
}

// Missing a held link is not evidence that creation never succeeded.
#[derive(Clone, Copy)]
enum AliasCreation {
    NeverCreated,
    Unconfirmed,
    Created,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    pub(super) fn verify(self, current: Self) -> Result<(), String> {
        if self != current {
            return Err("The source file changed while sending. The device may have partial or changed data.".into());
        }
        Ok(())
    }
}

/// D-Bus EXTERNAL in the shared client uses the real uid. Refuse a credential
/// mismatch rather than accidentally authenticating a different account.
pub(super) fn account_uid() -> Result<u32, String> {
    let real = seeddesk_app_services::dbus::current_uid().map_err(|e| e.to_string())?;
    let status = fs::read_to_string("/proc/self/status").map_err(|e| e.to_string())?;
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|uid| uid.parse::<u32>().ok())
        .ok_or("This process has no readable effective account identity.")?;
    if effective != real {
        return Err("The file helper must run as the current account.".into());
    }
    Ok(effective)
}

impl Lease {
    pub(super) fn admit(
        parent: &ParentDescriptors,
        admission: Admission,
        lease: u64,
    ) -> Result<Self, String> {
        Self::admit_using(parent, admission, lease, &mut |target, directory, name| {
            rustix::fs::symlinkat(target, directory, name).map_err(|error| error.to_string())
        })
    }

    fn admit_using(
        parent: &ParentDescriptors,
        admission: Admission,
        lease: u64,
        create: &mut impl FnMut(&str, &File, &str) -> Result<(), String>,
    ) -> Result<Self, String> {
        if lease == 0
            || !valid_file_name(&admission.display_name)
            || admission.selection.kind() != SelectionKind::File
            || !admission.selection.path().is_absolute()
        {
            return Err("Choose a regular file with a valid display name.".into());
        }
        // Settings holds its actual SelectedFiles entry until the exact
        // Admitted receipt. Only its anchored descriptor is duplicated here;
        // the original pathname is never reopened, including after rename.
        let file = parent.acquire(&admission)?;
        let metadata = file
            .metadata()
            .map_err(|e| format!("The selected file could not be checked: {e}"))?;
        let uid = parent.uid;
        // One actual account-runtime descriptor is shared by every lease.
        // Arc cloning retains custody without duplicating a kernel FD.
        let runtime = Arc::clone(&parent.runtime);
        let mut attempt = 0_u64;
        let directory_name = loop {
            let candidate = format!("seeddesk-obex-{}-{lease}-{attempt}", std::process::id());
            match rustix::fs::mkdirat(&runtime, candidate.as_str(), Mode::from_raw_mode(0o700)) {
                Ok(()) => break candidate,
                Err(rustix::io::Errno::EXIST) => {
                    attempt = attempt
                        .checked_add(1)
                        .ok_or("No private file alias is available.")?;
                }
                Err(error) => {
                    return Err(format!(
                        "A private file alias could not be created: {error}"
                    ))
                }
            }
        };
        // From the first successful mkdir onward, every fallible operation is
        // recorded in a returned lease. A missing identity is an explicit
        // unresolved ledger, never permission to unlink a replacement entry.
        let target = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
        let mut result = Self {
            identity: SourceId {
                lease,
                device: metadata.dev(),
                inode: metadata.ino(),
                display_name: admission.display_name,
                size: Some(metadata.len()),
            },
            file: Some(file),
            alias: PathBuf::new(),
            runtime: Some(runtime),
            directory: None,
            link: None,
            link_identity: None,
            directory_name,
            directory_identity: None,
            target,
            cleanup_retired: false,
            creation: AliasCreation::NeverCreated,
            admission_error: None,
            stamp: Stamp::of(&metadata),
        };
        if let Err(error) = result.prepare_alias(uid, create) {
            result.admission_error = Some(error);
        }
        Ok(result)
    }

    fn prepare_alias(
        &mut self,
        uid: u32,
        create: &mut impl FnMut(&str, &File, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or("The alias parent was released.")?;
        let entry = rustix::fs::statat(
            runtime,
            self.directory_name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(|error| error.to_string())?;
        let expected = FileIdentity {
            device: entry.st_dev,
            inode: entry.st_ino,
        };
        self.directory_identity = Some(expected);
        let directory: File = rustix::fs::openat(
            runtime,
            self.directory_name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| error.to_string())?
        .into();
        let metadata = directory.metadata().map_err(|error| error.to_string())?;
        let actual = FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        self.directory = Some(directory);
        alias_entry_matches(expected, Some(actual))?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err("The private alias directory changed ownership or permissions.".into());
        }
        let directory = self.directory.as_ref().expect("held alias directory");
        self.alias = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            directory.as_raw_fd()
        ))
        .join(&self.identity.display_name);
        self.creation = AliasCreation::Unconfirmed;
        match create(
            self.target.as_str(),
            directory,
            self.identity.display_name.as_str(),
        ) {
            Ok(()) => self.creation = AliasCreation::Created,
            Err(error) => {
                self.creation = AliasCreation::NeverCreated;
                return Err(error);
            }
        }
        // Commit success before any fallible identity/open observation. Later
        // missing descriptors must never be recategorized as never-created.
        self.link_identity = alias_entry(directory, &self.identity.display_name)?;
        let link: File = rustix::fs::openat(
            directory,
            self.identity.display_name.as_str(),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| error.to_string())?
        .into();
        self.link = Some(link);
        self.verify_alias()
    }

    fn verify_alias(&self) -> Result<(), String> {
        let directory = self
            .directory
            .as_ref()
            .ok_or("The alias directory is not held.")?;
        let link = self
            .link
            .as_ref()
            .ok_or("The source alias identity is unconfirmed.")?;
        let metadata = link.metadata().map_err(|error| error.to_string())?;
        if !metadata.file_type().is_symlink() {
            return Err("The private source alias was replaced.".into());
        }
        let expected = self
            .link_identity
            .ok_or("The source alias identity is unconfirmed.")?;
        alias_entry_matches(
            expected,
            Some(FileIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            }),
        )?;
        alias_entry_matches(
            expected,
            alias_entry(directory, &self.identity.display_name)?,
        )?;
        let target =
            rustix::fs::readlinkat(directory, self.identity.display_name.as_str(), Vec::new())
                .map_err(|error| error.to_string())?;
        if target.as_bytes() != self.target.as_bytes() {
            return Err("The private source alias changed its held-file target.".into());
        }
        Ok(())
    }

    pub(super) fn identity(&self) -> &SourceId {
        &self.identity
    }

    pub(super) fn provider_path(&self) -> &Path {
        &self.alias
    }

    pub(super) fn admission_error(&self) -> Option<&str> {
        self.admission_error.as_deref()
    }

    pub(super) fn verify_unchanged(&self) -> Result<(), String> {
        self.verify_alias()?;
        let metadata = self
            .file
            .as_ref()
            .ok_or("The selected source was released too soon.")?
            .metadata()
            .map_err(|e| format!("The source file could not be checked after sending: {e}"))?;
        if !metadata.is_file() {
            return Err("The outgoing source is no longer a regular file.".into());
        }
        self.stamp.verify(Stamp::of(&metadata))
    }

    /// Call only after the provider session settles and its bus connection ends; named prechecks do
    /// not guard against hostile same-UID mutation, so only zero link counts on the exact held
    /// objects prove retirement.
    /// Any failure retains all source and alias capabilities.
    pub(super) fn cleanup(&mut self) -> Result<(), String> {
        self.cleanup_using(&mut |parent, name, directory| {
            let flags = if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            };
            rustix::fs::unlinkat(parent, name, flags)
                .map_err(|error| format!("The private alias entry could not be removed: {error}"))
        })
    }

    fn cleanup_using(
        &mut self,
        unlink: &mut impl FnMut(&File, &str, bool) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.cleanup_retired {
            return Ok(());
        }
        let directory = self
            .directory
            .as_ref()
            .ok_or("The exact source alias directory is not held; cleanup remains unresolved.")?;
        let directory_identity = self.directory_identity.ok_or(
            "The source alias directory identity is unconfirmed; cleanup remains unresolved.",
        )?;
        let runtime = self
            .runtime
            .as_ref()
            .ok_or("The private alias parent is not held; cleanup remains unresolved.")?;
        let directory_metadata = held_alias_metadata(directory, directory_identity, true)?;
        if directory_metadata.nlink() != 0 {
            alias_entry_matches(
                directory_identity,
                alias_entry(runtime, &self.directory_name)?,
            )?;
        }
        match self.creation {
            AliasCreation::NeverCreated => {
                // The failed syscall or absence of an attempt proves OUR leaf
                // was not created. An unexpected leaf is not ours to remove.
                if self.link.is_some()
                    || self.link_identity.is_some()
                    || alias_entry(directory, &self.identity.display_name)?.is_some()
                {
                    return Err("An unexpected alias leaf remains after a never-created attempt; cleanup is unresolved.".into());
                }
            }
            AliasCreation::Unconfirmed => {
                return Err(
                    "The alias creation result is unconfirmed; cleanup remains unresolved.".into(),
                )
            }
            AliasCreation::Created => {
                let link = self
                    .link
                    .as_ref()
                    .ok_or("The created source alias is not held; cleanup remains unresolved.")?;
                let link_identity = self.link_identity.ok_or(
                    "The created source alias identity is unconfirmed; cleanup remains unresolved.",
                )?;
                if held_alias_metadata(link, link_identity, false)?.nlink() != 0 {
                    // A missing basename cannot retire a moved created link.
                    self.verify_alias()?;
                    unlink(directory, &self.identity.display_name, false)?;
                }
                held_alias_retired(link, link_identity, false)?;
            }
        }
        if directory_metadata.nlink() != 0 {
            alias_entry_matches(
                directory_identity,
                alias_entry(runtime, &self.directory_name)?,
            )?;
            unlink(runtime, &self.directory_name, true)?;
        }
        held_alias_retired(directory, directory_identity, true)?;
        self.cleanup_retired = true;
        self.link.take();
        self.directory.take();
        self.runtime.take();
        self.file.take();
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn admit_with_creation_for_test(
        parent: &ParentDescriptors,
        admission: Admission,
        lease: u64,
        mut create: impl FnMut(&str, &File, &str) -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::admit_using(parent, admission, lease, &mut create)
    }

    // Inject only the named filesystem operation; the same production prechecks
    // and post-operation held-object proofs still decide every result.
    #[cfg(test)]
    pub(super) fn cleanup_with_unlink_for_test(
        &mut self,
        mut unlink: impl FnMut(&File, &str, bool) -> Result<(), String>,
    ) -> Result<(), String> {
        self.cleanup_using(&mut unlink)
    }

    #[cfg(test)]
    pub(super) fn held_for_test(&self) -> [Option<&File>; 4] {
        [
            self.file.as_ref(),
            self.link.as_ref(),
            self.directory.as_ref(),
            self.runtime.as_deref(),
        ]
    }
}

// These proofs inspect retained original objects. A successful named deletion
// is never itself evidence that the original inode was retired.
fn held_alias_metadata(
    file: &File,
    expected: FileIdentity,
    directory: bool,
) -> Result<fs::Metadata, String> {
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    let actual = FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    };
    let correct_type = if directory {
        metadata.is_dir()
    } else {
        metadata.file_type().is_symlink()
    };
    if actual != expected || !correct_type {
        return Err(
            "The exact held alias identity or type is unconfirmed; cleanup remains unresolved."
                .into(),
        );
    }
    Ok(metadata)
}
fn held_alias_retired(file: &File, expected: FileIdentity, directory: bool) -> Result<(), String> {
    if held_alias_metadata(file, expected, directory)?.nlink() != 0 {
        let object = if directory { "directory" } else { "symlink" };
        return Err(format!("The held source alias {object} is still linked; cleanup remains unresolved and all source custody remains held."));
    }
    Ok(())
}

pub(super) fn validate_identity(
    admission: &Admission,
    device: u64,
    inode: u64,
    regular: bool,
) -> Result<(), String> {
    if !regular || admission.selection.kind() != SelectionKind::File {
        return Err("The selected source is not a regular file.".into());
    }
    if device != admission.selection.device() || inode != admission.selection.inode() {
        return Err("The selected file changed before sending. Choose it again.".into());
    }
    Ok(())
}

fn alias_entry(directory: &File, name: &str) -> Result<Option<FileIdentity>, String> {
    match rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(metadata) => Ok(Some(FileIdentity {
            device: metadata.st_dev,
            inode: metadata.st_ino,
        })),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn alias_entry_matches(
    expected: FileIdentity,
    observed: Option<FileIdentity>,
) -> Result<(), String> {
    if observed != Some(expected) {
        return Err(
            "The private alias entry moved or was replaced; cleanup remains retained.".into(),
        );
    }
    Ok(())
}

//! Shared Trash writer; native presentation and admission remain with its caller.
//! Integration is unfinished until both native wrappers and the portal call this implementation and
//! the old commons storage loop is removed.
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{mkdirat, openat, renameat_with, unlinkat, AtFlags, Mode, OFlags, RenameFlags};

use crate::entry::{CheckedEntry, FileIdentity};
use crate::metadata;
use crate::mounts::{normalized_absolute, MountTable};
use crate::trash::{
    Admission, Context, Error, HeldLocation, ObservedPayload, Operation, Outcome, PayloadEvidence,
    Receipt, TransferObserver, TransferPhase,
};

/// These bounds cover different work; none is a worker/session quota.
pub const MAX_STORES: usize = 2;
pub const MAX_RESERVATIONS: usize = 10_000;
pub const MAX_METADATA_IO_STEPS: usize = 100_128;
pub const MAX_DIRECTORY_COMPONENTS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    pub root: PathBuf,
    pub base: PathBuf,
    pub home: bool,
}
impl Store {
    pub fn home(context: &Context) -> Self {
        Self {
            root: context.data_home().join("Trash"),
            base: context.data_home().to_owned(),
            home: true,
        }
    }
    fn validate_layout(&self) -> Result<(), Error> {
        if !normalized_absolute(&self.root)
            || !normalized_absolute(&self.base)
            || !self.root.starts_with(&self.base)
            || self.root == self.base
        {
            return Err(Error::UnsafeLocation);
        }
        Ok(())
    }
    fn validate(&self, original: &Path) -> Result<(), Error> {
        self.validate_layout()?;
        if original.starts_with(&self.root) || self.root.starts_with(original) {
            return Err(Error::UnsafeLocation);
        }
        Ok(())
    }
}

/// A native source supplies its existing proof and held raw name. Construction
/// verifies both observations; an FD alone never authorizes a mutable dentry.
/// This observation still cannot close Linux's subsequent rename gap.
#[derive(Debug)]
pub struct Source {
    location: HeldLocation,
    file: File,
    identity: FileIdentity,
}
impl Source {
    pub fn new(location: HeldLocation, file: File, identity: FileIdentity) -> Result<Self, Error> {
        Self::from_parts(location, file, identity, Admission::Native)
    }
    fn from_parts(
        location: HeldLocation,
        file: File,
        identity: FileIdentity,
        admission: Admission,
    ) -> Result<Self, Error> {
        let source = Self {
            location,
            file,
            identity,
        };
        source.verify(&admission.read_table()?, admission)?;
        Ok(source)
    }
    pub fn checked(entry: &CheckedEntry) -> Result<Self, Error> {
        Self::from_parts(
            HeldLocation::new(
                entry
                    .parent()
                    .try_clone()
                    .map_err(|e| Error::io(Operation::OpenParent, e))?,
                entry.basename().to_owned(),
                entry.logical_path().to_owned(),
            )?,
            entry
                .file()
                .try_clone()
                .map_err(|e| Error::io(Operation::OpenParent, e))?,
            entry.identity(),
            Admission::Checked,
        )
    }
    #[must_use]
    pub fn location(&self) -> &HeldLocation {
        &self.location
    }
    #[must_use]
    pub fn identity(&self) -> FileIdentity {
        self.identity
    }
    fn verify(&self, mounts: &MountTable, admission: Admission) -> Result<(), Error> {
        let parent_mount = self.location.admit_with(mounts, admission)?;
        if mounts
            .mount_for(
                self.location
                    .logical_path()
                    .parent()
                    .ok_or(Error::UnsafeLocation)?,
            )
            .map_err(Error::Mount)?
            .id
            != parent_mount
            || mounts
                .mount_for(self.location.logical_path())
                .map_err(Error::Mount)?
                .id
                != self.identity.mount_id
        {
            return Err(Error::CrossMount);
        }
        if self.location.observe_with(admission)?
            != crate::trash::LocationObservation::Named(self.location.logical_path().to_owned())
        {
            return Err(Error::ParentChanged);
        }
        admit_file(&self.file, mounts, admission)?;
        let pinned = FileIdentity::read_fd(&self.file)
            .map_err(|e| Error::io(Operation::InspectParent, e))?;
        let named = ObservedPayload::at_with(&self.location, mounts, admission)?;
        if pinned != self.identity || named.identity() != self.identity {
            return Err(Error::PayloadChanged);
        }
        Ok(())
    }
}

/// The native caller supplies its existing directory policy. `parent` is held
/// throughout child creation/open. None resolves a logical root; false returns
/// None only for a missing directory, never for an unsupported one.
pub trait Directories {
    fn open(
        &mut self,
        logical: &Path,
        parent: Option<&File>,
        create: bool,
    ) -> Result<Option<File>, Error>;
}
impl<F> Directories for F
where
    F: FnMut(&Path, Option<&File>, bool) -> Result<Option<File>, Error>,
{
    fn open(
        &mut self,
        path: &Path,
        parent: Option<&File>,
        create: bool,
    ) -> Result<Option<File>, Error> {
        self(path, parent, create)
    }
}

/// Checked directory creation classifies every logical component and actual
/// descriptor mount before getattr. The only creation is beneath a held parent.
pub struct CheckedDirectories;
impl Directories for CheckedDirectories {
    fn open(
        &mut self,
        logical: &Path,
        parent: Option<&File>,
        create: bool,
    ) -> Result<Option<File>, Error> {
        if logical.components().count() > MAX_DIRECTORY_COMPONENTS {
            return Err(Error::Limit);
        }
        let mounts = MountTable::read_current().map_err(Error::Mount)?;
        let selected = mounts.mount_for(logical).map_err(Error::Mount)?;
        if !selected.supports_local_files() || (create && !selected.supports_checked_trash()) {
            return Err(Error::UnsafeLocation);
        }
        if !create {
            return match crate::entry::open_checked_directory(logical, &mounts) {
                Ok(file) => Ok(Some(file)),
                Err(crate::entry::EntryError::Io(error))
                    if error.kind() == io::ErrorKind::NotFound =>
                {
                    Ok(None)
                }
                Err(error) => Err(Error::Entry(error)),
            };
        }
        if parent.is_none() {
            if let Some(existing) = self.open(logical, None, false)? {
                return Ok(Some(existing));
            }
        }
        let parent_path = logical.parent().ok_or(Error::UnsafeLocation)?;
        let owned;
        let parent = match parent {
            Some(parent) => parent,
            None => {
                // Bounded by the maximum supported Linux pathname, not by entries.
                if logical.as_os_str().len() > 4096 {
                    return Err(Error::Limit);
                }
                owned = self
                    .open(parent_path, None, true)?
                    .ok_or(Error::UnsafeLocation)?;
                &owned
            }
        };
        let parent_location = HeldLocation::new(
            parent
                .try_clone()
                .map_err(|e| Error::io(Operation::OpenParent, e))?,
            logical.file_name().ok_or(Error::UnsafeLocation)?.to_owned(),
            logical.to_owned(),
        )?;
        let parent_identity = parent_location.verify_parent(&mounts)?;
        if parent_identity.mount_id != selected.id {
            return Err(Error::CrossMount);
        }
        let name = logical.file_name().ok_or(Error::UnsafeLocation)?;
        match mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
            Ok(()) => parent
                .sync_all()
                .map_err(|e| Error::io(Operation::SyncDirectories, e))?,
            Err(error) if error == rustix::io::Errno::EXIST => (),
            Err(error) => return Err(Error::io(Operation::OpenParent, error)),
        }
        let file: File = rustix::fs::openat2(
            parent,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            rustix::fs::ResolveFlags::BENEATH
                | rustix::fs::ResolveFlags::NO_XDEV
                | rustix::fs::ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|e| Error::io(Operation::OpenParent, e))?
        .into();
        // O_PATH and fdinfo don't invoke an unadmitted candidate's backend.
        if admit_file(&file, &mounts, Admission::Checked)? != selected.id {
            return Err(Error::CrossMount);
        }
        let file: File = openat(
            &file,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| Error::io(Operation::OpenParent, e))?
        .into();
        Ok(Some(file))
    }
}

pub(crate) fn admit_file(
    file: &File,
    mounts: &MountTable,
    admission: Admission,
) -> Result<u64, Error> {
    let id = crate::entry::descriptor_mount_id(file)
        .map_err(|e| Error::io(Operation::InspectParent, e))?;
    let mount = mounts
        .mounts()
        .iter()
        .find(|m| m.id == id)
        .ok_or(Error::RecoveryUnavailable)?;
    if !admission.allows(mount) {
        return Err(Error::RecoveryUnavailable);
    }
    Ok(id)
}

/// Choose one home layout or at most two volume layouts using held evidence.
/// Native callers may retain their existing selection and supply those Stores.
pub fn checked_stores(
    entry: &CheckedEntry,
    context: &Context,
    dirs: &mut dyn Directories,
) -> Result<Vec<Store>, Error> {
    let mounts = MountTable::read_current().map_err(Error::Mount)?;
    entry.revalidate(&mounts).map_err(Error::Entry)?;
    let source = mounts
        .select_checked(entry.logical_path(), entry.identity().mount_id)
        .map_err(Error::Mount)?;
    let home = Store::home(context);
    let mut candidate = home.base.as_path();
    loop {
        if let Some(file) = dirs.open(candidate, None, false)? {
            let id = admit_file(&file, &mounts, Admission::Checked)?;
            let identity =
                FileIdentity::read_fd(&file).map_err(|e| Error::io(Operation::InspectParent, e))?;
            if id == source.id
                && identity.mount_id == source.id
                && identity.device == entry.identity().device
            {
                return Ok(vec![home]);
            }
            break;
        }
        candidate = candidate.parent().ok_or(Error::UnsafeLocation)?;
    }
    let mut stores = Vec::new();
    let shared = source.mount_point.join(".Trash");
    if let Some(file) = dirs.open(&shared, None, false)? {
        admit_file(&file, &mounts, Admission::Checked)?;
        if file
            .metadata()
            .map_err(|e| Error::io(Operation::InspectParent, e))?
            .mode()
            & 0o1000
            != 0
        {
            stores.push(Store {
                root: shared.join(context.uid().to_string()),
                base: source.mount_point.clone(),
                home: false,
            });
        }
    }
    stores.push(Store {
        root: source.mount_point.join(format!(".Trash-{}", context.uid())),
        base: source.mount_point.clone(),
        home: false,
    });
    Ok(stores)
}

/// Shared owned root/files/info handles. Native listing, restore and purge can
/// use these same checks without creating anything or requiring directory sync.
#[derive(Debug)]
pub struct OpenStore {
    store: Store,
    uid: u32,
    root: File,
    files: File,
    info: File,
}
impl OpenStore {
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }
    #[must_use]
    pub fn root(&self) -> &File {
        &self.root
    }
    #[must_use]
    pub fn files(&self) -> &File {
        &self.files
    }
    #[must_use]
    pub fn info(&self) -> &File {
        &self.info
    }
    #[must_use]
    pub fn into_parts(self) -> (File, File, File) {
        (self.root, self.files, self.info)
    }
}
fn required_directory(file: Option<File>) -> Result<File, Error> {
    file.ok_or_else(|| {
        Error::io(
            Operation::OpenParent,
            io::Error::from_raw_os_error(libc::ENOENT),
        )
    })
}
fn private_directory(
    logical: &Path,
    parent: Option<&File>,
    create: bool,
    uid: u32,
    dirs: &mut dyn Directories,
    admission: Admission,
) -> Result<File, Error> {
    let file = required_directory(dirs.open(logical, parent, create)?)?;
    admit_file(&file, &admission.read_table()?, admission)?;
    let metadata = file
        .metadata()
        .map_err(|e| Error::io(Operation::InspectParent, e))?;
    if !metadata.is_dir() {
        return Err(Error::UnsafeLocation);
    }
    if metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
        return Err(Error::PrivateDirectoryPermissions);
    }
    Ok(file)
}
/// Opens one layout via the caller's directory/admission policy while enforcing private
/// ownership/mode and shared sticky checks.
/// Preserves NotFound on missing dirs for native listing probes, and with create=false performs no
/// mkdir or sync and needs no write access.
pub fn open_store(
    store: &Store,
    context: &Context,
    dirs: &mut dyn Directories,
    admission: Admission,
    create: bool,
) -> Result<OpenStore, Error> {
    open_with_uid(store, context.uid(), dirs, admission, create)
}
fn open_with_uid(
    store: &Store,
    uid: u32,
    dirs: &mut dyn Directories,
    admission: Admission,
    create: bool,
) -> Result<OpenStore, Error> {
    store.validate_layout()?;
    let shared = if !store.home && store.root.parent() == Some(store.base.join(".Trash").as_path())
    {
        let file = required_directory(dirs.open(
            store.root.parent().ok_or(Error::UnsafeLocation)?,
            None,
            false,
        )?)?;
        admit_file(&file, &admission.read_table()?, admission)?;
        let metadata = file
            .metadata()
            .map_err(|e| Error::io(Operation::InspectParent, e))?;
        if !metadata.is_dir() || metadata.mode() & 0o1000 == 0 {
            return Err(Error::UnsafeLocation);
        }
        Some(file)
    } else {
        None
    };
    let root_parent = if create && shared.is_none() {
        Some(required_directory(dirs.open(
            store.root.parent().ok_or(Error::UnsafeLocation)?,
            None,
            true,
        )?)?)
    } else {
        None
    };
    let root = private_directory(&store.root, shared.as_ref(), create, uid, dirs, admission)?;
    let files = private_directory(
        &store.root.join("files"),
        Some(&root),
        create,
        uid,
        dirs,
        admission,
    )?;
    let info = private_directory(
        &store.root.join("info"),
        Some(&root),
        create,
        uid,
        dirs,
        admission,
    )?;
    if create {
        // Persist children before a metadata reservation can authorize rename.
        if let Some(parent) = shared.as_ref().or(root_parent.as_ref()) {
            admit_file(parent, &admission.read_table()?, admission)?;
            parent
                .sync_all()
                .map_err(|e| Error::io(Operation::SyncDirectories, e))?;
        }
        for file in [&root, &files, &info] {
            file.sync_all()
                .map_err(|e| Error::io(Operation::SyncDirectories, e))?;
        }
    }
    Ok(OpenStore {
        store: store.clone(),
        uid,
        root,
        files,
        info,
    })
}

pub fn verify_store(
    opened: &OpenStore,
    dirs: &mut dyn Directories,
    admission: Admission,
) -> Result<(), Error> {
    let current = open_with_uid(&opened.store, opened.uid, dirs, admission, false)?;
    let mounts = admission.read_table()?;
    for (current, held) in [
        (&current.root, &opened.root),
        (&current.files, &opened.files),
        (&current.info, &opened.info),
    ] {
        admit_file(current, &mounts, admission)?;
        admit_file(held, &mounts, admission)?;
        if FileIdentity::read_fd(current).map_err(|e| Error::io(Operation::InspectParent, e))?
            != FileIdentity::read_fd(held).map_err(|e| Error::io(Operation::InspectParent, e))?
        {
            return Err(Error::ParentChanged);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checkpoint {
    Reserve,
    Write,
    SyncMetadata,
    BeforeRename,
    AfterRename,
    SyncDirectories,
    BeforeRestore,
    AfterRestore,
    Cleanup,
}
trait Hooks {
    /// Deterministic short-write/error injection, absent from production.
    #[cfg(test)]
    fn write(&mut self, note: &mut File, bytes: &[u8]) -> io::Result<usize> {
        note.write(bytes)
    }
    fn check(
        &mut self,
        _point: Checkpoint,
        _source: &HeldLocation,
        _payload: &HeldLocation,
    ) -> Result<(), Error> {
        Ok(())
    }
}
struct NoHooks;
impl Hooks for NoHooks {}

/// The shared commit mechanism. There is no copy, deletion or retry after any
/// successful rename. Directory creation/metadata side effects may precede a
/// NotMoved result; that result asserts only this transaction did no rename.
pub fn put_from(
    source: Source,
    context: &Context,
    stores: &[Store],
    dirs: &mut dyn Directories,
    observer: &mut dyn TransferObserver,
    admission: Admission,
) -> Outcome {
    put_with_hooks(
        source,
        context,
        stores,
        dirs,
        observer,
        admission,
        &mut NoHooks,
    )
}
fn put_with_hooks(
    source: Source,
    context: &Context,
    stores: &[Store],
    dirs: &mut dyn Directories,
    observer: &mut dyn TransferObserver,
    admission: Admission,
    hooks: &mut dyn Hooks,
) -> Outcome {
    match prepare_and_move(source, context, stores, dirs, observer, admission, hooks) {
        Ok(outcome) => outcome,
        Err(error) => Outcome::NotMoved { error },
    }
}
struct Budget(usize);
impl Budget {
    fn spend(&mut self, count: usize) -> Result<(), Error> {
        self.0 = self.0.checked_add(count).ok_or(Error::Limit)?;
        if self.0 > MAX_METADATA_IO_STEPS {
            Err(Error::Limit)
        } else {
            Ok(())
        }
    }
}
fn prepare_and_move(
    source: Source,
    context: &Context,
    stores: &[Store],
    dirs: &mut dyn Directories,
    observer: &mut dyn TransferObserver,
    admission: Admission,
    hooks: &mut dyn Hooks,
) -> Result<Outcome, Error> {
    if stores.is_empty() || stores.len() > MAX_STORES {
        return Err(Error::Limit);
    }
    for store in stores {
        store.validate(source.location.logical_path())?;
    }
    let mut last_error = Error::UnsafeLocation;
    let mut budget = Budget(0);
    for store in stores {
        budget.spend(1)?;
        let opened = match open_store(store, context, dirs, admission, true) {
            Ok(opened) => opened,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        let stored_path = if store.home {
            source.location.logical_path()
        } else {
            source
                .location
                .logical_path()
                .strip_prefix(&store.base)
                .map_err(|_| Error::UnsafeLocation)?
        };
        let bytes =
            metadata::serialize(stored_path, context.deletion_date()).map_err(Error::Metadata)?;
        let source_name = source.location.basename().as_bytes();
        for attempt in 0..MAX_RESERVATIONS {
            // Reserve a worst-case allowance for open/sync/cleanup metadata
            // syscalls independently of the number of candidate names.
            budget.spend(10)?;
            let mut raw = source_name[..source_name.len().min(180)].to_vec();
            if attempt != 0 {
                raw.extend_from_slice(format!(".{attempt}").as_bytes());
            }
            let name = OsString::from_vec(raw);
            let payload = HeldLocation::new(
                opened
                    .files
                    .try_clone()
                    .map_err(|e| Error::io(Operation::OpenParent, e))?,
                name.clone(),
                store.root.join("files").join(&name),
            )?;
            let metadata = HeldLocation::new(
                opened
                    .info
                    .try_clone()
                    .map_err(|e| Error::io(Operation::OpenParent, e))?,
                metadata::note_name(&name),
                store.root.join("info").join(metadata::note_name(&name)),
            )?;
            // Prepare all recovery handles before rename so post-rename allocation/FD failures
            // never lose committed evidence.
            let receipt = Receipt {
                source: HeldLocation::new(
                    source
                        .location
                        .parent()
                        .try_clone()
                        .map_err(|e| Error::io(Operation::OpenParent, e))?,
                    source.location.basename().to_owned(),
                    source.location.logical_path().to_owned(),
                )?,
                payload,
                metadata,
                source_file: source
                    .file
                    .try_clone()
                    .map_err(|e| Error::io(Operation::OpenParent, e))?,
                source_identity: source.identity,
                metadata_bytes: bytes.clone(),
                payload_evidence: PayloadEvidence::Unobserved,
            };
            hooks.check(Checkpoint::Reserve, &receipt.source, &receipt.payload)?;
            let mut note: File = match openat(
                &opened.info,
                receipt.metadata.basename(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            ) {
                Ok(fd) => fd.into(),
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => {
                    last_error = Error::io(Operation::ReserveMetadata, error);
                    break;
                }
            };
            let ready = (|| {
                budget.spend(1)?;
                hooks.check(Checkpoint::Write, &receipt.source, &receipt.payload)?;
                let mounts = admission.read_table()?;
                if admit_file(&note, &mounts, admission)? != source.identity.mount_id {
                    return Err(Error::CrossMount);
                }
                let mut remaining = bytes.as_slice();
                while !remaining.is_empty() {
                    budget.spend(1)?;
                    #[cfg(test)]
                    let result = hooks.write(&mut note, remaining);
                    #[cfg(not(test))]
                    let result = note.write(remaining);
                    let written = match result {
                        Ok(0) => {
                            return Err(Error::io(
                                Operation::WriteMetadata,
                                io::ErrorKind::WriteZero,
                            ))
                        }
                        Ok(written) => written,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(Error::io(Operation::WriteMetadata, error)),
                    };
                    remaining = &remaining[written..];
                }
                hooks.check(Checkpoint::SyncMetadata, &receipt.source, &receipt.payload)?;
                note.sync_all()
                    .map_err(|e| Error::io(Operation::SyncMetadata, e))?;
                opened
                    .info
                    .sync_all()
                    .map_err(|e| Error::io(Operation::SyncMetadata, e))?;
                verify_store(&opened, dirs, admission)?;
                let mounts = admission.read_table()?;
                source.verify(&mounts, admission)?;
                if receipt.payload.admit_with(&mounts, admission)? != source.identity.mount_id {
                    return Err(Error::CrossMount);
                }
                observer.check(TransferPhase::Ready(&receipt.payload))?;
                // Ready may persist recovery state; recheck both names after it.
                verify_store(&opened, dirs, admission)?;
                source.verify(&admission.read_table()?, admission)?;
                hooks.check(Checkpoint::BeforeRename, &receipt.source, &receipt.payload)
            })();
            if let Err(error) = ready {
                cleanup(&receipt, &note, admission, hooks)?;
                return Err(error);
            }
            budget.spend(1)?;
            if let Err(error) = rename(&receipt.source, &receipt.payload) {
                cleanup(&receipt, &note, admission, hooks)?;
                if error.raw_os_error() == Some(libc::EEXIST) {
                    continue;
                }
                // A rename refusal ends this source attempt, including EXDEV.
                // No alternative store, copied payload or source replay.
                return Err(Error::io(Operation::Rename, error));
            }
            return Ok(after_move(
                receipt, &note, &opened, dirs, observer, admission, hooks,
            ));
        }
    }
    Err(last_error)
}
fn rename(from: &HeldLocation, to: &HeldLocation) -> io::Result<()> {
    renameat_with(
        from.parent(),
        from.basename(),
        to.parent(),
        to.basename(),
        RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}
fn cleanup(
    receipt: &Receipt,
    note: &File,
    admission: Admission,
    hooks: &mut dyn Hooks,
) -> Result<(), Error> {
    hooks.check(Checkpoint::Cleanup, &receipt.source, &receipt.payload)?;
    let mounts = admission.read_table()?;
    receipt.metadata.admit_with(&mounts, admission)?;
    admit_file(note, &mounts, admission)?;
    let current = FileIdentity::read_at(receipt.metadata.parent(), receipt.metadata.basename())
        .map_err(|e| Error::io(Operation::CleanupMetadata, e))?;
    if current
        != FileIdentity::read_fd(note).map_err(|e| Error::io(Operation::CleanupMetadata, e))?
    {
        return Err(Error::PayloadChanged);
    }
    unlinkat(
        receipt.metadata.parent(),
        receipt.metadata.basename(),
        AtFlags::empty(),
    )
    .map_err(|e| Error::io(Operation::CleanupMetadata, e))?;
    receipt
        .metadata
        .parent()
        .sync_all()
        .map_err(|e| Error::io(Operation::CleanupMetadata, e))
}
fn after_move(
    mut receipt: Receipt,
    note: &File,
    opened: &OpenStore,
    dirs: &mut dyn Directories,
    observer: &mut dyn TransferObserver,
    admission: Admission,
    hooks: &mut dyn Hooks,
) -> Outcome {
    let postcheck = (|| {
        let mounts = admission.read_table()?;
        // Observe and retain the actual inode BEFORE observer/source checks.
        // The observed inode may differ from the requested source after a race.
        receipt.payload_evidence = PayloadEvidence::Observed(ObservedPayload::at_with(
            &receipt.payload,
            &mounts,
            admission,
        )?);
        hooks.check(Checkpoint::AfterRename, &receipt.source, &receipt.payload)?;
        observer.check(TransferPhase::Moved(&receipt.payload))?;
        verify_store(opened, dirs, admission)?;
        if receipt.source.observe_with(admission)?
            != crate::trash::LocationObservation::Named(receipt.source.logical_path().to_owned())
        {
            return Err(Error::ParentChanged);
        }
        if let PayloadEvidence::Observed(payload) = &receipt.payload_evidence {
            payload.verify_at_with(&receipt.payload, &admission.read_table()?, admission)?;
            if payload.identity() != receipt.source_identity {
                return Err(Error::PayloadChanged);
            }
        }
        Ok(())
    })();
    if let Err(error) = postcheck {
        return restore(receipt, note, error, observer, admission, hooks);
    }
    let mut warnings = Vec::new();
    if let Err(error) = hooks
        .check(
            Checkpoint::SyncDirectories,
            &receipt.source,
            &receipt.payload,
        )
        .and_then(|()| sync_move(&receipt))
    {
        warnings.push(error);
    }
    Outcome::Moved { receipt, warnings }
}
fn sync_move(receipt: &Receipt) -> Result<(), Error> {
    receipt
        .payload
        .parent()
        .sync_all()
        .and_then(|()| receipt.source.parent().sync_all())
        .map_err(|e| Error::io(Operation::SyncDirectories, e))
}
fn restore(
    receipt: Receipt,
    note: &File,
    error: Error,
    observer: &mut dyn TransferObserver,
    admission: Admission,
    hooks: &mut dyn Hooks,
) -> Outcome {
    let restored = (|| {
        let PayloadEvidence::Observed(payload) = &receipt.payload_evidence else {
            return Err(Error::RecoveryUnavailable);
        };
        let mounts = admission.read_table()?;
        receipt.source.admit_with(&mounts, admission)?;
        receipt.payload.admit_with(&mounts, admission)?;
        observer.check(TransferPhase::Restoring(&receipt.payload))?;
        payload.verify_at_with(&receipt.payload, &mounts, admission)?;
        hooks.check(Checkpoint::BeforeRestore, &receipt.source, &receipt.payload)?;
        rename(&receipt.payload, &receipt.source).map_err(|e| Error::io(Operation::Restore, e))?;
        hooks.check(Checkpoint::AfterRestore, &receipt.source, &receipt.payload)?;
        payload.verify_at_with(&receipt.source, &admission.read_table()?, admission)?;
        observer.check(TransferPhase::Restored)?;
        Ok(())
    })();
    match restored {
        Err(restore_error) => Outcome::RecoveryRequired {
            receipt,
            error: Error::Recovery {
                cause: Box::new(error),
                restore: Box::new(restore_error),
            },
        },
        Ok(()) => {
            let mut warnings = Vec::new();
            if let Err(warning) = sync_move(&receipt) {
                warnings.push(warning);
            }
            if let Err(warning) = cleanup(&receipt, note, admission, hooks) {
                warnings.push(warning);
            }
            Outcome::Restored {
                receipt,
                error,
                warnings,
            }
        }
    }
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;

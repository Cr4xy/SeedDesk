//! Freedesktop Trash 1.0: https://specifications.freedesktop.org/trash/latest/
//! The info file is reserved and synced before an atomic, non-replacing move.
//! Cross-filesystem trash never falls back to deleting the source.
use crate::explorer_locale::{self as ui, Presented};
use std::ffi::OsStr;
#[cfg(test)]
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
#[cfg(test)]
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::files::{self, Entry};
use crate::recovery::{absolute, rename_exclusive, Identity};
use rustix::fs::{open, openat, Mode, OFlags};
use seeddesk_filesystem::trash::{
    Admission, Context, Error as StorageError, HeldLocation, LocationObservation, Operation,
    Outcome, PayloadEvidence, Receipt, TransferPhase as StoragePhase,
};
use seeddesk_filesystem::{
    entry::FileIdentity,
    metadata::{self, note_name},
    storage,
};

pub const VIEW: &str = "trash:";
const MAX_INFO: u64 = metadata::MAX_INFO as u64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Store {
    root: PathBuf,
    base: PathBuf,
    home: bool,
}
#[derive(Clone, Debug)]
pub struct Item {
    pub entry: Entry,
    pub original: Option<PathBuf>,
    pub deleted: String,
    pub problem: Option<String>,
    pub(crate) problem_presentation: Option<Presented>,
    store: Store,
    info: PathBuf,
    /// None when payload inspection failed at list time; such items can be inspected but never
    /// restored or purged.
    identity: Option<Identity>,
    info_bytes: Option<Vec<u8>>,
}

// Legacy model comparisons keep a canonical projection; UI reads the explicit source.
fn canonical_problem(source: &Presented) -> String {
    seeddesk_locale::messages::render_parts(
        &source.clone().into_parts(),
        crate::regional::Language::English,
    )
    .expect("validated canonical Trash problem")
}

// Presentation provenance cannot change the identity checks used by existing callers.
impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.entry == other.entry
            && self.original == other.original
            && self.deleted == other.deleted
            && self.problem == other.problem
            && self.store == other.store
            && self.info == other.info
            && self.identity == other.identity
            && self.info_bytes == other.info_bytes
    }
}
impl Eq for Item {}
impl Item {
    pub fn problem_source(&self) -> Option<Presented> {
        self.problem_presentation
            .clone()
            .or_else(|| self.problem.clone().map(Into::into))
    }

    /// When it was deleted, in the local time Trash wrote down then, with the seconds that tell
    /// two deletions of one minute apart. Nothing for a date that is none.
    pub fn deleted_at(&self) -> Option<(crate::localtime::Civil, u32)> {
        let (date, time) = self.deleted.split_once('T')?;
        let mut date = date.splitn(3, '-').map(str::parse::<u32>);
        let mut time = time.splitn(3, ':').map(str::parse::<u32>);
        let next = |from: &mut dyn Iterator<Item = Result<u32, _>>| from.next()?.ok();
        let civil = crate::localtime::Civil {
            year: i64::from(next(&mut date)?),
            month: next(&mut date)?,
            day: next(&mut date)?,
            hour: next(&mut time)?,
            minute: next(&mut time)?,
        };
        let seconds = next(&mut time).unwrap_or(0);
        civil.is_real().then_some((civil, seconds))
    }

    /// Whether this item may be restored or purged: true only if its payload identity was readable
    /// when listed.
    /// Unreadable items stay visible with their metadata until a later listing can read them.
    pub fn can_modify(&self) -> bool {
        self.identity.is_some()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub items: Vec<Item>,
    pub failures: Vec<String>,
    /// Explicit producer provenance; legacy failures without a sidecar stay opaque.
    pub failure_presentations: Vec<Presented>,
    pub unreadable: Vec<UnreadableLocation>,
}

/// Failed observations retain the previous items below this location. A mount
/// table failure has no trustworthy location and therefore retains them all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnreadableLocation {
    Below(PathBuf),
    All,
}

impl Listing {
    pub fn retain_unreadable(&mut self, previous: &[Item]) {
        let unknown = self.failures.len() > self.unreadable.len();
        let mut present: std::collections::HashSet<PathBuf> = self
            .items
            .iter()
            .map(|item| item.entry.path.clone())
            .collect();
        for item in previous {
            if (unknown
                || self.unreadable.iter().any(|location| match location {
                    UnreadableLocation::Below(path) => item.entry.path.starts_with(path),
                    UnreadableLocation::All => true,
                }))
                && present.insert(item.entry.path.clone())
            {
                self.items.push(item.clone());
            }
        }
    }

    pub fn failure_sources(&self) -> Vec<Presented> {
        self.failures
            .iter()
            .enumerate()
            .map(|(index, text)| {
                self.failure_presentations
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| text.clone().into())
            })
            .collect()
    }

    fn unreadable_at(&mut self, location: UnreadableLocation, reason: impl Into<Presented>) {
        let reason = reason.into();
        self.unreadable.push(location);
        self.failures.push(reason.text.clone());
        self.failure_presentations.push(reason);
    }

    fn absorb(&mut self, part: Listing) {
        self.items.extend(part.items);
        self.failures.extend(part.failures);
        self.failure_presentations
            .extend(part.failure_presentations);
        self.unreadable.extend(part.unreadable);
    }
}

fn uid() -> Result<u32, Presented> {
    fs::metadata("/proc/self")
        .map(|m| m.uid())
        .map_err(|e| Presented::from(e.to_string()))
}
fn home_store() -> Store {
    let data = crate::homes::Home::Data.below(&seeddesk_app_storage::homes::home());
    Store {
        root: data.join("Trash"),
        base: data,
        home: true,
    }
}
fn error(path: &Path, e: impl std::fmt::Display) -> Presented {
    format!("{}: {e}", path.display()).into()
}

fn anchored(file: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    // descriptor-path: in-process every caller opens, lists or removes below this process's own
    // held trash directories
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
struct OpenStore {
    _root: File,
    files: File,
    info: File,
}
impl Store {
    fn shared(&self) -> storage::Store {
        storage::Store {
            root: self.root.clone(),
            base: self.base.clone(),
            home: self.home,
        }
    }
    fn open(&self, create: bool) -> Result<OpenStore, Presented> {
        check_native_stores(std::slice::from_ref(self))?;
        let opened = storage::open_store(
            &self.shared(),
            &context()?,
            &mut NativeDirectories(std::slice::from_ref(self)),
            Admission::Native,
            create,
        )
        .map_err(|e| storage_error(e).with_raw_prefix(self.root.display().to_string()))?;
        let (root, files, info) = opened.into_parts();
        Ok(OpenStore {
            _root: root,
            files,
            info,
        })
    }
}

fn context() -> Result<Context, Presented> {
    Context::new(home_store().base, uid()?, date()).map_err(storage_error)
}
fn storage_error(error: StorageError) -> Presented {
    storage_error_ref(&error)
}
fn storage_error_ref(error: &StorageError) -> Presented {
    use seeddesk_filesystem::{entry::EntryError, mounts::MountError};
    let key = match error {
        StorageError::Io { operation, source } => {
            let key = match operation {
                Operation::OpenParent => "trash.directory.open.failed",
                Operation::InspectParent => "trash.directory.inspect.failed",
                Operation::ObserveLocation => "trash.location.inspect.failed",
                Operation::ReserveMetadata => "trash.metadata.reserve.failed",
                Operation::WriteMetadata => "trash.metadata.write.failed",
                Operation::SyncMetadata => "trash.metadata.flush.failed",
                Operation::Rename => "trash.rename.failed",
                Operation::SyncDirectories => "trash.directory.flush.failed",
                Operation::Restore => "trash.restore.check.failed",
                Operation::CleanupMetadata => "trash.metadata.cleanup.failed",
            };
            return Presented::with_detail(ui::owned(key, &[]), source.to_string());
        }
        StorageError::Entry(EntryError::Io(source))
        | StorageError::Mount(MountError::Io(source)) => {
            return Presented::with_detail(
                ui::owned("trash.source.check.failed", &[]),
                source.to_string(),
            );
        }
        StorageError::Entry(_) => "trash.source.check.failed",
        StorageError::Mount(_) => "trash.storage.inspect.failed",
        StorageError::Metadata(error) => return metadata_error(*error),
        StorageError::InvalidContext => "trash.context.invalid",
        StorageError::UnsafeLocation => "trash.storage.unsafe",
        StorageError::PrivateDirectoryPermissions => {
            "Trash must be owned by you and not writable by other users."
        }
        StorageError::ParentChanged => "trash.parent.changed",
        StorageError::CrossMount => "trash.mount.changed",
        StorageError::Cancelled => "trash.move.cancelled",
        StorageError::RecoveryUnavailable => "trash.location.unknown",
        StorageError::PayloadChanged => "trash.entry.changed",
        StorageError::Limit => "trash.storage.limit",
        StorageError::Recovery { cause, restore } => {
            return ui::combine(
                storage_error_ref(cause),
                ui::contextual(
                    ui::owned("trash.restore.check.failed", &[]),
                    storage_error_ref(restore),
                ),
            );
        }
    };
    ui::owned(key, &[]).into()
}
fn check_native_stores(stores: &[Store]) -> Result<(), Presented> {
    for store in stores {
        if !store.home {
            check_volume_ownership_contract(&store.base)?;
        }
    }
    Ok(())
}

/// Native acquisition retains its historical ancestor/home policy. Only the
/// shared opener decides private ownership/mode and shared sticky permissions.
struct NativeDirectories<'a>(&'a [Store]);
impl storage::Directories for NativeDirectories<'_> {
    fn open(
        &mut self,
        logical: &Path,
        parent: Option<&File>,
        create: bool,
    ) -> Result<Option<File>, StorageError> {
        let path = match parent {
            Some(parent) => {
                anchored(parent).join(logical.file_name().ok_or(StorageError::UnsafeLocation)?)
            }
            None => logical.to_owned(),
        };
        if create {
            if parent.is_none() && self.0.iter().any(|s| s.home && s.base == logical) {
                fs::create_dir_all(&path)
                    .map_err(|e| StorageError::io(Operation::OpenParent, e))?;
            } else {
                match fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(StorageError::io(Operation::OpenParent, e)),
                }
            }
        }
        match open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => Ok(Some(fd.into())),
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(e) => Err(StorageError::io(Operation::OpenParent, e)),
        }
    }
}

fn shared_trash(top: &Path) -> bool {
    fs::symlink_metadata(top.join(".Trash")).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0)
}
fn volume_stores(top: &Path) -> Result<Vec<Store>, Presented> {
    let uid = uid()?;
    let mut stores = Vec::new();
    if shared_trash(top) {
        stores.push(Store {
            root: top.join(".Trash").join(uid.to_string()),
            base: top.to_owned(),
            home: false,
        });
    }
    stores.push(Store {
        root: top.join(format!(".Trash-{uid}")),
        base: top.to_owned(),
        home: false,
    });
    Ok(stores)
}
fn mounts() -> Result<Vec<PathBuf>, Presented> {
    let table = crate::filesystem_scope::MountTable::read()
        .map_err(|detail| Presented::with_detail(ui::owned("trash.mounts.failed", &[]), detail))?;
    let mut paths: Vec<_> = table
        .mounts()
        .iter()
        .map(|mount| mount.point.clone())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Probing autofs triggers blocking mounts and FUSE/GVFS bridges can hang unkillably if their
/// backend stalls or exits; network shares keep no Trash.
const NEVER_ASKED_FOR_TRASH: [&[u8]; 5] = [
    b"autofs",
    b"fuse.portal",
    b"fuse.gvfsd-fuse",
    b"fuse.sshfs",
    b"fuse.gvfs",
];

fn trash_volumes() -> Result<Vec<PathBuf>, Presented> {
    let table = crate::filesystem_scope::MountTable::read()
        .map_err(|detail| Presented::with_detail(ui::owned("trash.mounts.failed", &[]), detail))?;
    Ok(trash_paths(&table))
}

/// The visible mount points a Trash listing asks, retaining unknown types so
/// failures on an existing store remain visible.
#[cfg(test)]
fn volumes_for_trash(document: &[u8]) -> Vec<PathBuf> {
    crate::filesystem_scope::MountTable::from_bytes(document)
        .map(|table| trash_paths(&table))
        .unwrap_or_default()
}

fn trash_paths(table: &crate::filesystem_scope::MountTable) -> Vec<PathBuf> {
    let mut paths: Vec<_> = table
        .mounts()
        .iter()
        .filter(|mount| !NEVER_ASKED_FOR_TRASH.contains(&mount.kind.as_slice()))
        .map(|mount| mount.point.clone())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn check_volume_ownership_contract(base: &Path) -> Result<(), Presented> {
    let table = crate::filesystem_scope::MountTable::read().map_err(|detail| {
        Presented::with_detail(ui::owned("trash.storage.inspect.failed", &[]), detail)
    })?;
    if table.mounts().iter().any(|mount| {
        mount.point == base
            && matches!(
                mount.kind.as_slice(),
                b"cifs" | b"smb3" | b"smbfs" | b"fuse.sshfs" | b"fuse.gvfs"
            )
    }) {
        return Err(ui::owned("This network filesystem cannot provide a safe volume-local Trash. Leave the item in place or choose Delete Permanently separately.", &[]).into());
    }
    Ok(())
}

fn choose(path: &Path) -> Result<Vec<Store>, Presented> {
    let source_dev = fs::symlink_metadata(path)
        .map_err(|e| error(path, e))?
        .dev();
    choose_on_device(path, source_dev)
}
fn choose_on_device(path: &Path, source_dev: u64) -> Result<Vec<Store>, Presented> {
    let home = home_store();
    let tops = mounts()?;
    let source_top = tops
        .iter()
        .filter(|p| path.starts_with(p))
        .max_by_key(|p| p.as_os_str().len())
        .ok_or(ui::owned("Could not identify this filesystem.", &[]))?;
    if path == source_top {
        return Err(ui::owned("A mounted volume itself cannot be moved to Trash.", &[]).into());
    }
    let existing = home
        .base
        .ancestors()
        .find(|p| p.exists())
        .ok_or(ui::owned("The home filesystem is unavailable.", &[]))?;
    let home_base = fs::canonicalize(existing).map_err(|e| error(existing, e))?;
    let home_top = tops
        .iter()
        .filter(|p| home_base.starts_with(p))
        .max_by_key(|p| p.as_os_str().len());
    if fs::metadata(&home_base)
        .map_err(|e| error(&home_base, e))?
        .dev()
        == source_dev
        && home_top == Some(source_top)
    {
        Ok(vec![home])
    } else {
        volume_stores(source_top)
    }
}

#[cfg(test)]
fn decode(raw: &[u8]) -> Result<PathBuf, Presented> {
    metadata::decode_native_path(raw).map_err(metadata_error)
}
fn metadata_error(error: metadata::MetadataError) -> Presented {
    let key = match error {
        metadata::MetadataError::TooLarge => "Trash metadata is too large to read safely.",
        metadata::MetadataError::Header => "Trash metadata has no valid header.",
        metadata::MetadataError::MissingPath => "Trash metadata has no original location.",
        metadata::MetadataError::MissingDate => "Trash metadata has no deletion date.",
        metadata::MetadataError::Escape => "Invalid escaped name in Trash metadata.",
        metadata::MetadataError::UnsafePath => "Unsafe original location in Trash metadata.",
        metadata::MetadataError::InvalidDate => "Trash metadata has no deletion date.",
    };
    ui::owned(key, &[]).into()
}
fn date() -> String {
    let now = crate::localtime::unix_seconds(SystemTime::now());
    let offset = crate::localtime::TimeZone::local().offset_at(now);
    let c = crate::localtime::civil(now, offset);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        c.year,
        c.month,
        c.day,
        c.hour,
        c.minute,
        (now + i64::from(offset)).rem_euclid(60)
    )
}
fn read_note(path: &Path) -> Result<Vec<u8>, Presented> {
    let mut bytes = Vec::new();
    let file: File = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| {
        ui::format_presented(
            "Could not read original-location metadata: {e}",
            &[("e", &(e).to_string())],
            "File operation failed",
            format!("{}", e),
        )
    })?
    .into();
    if !file
        .metadata()
        .map_err(|e| {
            ui::format_presented(
                "Could not read original-location metadata: {e}",
                &[("e", &(e).to_string())],
                "File operation failed",
                format!("{}", e),
            )
        })?
        .is_file()
    {
        return Err(ui::owned("Trash metadata is not a regular file.", &[]).into());
    }
    file.take(MAX_INFO + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            ui::format_presented(
                "Could not read original-location metadata: {e}",
                &[("e", &(e).to_string())],
                "File operation failed",
                format!("{}", e),
            )
        })?;
    if bytes.len() as u64 > MAX_INFO {
        return Err(ui::owned("Trash metadata is too large to read safely.", &[]).into());
    }
    Ok(bytes)
}
fn parse(store: &Store, bytes: &[u8]) -> Result<(PathBuf, String), Presented> {
    let info = metadata::parse_native(bytes).map_err(metadata_error)?;
    // Native metadata historically accepts repeated separators/interior dots
    // and older date strings. Checked portal parsing is a separate policy.
    let original = metadata::original_native(&info, &store.base, store.home, &store.root)
        .map_err(metadata_error)?;
    Ok((
        original,
        String::from_utf8_lossy(&info.deletion_date).into_owned(),
    ))
}

pub fn put(path: &Path) -> Result<Item, String> {
    put_presented(path).map_err(|error| error.text)
}
pub fn put_presented(path: &Path) -> Result<Item, Presented> {
    let original = absolute(path)?;
    put_stores_presented(&original, choose(&original)?)
}

#[cfg(any(test, feature = "test-support"))]
fn put_stores(original: &Path, stores: Vec<Store>) -> Result<Item, String> {
    put_stores_presented(original, stores).map_err(|error| error.text)
}
fn put_stores_presented(original: &Path, stores: Vec<Store>) -> Result<Item, Presented> {
    let parent: File = open(
        original
            .parent()
            .ok_or(StorageError::UnsafeLocation)
            .map_err(storage_error)?,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .or_else(|e| {
        if e == rustix::io::Errno::ACCESS {
            open(
                original.parent().expect("checked parent"),
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
        } else {
            Err(e)
        }
    })
    .map_err(|e| error(original, e))?
    .into();
    let name = original
        .file_name()
        .ok_or(StorageError::UnsafeLocation)
        .map_err(storage_error)?;
    let file: File = openat(
        &parent,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| error(original, e))?
    .into();
    put_into(&stores, &parent, name, &file, original)
}

/// Move an item the caller holds — its folder, its name and the item
/// itself on `device` — into its own filesystem's Trash, as Delete does. A
/// move between filesystems uses it once its copy is verified and in place.
pub(crate) fn put_held(
    parent: &File,
    name: &OsStr,
    file: &File,
    original: &Path,
    device: u64,
) -> Result<Item, Presented> {
    put_into(
        &choose_on_device(original, device)?,
        parent,
        name,
        file,
        original,
    )
}

/// Whether an item at `original` on `device` can go to a Trash on its own volume: one that is
/// there already, or one that could be made. Nothing is made to find out.
pub(crate) fn takes(original: &Path, device: u64) -> bool {
    let Ok(stores) = choose_on_device(original, device) else {
        return false;
    };
    if check_native_stores(&stores).is_err()
        || stores
            .iter()
            .any(|store| check_outside(original, store).is_err())
    {
        return false;
    }
    stores.iter().any(|store| {
        if store.root.symlink_metadata().is_ok() {
            return store.open(false).is_ok();
        }
        store
            .root
            .ancestors()
            .find(|folder| folder.symlink_metadata().is_ok())
            .is_some_and(|folder| {
                rustix::fs::access(
                    folder,
                    rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
                )
                .is_ok()
            })
    })
}

fn put_into(
    stores: &[Store],
    parent: &File,
    name: &OsStr,
    file: &File,
    original: &Path,
) -> Result<Item, Presented> {
    for store in stores {
        check_outside(original, store)?;
    }
    // Admission has not started a transaction. Keep the native refusal's
    // operation guidance and source location without rewriting settled outcomes.
    check_native_stores(stores).map_err(|reason| {
        ui::contextual(ui::owned("trash.move.failed.detail", &[]), reason)
            .with_raw_prefix(original.display().to_string())
    })?;
    let source = source(parent, name, file, original)?;
    put_shared(source, stores, &mut NativeDirectories(stores))
}
fn source(
    parent: &File,
    name: &OsStr,
    file: &File,
    original: &Path,
) -> Result<storage::Source, Presented> {
    let prepare = || {
        let location = HeldLocation::new(
            parent
                .try_clone()
                .map_err(|e| StorageError::io(Operation::OpenParent, e))?,
            name.to_owned(),
            original.to_owned(),
        )?;
        let identity = FileIdentity::read_fd(file)
            .map_err(|e| StorageError::io(Operation::InspectParent, e))?;
        storage::Source::new(
            location,
            file.try_clone()
                .map_err(|e| StorageError::io(Operation::OpenParent, e))?,
            identity,
        )
    };
    prepare().map_err(storage_error)
}
fn check_outside(original: &Path, store: &Store) -> Result<(), Presented> {
    let root = fs::canonicalize(&store.root).unwrap_or_else(|_| store.root.clone());
    if original.starts_with(&root) || root.starts_with(original) {
        return Err(ui::owned("Trash cannot contain itself. Use the Trash view to restore or permanently delete its contents.", &[]).into());
    }
    Ok(())
}

/// Ordinary Trash watches no step of its own transaction.
struct Unobserved;
impl seeddesk_filesystem::trash::TransferObserver for Unobserved {
    fn check(&mut self, _: StoragePhase<'_>) -> Result<(), StorageError> {
        Ok(())
    }
}
fn put_shared(
    source: storage::Source,
    stores: &[Store],
    dirs: &mut dyn storage::Directories,
) -> Result<Item, Presented> {
    let context = context()?;
    let shared: Vec<_> = stores.iter().map(Store::shared).collect();
    let outcome = storage::put_from(
        source,
        &context,
        &shared,
        dirs,
        &mut Unobserved,
        Admission::Native,
    );
    present_outcome(outcome, stores, context.deletion_date())
}

/// Snapshot available recovery provenance before the public String error
/// adapter releases the receipt. Live recovery handles do not survive that API.
/// Keep each heading owned, and raw observations outside formatter arguments.
fn identity_detail(key: &'static str, identity: io::Result<FileIdentity>) -> Presented {
    let detail = match identity {
        Ok(identity) => format!(
            "{} / {} / {}",
            identity.device, identity.inode, identity.mount_id
        ),
        Err(error) => error.to_string(),
    };
    Presented::with_detail(ui::owned(key, &[]), detail)
}
fn observation(
    key: &'static str,
    observed: Result<LocationObservation, StorageError>,
) -> Presented {
    match observed {
        Ok(LocationObservation::Named(path)) => {
            Presented::with_detail(ui::owned(key, &[]), format!("{path:?}"))
        }
        Ok(LocationObservation::Detached {
            last_parent_name,
            basename,
        }) => ui::contextual(
            ui::owned(key, &[]),
            ui::combine(
                ui::owned("trash.location.detached", &[]).into(),
                ui::combine(
                    Presented::with_detail(
                        ui::owned("trash.location.last_parent", &[]),
                        format!("{last_parent_name:?}"),
                    ),
                    Presented::with_detail(
                        ui::owned("trash.location.basename", &[]),
                        format!("{basename:?}"),
                    ),
                ),
            ),
        ),
        Err(error) => ui::contextual(ui::owned(key, &[]), storage_error(error)),
    }
}
fn descriptor_name(key: &'static str, file: &File) -> Presented {
    let detail = match fs::read_link(anchored(file)) {
        Ok(path) => format!("{path:?}"),
        Err(error) => error.to_string(),
    };
    Presented::with_detail(ui::owned(key, &[]), detail)
}
fn receipt_presentation(receipt: &Receipt) -> Presented {
    fn location(key: &'static str, location: &HeldLocation) -> Presented {
        ui::combine(
            observation(key, location.observe_with(Admission::Native)),
            ui::combine(
                identity_detail(
                    "trash.receipt.parent_identity",
                    FileIdentity::read_fd(location.parent()),
                ),
                identity_detail(
                    "trash.receipt.entry_identity",
                    FileIdentity::read_at(location.parent(), location.basename()),
                ),
            ),
        )
    }
    let mut parts = Vec::new();
    for (key, held) in [
        ("trash.receipt.source", &receipt.source),
        ("trash.receipt.payload", &receipt.payload),
        ("trash.receipt.metadata", &receipt.metadata),
    ] {
        parts.extend(location(key, held).into_parts());
    }
    parts.extend(
        identity_detail(
            "trash.receipt.original_identity",
            Ok(receipt.source_identity),
        )
        .into_parts(),
    );
    parts.extend(
        identity_detail(
            "trash.receipt.original_pin_identity",
            FileIdentity::read_fd(&receipt.source_file),
        )
        .into_parts(),
    );
    parts.extend(
        descriptor_name("trash.receipt.original_pin_name", &receipt.source_file).into_parts(),
    );
    match &receipt.payload_evidence {
        PayloadEvidence::Unobserved => parts.extend(
            Presented::from(ui::owned("trash.receipt.payload.unobserved", &[])).into_parts(),
        ),
        PayloadEvidence::Observed(payload) => {
            parts.extend(
                observation(
                    "trash.receipt.payload.observed_location",
                    Ok(payload.observed_location().clone()),
                )
                .into_parts(),
            );
            parts.extend(
                identity_detail(
                    "trash.receipt.payload.observed_identity",
                    Ok(payload.identity()),
                )
                .into_parts(),
            );
            parts.extend(
                identity_detail(
                    "trash.receipt.payload.pin_identity",
                    FileIdentity::read_fd(payload.file()),
                )
                .into_parts(),
            );
            parts.extend(
                descriptor_name("trash.receipt.payload.pin_name", payload.file()).into_parts(),
            );
        }
    }
    Presented::from_parts(parts)
}
fn append_warnings(presentation: Presented, warnings: &[StorageError]) -> Presented {
    warnings
        .iter()
        .map(storage_error_ref)
        .fold(presentation, ui::combine)
}
fn present_outcome(outcome: Outcome, stores: &[Store], deleted: &str) -> Result<Item, Presented> {
    match outcome {
        Outcome::NotMoved { error } => Err(ui::contextual(
            ui::owned("trash.move.not_moved", &[]),
            storage_error(error),
        )),
        Outcome::Moved { receipt, warnings } => {
            item_from_receipt(&receipt, stores, deleted, &warnings).map_err(|e| {
                ui::combine(
                    append_warnings(
                        ui::contextual(
                            ui::owned("trash.inspect.failed.detail", &[]),
                            storage_error(e),
                        ),
                        &warnings,
                    ),
                    receipt_presentation(&receipt),
                )
            })
        }
        Outcome::Restored {
            receipt,
            error,
            warnings,
        } => Err(ui::combine(
            append_warnings(
                ui::contextual(ui::owned("trash.move.restored", &[]), storage_error(error)),
                &warnings,
            ),
            receipt_presentation(&receipt),
        )),
        Outcome::RecoveryRequired { receipt, error } => Err(ui::combine(
            ui::contextual(
                ui::owned("trash.move.recovery.required", &[]),
                storage_error(error),
            ),
            receipt_presentation(&receipt),
        )),
    }
}
fn named(location: &HeldLocation) -> Result<PathBuf, StorageError> {
    match location.observe_with(Admission::Native)? {
        LocationObservation::Named(path) => Ok(path),
        LocationObservation::Detached { .. } => Err(StorageError::RecoveryUnavailable),
    }
}
fn item_from_receipt(
    receipt: &Receipt,
    stores: &[Store],
    deleted: &str,
    warnings: &[StorageError],
) -> Result<Item, StorageError> {
    let PayloadEvidence::Observed(payload) = &receipt.payload_evidence else {
        return Err(StorageError::RecoveryUnavailable);
    };
    // Use the observed pin and physical location, never reopen the old logical
    // destination and accidentally describe an unrelated replacement as moved.
    let path = named(&receipt.payload)?;
    let info = named(&receipt.metadata)?;
    let mut store = stores
        .iter()
        .find(|store| {
            receipt.payload.logical_path().parent() == Some(store.root.join("files").as_path())
        })
        .ok_or(StorageError::RecoveryUnavailable)?
        .clone();
    store.root = path
        .parent()
        .and_then(Path::parent)
        .ok_or(StorageError::RecoveryUnavailable)?
        .to_owned();
    if info.parent() != Some(store.root.join("info").as_path()) {
        return Err(StorageError::ParentChanged);
    }
    // Recheck the held name against the actual pin before publishing an Item.
    let mounts =
        seeddesk_filesystem::mounts::MountTable::read_native().map_err(StorageError::Mount)?;
    payload.verify_at_with(&receipt.payload, &mounts, Admission::Native)?;
    let m = payload
        .file()
        .metadata()
        .map_err(|e| StorageError::io(Operation::ObserveLocation, e))?;
    let problem_presentation = (!warnings.is_empty()).then(|| {
        ui::combine(
            append_warnings(ui::owned("trash.moved.flush.warning", &[]).into(), warnings),
            receipt_presentation(receipt),
        )
    });
    Ok(Item {
        entry: Entry {
            path,
            name: files::display_name(receipt.source.logical_path()),
            kind: if m.is_dir() {
                files::Kind::Directory
            } else if m.is_file() {
                files::Kind::File
            } else {
                files::Kind::Other
            },
            link: m.is_symlink(),
            size: m.len(),
            total: None,
            modified: Some(m.mtime()),
            preview_revision: Some(files::PreviewRevision::of(&m)),
            executable: false,
            facts: crate::files::Facts::Known,
        },
        original: Some(receipt.source.logical_path().to_owned()),
        deleted: deleted.to_owned(),
        problem: problem_presentation.as_ref().map(canonical_problem),
        problem_presentation,
        store,
        info,
        identity: Some(Identity::of(&m)),
        info_bytes: Some(receipt.metadata_bytes.clone()),
    })
}

/// Ignore PermissionDenied on system/foreign mounts like /sys/fs/bpf or EFI; only home Trash
/// unreadability is a real recovery loss.
fn probe_failure_matters(store: &Store, kind: std::io::ErrorKind) -> bool {
    match kind {
        std::io::ErrorKind::NotFound => false,
        std::io::ErrorKind::PermissionDenied => store.home,
        _ => true,
    }
}

/// The Trash folders of the person's home: the one trashing uses, and the
/// default one where that is another.
fn home_stores() -> Vec<Store> {
    let mut stores = vec![home_store()];
    // Older SeedDesk desktop generations always used the default home path.
    // Keep their entries reachable when XDG_DATA_HOME has since changed.
    let legacy_base = seeddesk_app_storage::homes::home().join(".local/share");
    let legacy = Store {
        root: legacy_base.join("Trash"),
        base: legacy_base,
        home: true,
    };
    if legacy.root != stores[0].root {
        stores.push(legacy);
    }
    stores
}

pub fn list() -> Listing {
    list_mounts(home_stores(), trash_volumes())
}

/// Where what is in the home's Trash and what is known about it are kept, for
/// a window that follows them. Worked out from names alone, so nothing is
/// read and none of them need exist.
pub fn home_folders() -> Vec<PathBuf> {
    home_stores()
        .into_iter()
        .flat_map(|store| [store.root.join("files"), store.root.join("info")])
        .collect()
}

/// Test-only scoped listing so tests never inspect or Empty Trash on the host's real volumes.
#[cfg(any(test, feature = "test-support"))]
pub fn list_under(root: &Path) -> Listing {
    let tops = trash_volumes().map(|tops| {
        tops.into_iter()
            .filter(|top| top.starts_with(root))
            .collect()
    });
    list_mounts(vec![home_store()], tops)
}

fn list_mounts(mut stores: Vec<Store>, tops: Result<Vec<PathBuf>, Presented>) -> Listing {
    let mut listing = Listing::default();
    match tops {
        Ok(tops) => {
            for top in tops {
                // Mount points also name bound files and sockets. Only a
                // directory can contain a volume's Trash. Keep unknown tops
                // on the ordinary probe path so their errors stay visible.
                if fs::metadata(&top).is_ok_and(|metadata| !metadata.is_dir()) {
                    continue;
                }
                match volume_stores(&top) {
                    Ok(v) => stores.extend(v),
                    Err(e) => listing.unreadable_at(UnreadableLocation::Below(top), e),
                }
            }
        }
        Err(e) => listing.unreadable_at(UnreadableLocation::All, e),
    }
    for store in stores {
        match fs::symlink_metadata(&store.root) {
            Err(e) if !probe_failure_matters(&store, e.kind()) => continue,
            Err(e) => {
                listing.unreadable_at(
                    UnreadableLocation::Below(store.root.clone()),
                    error(&store.root, e),
                );
                continue;
            }
            Ok(_) => (),
        }
        match list_store(&store) {
            Ok(part) => listing.absorb(part),
            Err(e) => listing.unreadable_at(UnreadableLocation::Below(store.root.clone()), e),
        }
    }
    listing
}
/// How one payload's identity is read: the held syscall path, then the
/// durable path that names it in a complaint.
type Identify<'a> = dyn FnMut(&Path, &Path) -> Result<Identity, String> + 'a;

fn list_store(store: &Store) -> Result<Listing, Presented> {
    list_store_with(store, &mut files::LocalReader, &mut |path, label| {
        Identity::read_as(path, label)
    })
}

/// List payloads without following symlinks (avoids blocking on target storage), naming items by
/// durable store paths rather than the ephemeral held fd path.
/// Per-payload stat failures still emit the item without an identity (inspectable, not
/// restorable/purgeable); store open or readdir failures mark the store unreadable or partial.
fn list_store_with(
    store: &Store,
    reader: &mut dyn files::DirectoryReader,
    identify: &mut Identify<'_>,
) -> Result<Listing, Presented> {
    let opened = store.open(false)?;
    let held = anchored(&opened.files);
    let durable = store.root.join("files");
    // The held path appears only in a system's words; say the durable one.
    let (held_text, durable_text) = (held.display().to_string(), durable.display().to_string());
    let durably = |text: &str| text.replace(&held_text, &durable_text);
    let observed = files::list_detailed_with(reader, &held, &mut || false, files::LinkPolicy::Own)
        .map_err(|e| Presented::from(durably(e.as_str())))?
        .expect("a listing nothing cancels always finishes");
    let mut listing = Listing::default();
    if observed.coverage.skipped > 0 {
        let problems: Vec<String> = observed
            .coverage
            .problems
            .iter()
            .map(|problem| durably(problem.as_str()))
            .collect();
        listing.unreadable_at(
            UnreadableLocation::Below(store.root.clone()),
            Presented::with_detail(
                ui::counted("trash.store.partial", observed.coverage.skipped, &[]),
                problems.join("\n"),
            )
            .with_raw_prefix(store.root.display().to_string()),
        );
    }
    for mut entry in observed.entries {
        let name = entry
            .path
            .file_name()
            .ok_or(ui::owned("Missing Trash name", &[]))?
            .to_owned();
        let at = std::mem::replace(&mut entry.path, durable.join(&name));
        let identity = match &entry.facts {
            files::Facts::Unreadable(reason) => Err(format!(
                "Could not inspect {}: {reason}",
                entry.path.display()
            )),
            files::Facts::Known | files::Facts::Pending => identify(&at, &entry.path),
        };
        let info = store.root.join("info").join(note_name(&name));
        let read = read_note(&anchored(&opened.info).join(note_name(&name)));
        let (original, deleted, metadata_problem) = match read
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|b| parse(store, b))
        {
            Ok((original, date)) => (Some(original), date, None),
            Err(error) => (
                None,
                String::new(),
                Some(ui::contextual(
                    ui::owned("trash.recovery.guidance", &[]),
                    error,
                )),
            ),
        };
        entry.name = original
            .as_deref()
            .map(files::display_name)
            .unwrap_or_else(|| name.to_string_lossy().into_owned());
        let (identity, problem_presentation) = match identity {
            Ok(identity) => (Some(identity), metadata_problem),
            Err(reason) => {
                let failure = ui::contextual(
                    ui::owned("trash.entry.unreadable", &[]),
                    Presented::from(reason.clone()),
                );
                listing.unreadable_at(
                    UnreadableLocation::Below(entry.path.clone()),
                    failure.clone(),
                );
                // Nothing about the payload was measured; say so rather than
                // keep figures that would read as its size and date.
                entry.kind = files::Kind::Other;
                entry.size = 0;
                entry.total = None;
                entry.modified = None;
                entry.preview_revision = None;
                entry.executable = false;
                entry.facts = files::Facts::Unreadable(reason);
                let problem = match metadata_problem {
                    Some(metadata) => ui::combine(failure, metadata),
                    None => failure,
                };
                (None, Some(problem))
            }
        };
        listing.items.push(Item {
            entry,
            original,
            deleted,
            problem: problem_presentation.as_ref().map(canonical_problem),
            problem_presentation,
            store: store.clone(),
            info,
            identity,
            info_bytes: read.ok(),
        });
    }
    Ok(listing)
}

/// The identity an item was listed with, or the refusal for one listed
/// without it. Asked before the store is opened again, so an item nobody
/// could look at never reaches a rename or a deletion.
fn listed_identity(item: &Item) -> Result<&Identity, Presented> {
    item.identity
        .as_ref()
        .ok_or_else(|| ui::owned("trash.entry.unverified", &[]).into())
}

fn verify(item: &Item, opened: &OpenStore) -> Result<PathBuf, Presented> {
    let identity = listed_identity(item)?;
    let name = item
        .entry
        .path
        .file_name()
        .ok_or(ui::owned("Missing Trash name", &[]))?;
    let path = anchored(&opened.files).join(name);
    if *identity != Identity::read_as(&path, &item.entry.path)? {
        return Err(ui::owned("The trashed item changed since it was listed. Refresh Trash and inspect it before trying again.", &[]).into());
    }
    if read_note(&anchored(&opened.info).join(note_name(name))).ok() != item.info_bytes {
        return Err(ui::owned(
            "The original-location metadata changed. Refresh Trash before trying again.",
            &[],
        )
        .into());
    }
    Ok(path)
}
/// Restore the complete item. Missing parents and collisions are refusals;
/// an explicit alternate folder recovers even an item with missing metadata.
#[derive(Debug)]
pub struct Restored {
    pub path: PathBuf,
    pub warning: Option<String>,
    pub warning_presentation: Option<Presented>,
}

pub fn restore(item: &Item, into: Option<&Path>) -> Result<Restored, String> {
    restore_presented(item, into).map_err(|error| error.text)
}
pub fn restore_presented(item: &Item, into: Option<&Path>) -> Result<Restored, Presented> {
    listed_identity(item)?;
    let opened = item.store.open(false)?;
    let source = verify(item, &opened)?;
    let destination = if let Some(into) = into {
        let name = item
            .original
            .as_deref()
            .and_then(Path::file_name)
            .or_else(|| item.entry.path.file_name())
            .ok_or(ui::owned("Missing name", &[]))?;
        fs::canonicalize(into)
            .map_err(|e| {
                ui::format_presented(
                    "Open an existing destination directory first: {e}",
                    &[("e", &(e).to_string())],
                    "File operation failed",
                    format!("{}", e),
                )
            })?
            .join(name)
    } else {
        item.original.clone().ok_or(ui::owned(
            "The original location is missing. Use Restore to Directory.",
            &[],
        ))?
    };
    let destination = absolute(&destination)
        .map_err(|e| Presented::with_detail(ui::owned("trash.restore.parent.guidance", &[]), e))?;
    let root = fs::canonicalize(&item.store.root).map_err(|e| error(&item.store.root, e))?;
    if destination.starts_with(&root) {
        return Err(ui::owned("Choose a destination outside Trash.", &[]).into());
    }
    rename_exclusive(&source, &destination).map_err(|e| {
        Presented::with_detail(
            ui::owned("trash.restore.failed.detail", &[]),
            format!("{}\n{}\n{}", item.entry.name, destination.display(), e),
        )
    })?;
    let name = item.entry.path.file_name().expect("checked name");
    let warning = if item.info_bytes.is_some() {
        fs::remove_file(anchored(&opened.info).join(note_name(name)))
            .err()
            .map(|e| {
                Presented::with_detail(
                    ui::owned("trash.metadata.remove.failed.detail", &[]),
                    format!("{}\n{}", destination.display(), e),
                )
            })
    } else {
        None
    };
    Ok(Restored {
        path: destination,
        warning: warning.as_ref().map(|error| error.text.clone()),
        warning_presentation: warning,
    })
}
/// Only called after explicit destructive confirmation. Metadata remains when
/// deleting a directory only partly succeeds, so remaining files stay recoverable.
pub fn purge(item: &Item) -> Result<Option<String>, String> {
    purge_presented(item)
        .map(|warning| warning.map(|warning| warning.text))
        .map_err(|error| error.text)
}
pub fn purge_presented(item: &Item) -> Result<Option<Presented>, Presented> {
    crate::deletion::Watch::none(|watch| purge_watched(item, watch))
}
/// [`purge`], stopped and followed by `watch`. A folder stopped halfway keeps its record, so what
/// is left of it can still be restored.
pub fn purge_watched(
    item: &Item,
    watch: &mut crate::deletion::Watch<'_>,
) -> Result<Option<Presented>, Presented> {
    listed_identity(item)?;
    let opened = item.store.open(false)?;
    let source = verify(item, &opened)?;
    files::delete_watched(&source, watch)?;
    let warning = if item.info_bytes.is_some() {
        fs::remove_file(
            anchored(&opened.info).join(
                item.info
                    .file_name()
                    .ok_or(ui::owned("Missing Trash metadata name", &[]))?,
            ),
        )
        .err()
        .map(|e| {
            ui::format_presented(
                "Permanently deleted {name}, but could not remove its old Trash metadata: {e}",
                &[
                    ("name", &(item.entry.name).to_string()),
                    ("e", &(e).to_string()),
                ],
                "File operation failed",
                format!("{}\n{}", item.entry.name, e),
            )
        })
    } else {
        None
    };
    Ok(warning)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    #[cfg(test)]
    use std::os::unix::fs::{symlink, PermissionsExt};

    pub struct Fixture {
        pub root: PathBuf,
        store: Store,
    }

    impl Fixture {
        pub fn new(label: &str) -> Self {
            let root = crate::test_scratch_directory("trash", label);
            let root = fs::canonicalize(root).unwrap();
            let store = Store {
                root: root.join("Trash"),
                base: root.clone(),
                home: true,
            };
            Self { root, store }
        }
        pub fn put(&self, path: &Path) -> Result<Item, String> {
            put_stores(path, vec![self.store.clone()])
        }
        pub fn list(&self) -> Vec<Item> {
            let listing = list_store(&self.store).unwrap();
            assert!(listing.failures.is_empty(), "{:?}", listing.failures);
            listing.items
        }
        pub fn listing_failing(&self, name: &str) -> Listing {
            list_store_with(&self.store, &mut files::LocalReader, &mut |path, label| {
                if path.file_name() == Some(OsStr::new(name)) {
                    Err(format!(
                        "Could not inspect {}: Input/output error",
                        label.display()
                    ))
                } else {
                    Identity::read_as(path, label)
                }
            })
            .unwrap()
        }
        pub fn listing(&self) -> Listing {
            list_mounts(vec![self.store.clone()], Ok(Vec::new()))
        }
        pub fn write_metadata(&self, item: &Item, bytes: &[u8]) {
            seeddesk_atomic_file::write(&item.info, bytes).unwrap();
        }
        pub fn metadata(&self, item: &Item) -> Vec<u8> {
            fs::read(&item.info).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.root);
        }
    }

    #[cfg(test)]
    struct Scripted {
        order: Option<Vec<OsString>>,
        refused_names: usize,
        followed: Vec<PathBuf>,
    }
    #[cfg(test)]
    impl Scripted {
        fn new() -> Self {
            Self {
                order: None,
                refused_names: 0,
                followed: Vec::new(),
            }
        }
        fn in_order(names: &[&str]) -> Self {
            Self {
                order: Some(names.iter().map(|name| OsString::from(*name)).collect()),
                ..Self::new()
            }
        }
    }
    #[cfg(test)]
    impl files::DirectoryReader for Scripted {
        fn names(
            &mut self,
            directory: &Path,
        ) -> io::Result<Box<dyn Iterator<Item = io::Result<OsString>>>> {
            let mut names = files::LocalReader
                .names(directory)?
                .collect::<io::Result<Vec<_>>>()?;
            if let Some(order) = &self.order {
                let mut wanted = order.clone();
                wanted.sort();
                names.sort();
                assert_eq!(names, wanted);
                names = order.clone();
            }
            let refused = (0..self.refused_names).map(|_| Err(io::Error::other("unreadable name")));
            Ok(Box::new(names.into_iter().map(Ok).chain(refused)))
        }
        fn lstat(&mut self, path: &Path) -> io::Result<files::Observed> {
            files::LocalReader.lstat(path)
        }
        fn stat(&mut self, path: &Path) -> io::Result<files::Observed> {
            self.followed.push(path.to_owned());
            Err(io::Error::other(
                "a Trash listing looked at what a link points at",
            ))
        }
    }

    #[cfg(test)]
    fn put_file(p: &Path, body: &[u8]) {
        seeddesk_atomic_file::write(p, body).unwrap();
    }
    #[cfg(test)]
    fn bytes(p: &Path) -> Vec<u8> {
        fs::read(p).unwrap()
    }
    #[cfg(test)]
    fn dir_count(p: &Path) -> usize {
        fs::read_dir(p).unwrap().count()
    }

    #[test]
    fn unreadable_listing_retention_and_unidentified_item_guards() {
        let (a, b) = (Fixture::new("unreadable-a"), Fixture::new("unreadable-b"));
        let mut prev = Vec::new();
        for f in [&a, &b] {
            let p = f.root.join("kept");
            put_file(&p, b"data");
            prev.push(f.put(&p).unwrap());
        }
        let mut partial = Listing {
            failures: vec!["a refused".into()],
            unreadable: vec![UnreadableLocation::Below(a.root.clone())],
            ..Default::default()
        };
        partial.retain_unreadable(&prev);
        assert_eq!(partial.items, prev[..1]);
        for unreadable in [vec![UnreadableLocation::All], Vec::new()] {
            let mut l = Listing {
                failures: vec!["refused".into()],
                unreadable,
                ..Default::default()
            };
            l.retain_unreadable(&prev);
            assert_eq!(l.items, prev);
        }
        let mut retry = Listing {
            items: vec![prev[1].clone()],
            ..Default::default()
        };
        retry.retain_unreadable(&partial.items);
        assert_eq!(retry.items, prev[1..]);

        let f = Fixture::new("one-unreadable");
        for name in ["first", "broken", "last"] {
            let p = f.root.join(name);
            put_file(&p, name.as_bytes());
            f.put(&p).unwrap();
        }
        let payloads = f.store.root.join("files");
        for order in [
            ["broken", "first", "last"],
            ["first", "last", "broken"],
            ["first", "broken", "last"],
        ] {
            let mut reader = Scripted::in_order(&order);
            let listing = list_store_with(&f.store, &mut reader, &mut |held, label| {
                if held.file_name() == Some(OsStr::new("broken")) {
                    Err(format!(
                        "Could not inspect {}: Input/output error",
                        label.display()
                    ))
                } else {
                    Identity::read_as(held, label)
                }
            })
            .unwrap();
            let listed: Vec<&str> = listing
                .items
                .iter()
                .map(|i| i.entry.name.as_str())
                .collect();
            assert_eq!(listed, order);
            for item in &listing.items {
                assert_eq!(
                    (&item.entry.path, item.can_modify()),
                    (
                        &payloads.join(&item.entry.name),
                        item.entry.name != "broken"
                    )
                );
            }
            let broken = listing.items.iter().find(|i| !i.can_modify()).unwrap();
            assert_eq!(
                broken.original.as_deref(),
                Some(f.root.join("broken").as_path())
            );
            assert!(matches!(broken.entry.facts, files::Facts::Unreadable(_)));
            assert_eq!(
                (
                    broken.entry.size,
                    broken.entry.modified,
                    broken.entry.preview_revision
                ),
                (0, None, None)
            );
            assert!(broken
                .problem_source()
                .unwrap()
                .display()
                .contains("Input/output error"));
            assert_eq!(
                listing.unreadable,
                [UnreadableLocation::Below(payloads.join("broken"))]
            );
            assert_eq!(
                (listing.failures.len(), listing.failure_presentations.len()),
                (1, 1)
            );
            assert!(listing.failures[0].contains("Input/output error"));
        }

        let f = Fixture::new("unidentified");
        let src = f.root.join("note");
        put_file(&src, b"kept");
        let put = f.put(&src).unwrap();
        let prev = f.list();
        let mut listing = f.listing_failing("note");
        listing.retain_unreadable(&prev);
        let [ph] = listing.items.as_slice() else {
            panic!("{:?}", listing.items)
        };
        assert!(!ph.can_modify());
        let elsewhere = f.root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let note = f.metadata(&put);
        assert!(restore(ph, None)
            .unwrap_err()
            .contains("could not be read when it was listed"));
        assert!(restore(ph, Some(&elsewhere)).is_err() && purge(ph).is_err());
        assert_eq!(
            (bytes(&put.entry.path), f.metadata(&put)),
            (b"kept".to_vec(), note)
        );
        assert!(!src.exists() && dir_count(&elsewhere) == 0);
        let readable = f.list().pop().unwrap();
        assert!(readable.can_modify() && readable.identity == put.identity);
        restore(&readable, None).unwrap();
        assert_eq!(bytes(&src), b"kept");

        let put = f.put(&src).unwrap();
        let mut reader = Scripted {
            refused_names: 2,
            ..Scripted::new()
        };
        let listing = list_store_with(&f.store, &mut reader, &mut Identity::read_as).unwrap();
        let [listed] = listing.items.as_slice() else {
            panic!("{:?}", listing.items)
        };
        assert!(listed.entry.path == put.entry.path && listed.can_modify());
        assert_eq!(
            listing.unreadable,
            [UnreadableLocation::Below(f.store.root.clone())]
        );
        assert_eq!(listing.failures.len(), 1);
        let fail = &listing.failures[0];
        assert!(
            fail.contains("2 items in this Trash could not be read")
                && fail.contains("unreadable name"),
            "{fail}"
        );
        assert!(
            fail.lines()
                .any(|l| l == f.store.root.display().to_string())
                && !fail.contains("/proc/self/fd"),
            "{fail}"
        );
    }

    #[test]
    fn raw_names_symlinks_and_permanent_purge_safety() {
        let f = Fixture::new("raw-and-purge");
        let path = f
            .root
            .join(OsString::from_vec(b"line\npercent% space\xff".to_vec()));
        let target = f.root.join("target");
        put_file(&target, b"kept");
        symlink(&target, &path).unwrap();
        let item = f.put(&path).unwrap();
        assert!(path.symlink_metadata().is_err() && item.deleted.len() == 19);
        assert!(fs::read_to_string(&item.info)
            .unwrap()
            .contains("%0Apercent%25%20space%FF"));
        assert_eq!(bytes(&target), b"kept");

        let (mut reader, mut identified) = (Scripted::new(), Vec::new());
        let listing = list_store_with(&f.store, &mut reader, &mut |held, label| {
            identified.push(label.to_owned());
            Identity::read_as(held, label)
        })
        .unwrap();
        assert!(reader.followed.is_empty() && listing.failures.is_empty());
        let [listed] = listing.items.as_slice() else {
            panic!("{:?}", listing.items)
        };
        assert_eq!(
            (&identified[..], &listed.entry.path, &listed.original),
            (
                std::slice::from_ref(&item.entry.path),
                &item.entry.path,
                &Some(path.clone())
            )
        );
        assert!(
            listed.entry.link && listed.can_modify() && listed.entry.kind == files::Kind::Other
        );
        assert_eq!(
            listed.entry.size,
            fs::symlink_metadata(&item.entry.path).unwrap().len()
        );
        restore(listed, None).unwrap();
        assert!(
            fs::read_link(&path).unwrap() == target && !item.info.exists() && f.list().is_empty()
        );

        let item = f.put(&path).unwrap();
        let mut reader = Scripted::new();
        let listing = list_store_with(&f.store, &mut reader, &mut Identity::read_as).unwrap();
        assert!(reader.followed.is_empty());
        purge(&listing.items[0]).unwrap();
        assert!(
            fs::symlink_metadata(&item.entry.path).is_err()
                && !item.info.exists()
                && bytes(&target) == b"kept"
                && f.list().is_empty()
        );

        let dir = f.root.join("folder");
        fs::create_dir(&dir).unwrap();
        put_file(&dir.join("child"), b"recoverable");
        let item = f.put(&dir).unwrap();
        let restricted = crate::test_support::Permissions::set(&item.entry.path, 0o500);
        let item = f.list().pop().unwrap();
        assert!(purge(&item).is_err() && item.info.exists());
        drop(restricted);
        restore(&f.list().pop().unwrap(), None).unwrap();
        assert!(dir.join("child").exists());
    }

    #[test]
    fn mount_discovery_probing_malformed_stores_and_bridge_filtering() {
        use std::io::ErrorKind as EK;
        let f = Fixture::new("mounts");
        let vol = f.root.join("unreadable-volume");
        fs::create_dir(&vol).unwrap();
        fs::create_dir(vol.join(".Trash-1000")).unwrap();
        let restricted = crate::test_support::Permissions::set(&vol, 0o000);
        assert_eq!(
            fs::symlink_metadata(vol.join(".Trash-1000"))
                .unwrap_err()
                .kind(),
            EK::PermissionDenied
        );
        drop(restricted);
        let on_vol = Store {
            root: vol.join(".Trash-1000"),
            base: vol.clone(),
            home: false,
        };
        for (home, kind, matters) in [
            (false, EK::PermissionDenied, false),
            (false, EK::NotFound, false),
            (false, EK::NotADirectory, true),
            (true, EK::PermissionDenied, true),
            (true, EK::NotFound, false),
        ] {
            assert_eq!(
                probe_failure_matters(if home { &f.store } else { &on_vol }, kind),
                matters,
                "{home}:{kind:?}"
            );
        }

        let regular = f.root.join("bound-file");
        put_file(&regular, b"kept mount contents");
        let directory = File::open(&f.root).unwrap();
        let _listener =
            std::os::unix::net::UnixListener::bind(anchored(&directory).join("X0")).unwrap();
        let (socket, good_vol) = (f.root.join("X0"), f.root.join("good-volume"));
        fs::create_dir(&good_vol).unwrap();
        let src = good_vol.join("saved");
        put_file(&src, b"recoverable");
        let item = put_stores(&src, volume_stores(&good_vol).unwrap()).unwrap();
        let listing = list_mounts(Vec::new(), Ok(vec![socket, regular.clone(), good_vol]));
        assert!(
            listing.failures.is_empty() && listing.items.len() == 1,
            "{:?}",
            listing.failures
        );
        assert_eq!(
            (
                listing.items[0].original.as_deref(),
                &listing.items[0].identity
            ),
            (Some(src.as_path()), &item.identity)
        );
        assert_eq!(
            (bytes(&item.entry.path), bytes(&regular)),
            (b"recoverable".to_vec(), b"kept mount contents".to_vec())
        );

        put_file(&f.store.root, b"not a home Trash directory");
        let bad_vol = f.root.join("bad-volume");
        fs::create_dir(&bad_vol).unwrap();
        let bad_store = volume_stores(&bad_vol).unwrap().pop().unwrap();
        put_file(&bad_store.root, b"not a volume Trash directory");
        let listing = list_mounts(vec![f.store.clone()], Ok(vec![bad_vol]));
        assert!(listing.items.is_empty() && listing.failures.len() == 2);
        for root in [&f.store.root, &bad_store.root] {
            let label = root.display().to_string();
            let idx = listing
                .failures
                .iter()
                .position(|s| s.lines().any(|l| l == label))
                .expect("raw location");
            assert!(listing.failure_presentations[idx].message.is_some());
        }
        assert_eq!(bytes(&f.store.root), b"not a home Trash directory");
        assert_eq!(bytes(&bad_store.root), b"not a volume Trash directory");

        let file = f.root.join("file");
        put_file(&file, b"not a directory");
        let unknown = file.join("unresolved");
        assert_eq!(
            fs::metadata(&unknown).unwrap_err().kind(),
            EK::NotADirectory
        );
        let listing = list_mounts(Vec::new(), Ok(vec![unknown.clone()]));
        assert!(
            listing.items.is_empty()
                && listing.failures.len() == 1
                && listing.failures[0].starts_with(&unknown.display().to_string())
        );
        let missing = list_mounts(Vec::new(), Err("mount table unavailable".to_owned().into()));
        assert!(missing.items.is_empty() && missing.failures == ["mount table unavailable"]);

        let table = b"\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
25 22 0:22 / /proc rw,nosuid shared:12 - proc proc rw
40 25 0:35 / /proc/sys/fs/binfmt_misc rw,relatime shared:13 - autofs systemd-1 rw,fd=29
41 40 0:40 / /proc/sys/fs/binfmt_misc rw,relatime shared:14 - binfmt_misc binfmt_misc rw
42 22 0:41 / /mnt/archive rw,relatime shared:15 - autofs systemd-1 rw,fd=31
43 22 0:42 / /run/user/1000/doc rw,nosuid,nodev shared:16 - fuse.portal portal rw,user_id=1000
44 22 0:43 / /run/seeddesk/applications/14-desktop-entry/gvfs rw shared:17 - fuse.gvfsd-fuse gvfsd-fuse rw,user_id=1000
45 22 0:44 / /run/seeddesk/applications/14-desktop-entry/doc rw shared:18 - fuse.portal portal rw,user_id=1000
46 22 0:45 / /home/me/Remote rw shared:19 - fuse.sshfs me@server: rw,user_id=1000
47 22 8:17 / /media/me/USB\\040STICK rw shared:20 - fuseblk /dev/sdb1 rw,user_id=0
48 22 0:46 / /tmp/volume rw shared:21 - tmpfs tmpfs rw
49 22 0:47 / /srv/share rw shared:22 - nfs4 server:/export rw
50 22 0:48 / /unreadable rw shared:23
";
        assert_eq!(
            volumes_for_trash(table),
            [
                "/",
                "/media/me/USB STICK",
                "/proc",
                "/proc/sys/fs/binfmt_misc",
                "/srv/share",
                "/tmp/volume",
                "/unreadable"
            ]
            .map(PathBuf::from),
        );
    }

    #[test]
    fn restore_collisions_missing_parents_metadata_cleanup_and_changed_refusal() {
        let f = Fixture::new("dir-restore");
        let dir = f.root.join("folder");
        fs::create_dir(&dir).unwrap();
        put_file(&dir.join("child"), b"original");
        let item = f.put(&dir).unwrap();
        symlink("absent", &dir).unwrap();
        assert!(restore(&item, None).unwrap_err().contains("replaced"));
        assert_eq!(bytes(&item.entry.path.join("child")), b"original");
        fs::remove_file(&dir).unwrap();
        restore(&item, None).unwrap();
        assert_eq!(bytes(&dir.join("child")), b"original");

        let f = Fixture::new("collisions");
        f.store.open(true).unwrap();
        put_file(&f.store.root.join("files/note"), b"orphan");
        let path = f.root.join("note");
        put_file(&path, b"one");
        let one = f.put(&path).unwrap();
        put_file(&path, b"two");
        let two = f.put(&path).unwrap();
        assert!(
            one.entry.path != two.entry.path
                && bytes(&one.entry.path) == b"one"
                && bytes(&two.entry.path) == b"two"
        );
        assert_eq!(bytes(&f.store.root.join("files/note")), b"orphan");
        let orphan = f.list().into_iter().find(|i| i.original.is_none()).unwrap();
        assert!(orphan.problem.is_some());
        let elsewhere = f.root.join("recovered");
        fs::create_dir(&elsewhere).unwrap();
        assert!(restore(&orphan, None).is_err());
        restore(&orphan, Some(&elsewhere)).unwrap();
        assert_eq!(bytes(&elsewhere.join("note")), b"orphan");

        let f = Fixture::new("missing-parent");
        let parent = f.root.join("gone");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("note");
        put_file(&path, b"kept");
        let item = f.put(&path).unwrap();
        fs::remove_dir(&parent).unwrap();
        assert!(
            restore(&item, None)
                .unwrap_err()
                .contains("Restore to Directory")
                && item.entry.path.exists()
        );
        restore(&item, Some(&f.root)).unwrap();
        assert_eq!(bytes(&f.root.join("note")), b"kept");

        let f = Fixture::new("metadata-permissions");
        let path = f.root.join("note");
        put_file(&path, b"safe");
        f.store.open(true).unwrap();
        let restricted = crate::test_support::Permissions::set(&f.store.root.join("info"), 0o500);
        let res = f.put(&path);
        drop(restricted);
        assert!(res.is_err() && bytes(&path) == b"safe" && f.list().is_empty());

        let item = f.put(&path).unwrap();
        let restricted = crate::test_support::Permissions::set(&f.store.root.join("info"), 0o500);
        let restored = restore(&item, None).unwrap();
        drop(restricted);
        assert_eq!(restored.path, path);
        let prefix = format!(
            "Restored, but could not remove its old Trash metadata.\n{}\n",
            path.display()
        );
        assert!(!restored
            .warning
            .unwrap()
            .strip_prefix(&prefix)
            .expect("prefix")
            .is_empty());
        assert!(bytes(&path) == b"safe" && f.list().is_empty());

        let item = f.put(&path).unwrap();
        put_file(
            &item.info,
            b"[Trash Info]\nPath=/different\nDeletionDate=now\n",
        );
        assert!(restore(&item, None).is_err() && purge(&item).is_err());
        put_file(&item.info, item.info_bytes.as_ref().unwrap());
        put_file(&item.entry.path, b"changed");
        assert!(restore(&item, None).is_err() && purge(&item).is_err());
        restore(&f.list().pop().unwrap(), None).unwrap();
        assert_eq!(bytes(&path), b"changed");
    }

    #[test]
    fn volume_metadata_parsing_store_permissions_and_shared_fallback() {
        let mut f = Fixture::new("volume");
        f.store.home = false;
        let path = f.root.join("note");
        put_file(&path, b"volume");
        let item = f.put(&path).unwrap();
        assert!(fs::read_to_string(&item.info)
            .unwrap()
            .contains("Path=note\n"));
        let mut other = f.store.clone();
        other.base = PathBuf::from("/media/elsewhere");
        assert_eq!(
            parse(&other, item.info_bytes.as_ref().unwrap()).unwrap().0,
            PathBuf::from("/media/elsewhere/note")
        );
        assert!(parse(&other, b"[Trash Info]\nPath=../escape\nDeletionDate=now\n").is_err());
        assert!(parse(&other, b"[Trash Info]\nPath=/absolute\nDeletionDate=now\n").is_err());
        restore(&f.list().pop().unwrap(), None).unwrap();

        let meta = b"[Trash Info]\r\nUnknown=value\r\nPath=first%FF\r\nPath=second\r\nDeletionDate=first-date\r\nDeletionDate=later\r\n";
        assert_eq!(
            parse(&f.store, meta).unwrap(),
            (
                f.root.join(OsString::from_vec(b"first\xff".to_vec())),
                "first-date".into()
            )
        );
        for raw in [b"%".as_slice(), b"%00", b"%XX", b"../escape", b"a/../b"] {
            assert!(decode(raw).is_err());
        }

        let f = Fixture::new("store-perms");
        let path = f.root.join("note");
        put_file(&path, b"safe");
        let outside = f.root.join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &f.store.root).unwrap();
        assert!(f.put(&path).is_err() && path.exists() && dir_count(&outside) == 0);
        fs::remove_file(&f.store.root).unwrap();
        f.store.open(true).unwrap();
        assert_eq!(fs::metadata(&f.store.root).unwrap().mode() & 0o777, 0o700);
        fs::set_permissions(&f.store.root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(f.list().is_empty());
        fs::set_permissions(&f.store.root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(f.put(&path).is_err() && path.exists());

        let f = Fixture::new("volume-shared");
        let shared = f.root.join(".Trash");
        fs::create_dir(&shared).unwrap();
        assert_eq!(volume_stores(&f.root).unwrap().len(), 1);
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        let stores = volume_stores(&f.root).unwrap();
        assert!(stores.len() == 2 && stores[0].root.starts_with(&shared));
        stores[0].open(true).unwrap();
        let info = stores[0].root.join("info");
        let restricted = crate::test_support::Permissions::set(&info, 0o500);
        let src = f.root.join("note");
        put_file(&src, b"kept");
        let res = put_stores(&src, stores.clone());
        drop(restricted);
        let item = res.unwrap();
        assert!(item.store == stores[1] && dir_count(&info) == 0);
        restore(&item, None).unwrap();
        assert_eq!(bytes(&src), b"kept");
        assert!(put_stores(&stores[0].root, stores.clone()).is_err() && stores[0].root.exists());
        fs::remove_dir_all(&shared).unwrap();
        symlink(&f.store.root, &shared).unwrap();
        assert_eq!(volume_stores(&f.root).unwrap().len(), 1);
        assert_eq!(
            crate::filesystem_scope::unescape_mount(b"/media/a\\040b\\134c"),
            b"/media/a b\\c"
        );
    }
}

#[cfg(test)]
#[path = "trash_storage_tests.rs"]
mod storage_tests;

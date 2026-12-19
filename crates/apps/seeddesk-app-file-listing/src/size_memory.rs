//! Non-authoritative folder-size cache (>= REMEMBERED_ITEMS) kept in owner-only, non-symlink,
//! bounded cache files; never writes to removable drives.
//! Drives isolate by UUID+mount (ephemeral/network stay in memory; max KEPT_DRIVES on disk) so UUID
//! collisions only affect transient re-walk estimates.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use seeddesk_app_storage::saved;
use seeddesk_filesystem::mounts::{MountIdentity, MountTable};

/// How many files and folders a folder must hold before its total is kept.
/// A fixed count, so whether a folder is remembered is the same on every
/// machine and every run, whatever the disk was doing at the time.
pub const REMEMBERED_ITEMS: u64 = 1_000;

/// The most folders one drive keeps. Far more than a person opens; past it
/// the totals learned longest ago go first, the deepest of them before the
/// folders above them.
const KEPT_PER_DRIVE: usize = 20_000;

/// The most drives besides the home drive that keep their totals in the
/// cache. Past it, the files written longest ago go first.
const KEPT_DRIVES: usize = 32;

/// The largest file that is read or written. A drive's totals stay far below
/// it; a file beyond it was not written by this and is not worth the memory.
const LARGEST_FILE: u64 = 16 * 1024 * 1024;

/// The largest total read back. No folder holds this much, so a larger one
/// was not written by this.
const LARGEST_TOTAL: u64 = 1 << 50;

/// How far apart writes are kept while one page of folders is still being
/// walked. The end of the page writes what is left.
const WRITES_APART: Duration = Duration::from_secs(5);

/// What the file a drive's totals are kept in begins with, which is also its
/// version: a file that does not begin with exactly this is not read.
const MAGIC: &[u8] = b"SeedDesk folder sizes 1\n";

/// The home drive's file, inside the cache folder.
const FILE: &str = "sizes";

/// The folder beside it holding one file for each other drive.
const DRIVES: &str = "drives";

const UUIDS: &str = "/dev/disk/by-uuid";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remembered {
    pub bytes: u64,
    pub items: u64,
}

/// One folder a walk finished adding up, below the folder it was asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Learned {
    pub path: PathBuf,
    pub bytes: u64,
    pub items: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Walk {
    /// Every folder below it was walked: what it found is now everything
    /// known about the folder and what is inside it.
    Finished {
        bytes: u64,
        items: u64,
    },
    /// The window moved on before the walk finished. The folders it did
    /// finish are still worth knowing; nothing else is learned or forgotten.
    Abandoned,
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    pub home: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub uid: u32,
}

impl Places {
    fn of_session() -> Self {
        Self {
            home: crate::homes::session_home(),
            cache: crate::homes::Home::Cache
                .app_directory("seeddesk-file-explorer")
                .map(|directory| directory.join("folder-sizes")),
            uid: rustix::process::getuid().as_raw(),
        }
    }
}

type Mounts = Box<dyn Fn() -> Option<MountTable> + Send + Sync>;

/// Which mount a path is on, asked of the path itself. A device number does
/// not say: Btrfs gives every subvolume one the mount table never names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MountSeen {
    /// The identity the mount table lists, which a later mount may be given.
    pub id: u64,
    /// The identity no later mount is given, where the kernel has one.
    pub unique: Option<u64>,
}

type MountOf = Box<dyn Fn(&Path) -> Option<MountSeen> + Send + Sync>;

type DriveName = Box<dyn Fn(&MountIdentity) -> Option<String> + Send + Sync>;

fn mount_of(path: &Path) -> Option<MountSeen> {
    use rustix::fs::{statx, AtFlags, StatxFlags, CWD};
    // STATX_MNT_ID_UNIQUE, which a kernel without it leaves unanswered.
    const UNIQUE: StatxFlags = StatxFlags::from_bits_retain(0x4000);
    let asked = |what: StatxFlags| {
        let seen = statx(
            CWD,
            path,
            AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
            what,
        )
        .ok()?;
        (seen.stx_mask & what.bits() != 0).then_some(seen.stx_mnt_id)
    };
    Some(MountSeen {
        id: asked(StatxFlags::MNT_ID)?,
        unique: asked(UNIQUE),
    })
}

pub struct SizeMemory {
    places: Places,
    mounts: Mounts,
    mount_of: MountOf,
    drive_name: DriveName,
    today: fn() -> u32,
    kept: usize,
    kept_drives: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    drives: HashMap<DriveKey, Drive>,
    /// When the oldest change not yet written down was learned.
    waiting_since: Option<Instant>,
}

/// One mounted drive, told apart from a later one mounted at the same place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DriveKey {
    mount: MountSeen,
    device: Vec<u8>,
    top: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Keeping {
    /// In this file in the cache, readable by its owner alone.
    File(PathBuf),
    Memory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Record {
    bytes: u64,
    items: u64,
    /// The day it was learned, counted from 1970.
    day: u32,
}

/// Which file was read, so another window's write is noticed and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    modified: i64,
    modified_nanoseconds: i64,
}

struct Drive {
    keeping: Keeping,
    /// Paths relative to the drive's top; the top itself is the empty path.
    records: BTreeMap<PathBuf, Record>,
    /// What this process changed since it last wrote, applied again over
    /// whatever another process wrote meanwhile.
    pending: BTreeMap<PathBuf, Option<Record>>,
    read: Option<Option<Stamp>>,
}

struct Located {
    key: DriveKey,
    mount: MountIdentity,
    home: bool,
    relative: PathBuf,
    /// Whether a folder is really there, rather than a link, a file or
    /// nothing.
    directory: bool,
}

impl SizeMemory {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<SizeMemory> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            Self::new(
                Places::of_session(),
                Box::new(|| MountTable::read_current().ok()),
                Box::new(mount_of),
                Box::new(|mount| drive_name(mount, Path::new(UUIDS))),
                today,
            )
        })
    }

    pub fn new(
        places: Places,
        mounts: Mounts,
        mount_of: MountOf,
        drive_name: DriveName,
        today: fn() -> u32,
    ) -> Self {
        Self {
            places,
            mounts,
            mount_of,
            drive_name,
            today,
            kept: KEPT_PER_DRIVE,
            kept_drives: KEPT_DRIVES,
            state: Mutex::default(),
        }
    }

    #[cfg(test)]
    fn keeping_at_most(mut self, kept: usize) -> Self {
        self.kept = kept;
        self
    }

    #[cfg(test)]
    fn keeping_drives_at_most(mut self, kept: usize) -> Self {
        self.kept_drives = kept;
        self
    }

    /// What is remembered of each of these folders, in the same order. A link
    /// to a folder is a small thing of its own, and has nothing remembered.
    pub fn recall(&self, paths: &[PathBuf]) -> Vec<Option<Remembered>> {
        let Some(table) = (self.mounts)() else {
            return vec![None; paths.len()];
        };
        let home = self.home_mount(&table);
        let mut state = self.state();
        paths
            .iter()
            .map(|path| {
                let located = self.locate(&table, home, path)?;
                if !located.directory {
                    return None;
                }
                let drive = state
                    .drives
                    .entry(located.key.clone())
                    .or_insert_with(|| Drive::new(self.keeping(&located)));
                drive.refresh(self.places.uid);
                drive
                    .records
                    .get(&located.relative)
                    .map(|record| Remembered {
                        bytes: record.bytes,
                        items: record.items,
                    })
            })
            .collect()
    }

    /// Take in what one walk of `root` found: `found` are the folders below
    /// it that it finished adding up. Nothing is written until
    /// [`SizeMemory::settle`].
    pub fn learned(&self, root: &Path, walk: Walk, found: &[Learned], now: Instant) {
        let Some(table) = (self.mounts)() else {
            return;
        };
        let home = self.home_mount(&table);
        let Some(located) = self.locate(&table, home, root) else {
            return;
        };
        let day = (self.today)();
        let mut learned = BTreeMap::new();
        let mut keep = |path: PathBuf, bytes: u64, items: u64| {
            if items >= REMEMBERED_ITEMS && bytes <= LARGEST_TOTAL {
                learned.insert(path, Record { bytes, items, day });
            }
        };
        if let Walk::Finished { bytes, items } = walk {
            keep(located.relative.clone(), bytes, items);
        }
        for folder in found {
            if let Ok(below) = folder.path.strip_prefix(root) {
                keep(located.relative.join(below), folder.bytes, folder.items);
            }
        }
        let mut state = self.state();
        let drive = state
            .drives
            .entry(located.key.clone())
            .or_insert_with(|| Drive::new(self.keeping(&located)));
        drive.refresh(self.places.uid);
        if !matches!(walk, Walk::Abandoned) {
            drive.forget_below(&located.relative, &learned);
        }
        for (path, record) in learned {
            // Walking a folder that has not changed writes nothing.
            if drive.records.get(&path) != Some(&record) {
                drive.set(path, Some(record));
            }
        }
        drive.evict(self.kept);
        if !drive.pending.is_empty() {
            state.waiting_since.get_or_insert(now);
        }
    }

    /// Write down what was learned: at once when there is nothing left to
    /// walk, and otherwise only when the last change has waited long enough,
    /// so a page of large folders is not a write for each of them.
    pub fn settle(&self, idle: bool, now: Instant) {
        let mut state = self.state();
        let Some(since) = state.waiting_since else {
            return;
        };
        if !idle && now.saturating_duration_since(since) < WRITES_APART {
            return;
        }
        state.waiting_since = None;
        let mut wrote_a_drive = false;
        for drive in state.drives.values_mut() {
            wrote_a_drive |= drive.persist(self.kept, self.places.uid) && !drive.home();
        }
        // A drive no longer mounted there was written down above; what is
        // mounted there now is another drive, found again by its own name.
        state
            .drives
            .retain(|key, _| (self.mount_of)(&key.top) == Some(key.mount));
        if let Some(cache) = self.places.cache.as_ref().filter(|_| wrote_a_drive) {
            forget_oldest_drives(&cache.join(DRIVES), self.kept_drives);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn home_mount(&self, table: &MountTable) -> Option<u64> {
        let home = fs::canonicalize(self.places.home.as_ref()?).ok()?;
        table.mount_for(&home).ok().map(|mount| mount.id)
    }

    /// Resolves ancestor symlinks so a link into another mount (e.g. home -> USB) attributes to the
    /// target drive, never the link's parent drive.
    /// Does not follow path itself, matching walks where a symlink is counted as a link rather than
    /// its target.
    fn locate(&self, table: &MountTable, home: Option<u64>, path: &Path) -> Option<Located> {
        let resolved = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => fs::canonicalize(parent).ok()?.join(name),
            (None, None) => path.to_path_buf(),
            _ => return None,
        };
        let data = fs::symlink_metadata(&resolved);
        // A folder that is gone was on the mount of the folder it was in.
        let seen = match &data {
            Ok(_) => (self.mount_of)(&resolved)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (self.mount_of)(resolved.parent()?)?
            }
            Err(_) => return None,
        };
        let mount = table.mount_for(&resolved).ok()?;
        if mount.id != seen.id {
            return None;
        }
        let relative = resolved
            .strip_prefix(&mount.mount_point)
            .ok()?
            .to_path_buf();
        Some(Located {
            key: DriveKey {
                mount: seen,
                device: mount.device.clone(),
                top: mount.mount_point.clone(),
            },
            mount: mount.clone(),
            home: home == Some(mount.id),
            relative,
            directory: data.is_ok_and(|data| data.is_dir()),
        })
    }

    /// Where a drive's totals are kept. Asked once for each mounted drive.
    fn keeping(&self, located: &Located) -> Keeping {
        let Some(cache) = self.places.cache.as_ref() else {
            return Keeping::Memory;
        };
        if located.home {
            return Keeping::File(cache.join(FILE));
        }
        let mount = &located.mount;
        if mount.root_deleted {
            return Keeping::Memory;
        }
        match mount.fs_type.as_slice() {
            // Drives of one's own, and drives made to be carried between
            // machines.
            b"ext2" | b"ext3" | b"ext4" | b"btrfs" | b"xfs" | b"f2fs" | b"bcachefs" | b"zfs"
            | b"jfs" | b"reiserfs" | b"nilfs2" | b"vfat" | b"msdos" | b"exfat" | b"ntfs"
            | b"ntfs3" | b"fuseblk" => {}
            // Network places, storage that vanishes with the machine, and
            // anything not known to be a drive.
            _ => return Keeping::Memory,
        }
        (self.drive_name)(mount).map_or(Keeping::Memory, |name| {
            Keeping::File(cache.join(DRIVES).join(name))
        })
    }
}

/// Names a drive by its filesystem UUID (from uuids) plus mounted root/subvolume so separate Btrfs
/// subvolumes stay distinct.
/// Returns None when the filesystem has no listed UUID.
fn drive_name(mount: &MountIdentity, uuids: &Path) -> Option<String> {
    let device = std::str::from_utf8(&mount.device)
        .ok()
        .and_then(|device| device.split_once(':'))
        .and_then(|(major, minor)| {
            Some(rustix::fs::makedev(
                major.parse().ok()?,
                minor.parse().ok()?,
            ))
        });
    let source = Path::new(OsStr::from_bytes(&mount.source));
    let source = source
        .is_absolute()
        .then(|| fs::canonicalize(source).ok())
        .flatten();
    let plain = |uuid: &str| {
        (1..=64).contains(&uuid.len())
            && uuid
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    // A Btrfs mount shows a device number of its own, so the device the
    // mount names is asked as well.
    let same = |path: &Path| {
        device.is_some_and(|device| {
            fs::metadata(path)
                .is_ok_and(|data| data.file_type().is_block_device() && data.rdev() == device)
        }) || source
            .as_ref()
            .is_some_and(|source| fs::canonicalize(path).is_ok_and(|path| path == *source))
    };
    let uuid = fs::read_dir(uuids)
        .ok()?
        .flatten()
        .take(4_096)
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .find(|(uuid, path)| plain(uuid) && same(path))?
        .0;
    let mut name = format!("{uuid}.");
    for byte in mount.root.as_os_str().as_bytes() {
        let _ = write!(name, "{byte:02x}");
    }
    (name.len() <= 200).then_some(name)
}

fn forget_oldest_drives(directory: &Path, kept: usize) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        // What is being written has a name of its own beginning with a dot.
        .filter(|entry| !entry.file_name().as_bytes().starts_with(b"."))
        .filter_map(|entry| {
            let data = entry.metadata().ok()?;
            data.is_file()
                .then(|| Some((data.modified().ok()?, entry.path())))
                .flatten()
        })
        .collect();
    if files.len() <= kept {
        return;
    }
    files.sort();
    let gone = files.len() - kept;
    for (_, file) in files.into_iter().take(gone) {
        let _ = fs::remove_file(file);
    }
}

impl Drive {
    fn new(keeping: Keeping) -> Self {
        Self {
            keeping,
            records: BTreeMap::new(),
            pending: BTreeMap::new(),
            read: None,
        }
    }

    /// Read the drive's file again when it is not the one last read, keeping
    /// this process's own changes on top of it.
    fn refresh(&mut self, uid: u32) {
        let Keeping::File(file) = &self.keeping else {
            return;
        };
        if !trusted(file, uid) {
            self.keeping = Keeping::Memory;
            return;
        }
        let stamp = stamp(file);
        if self.read == Some(stamp) {
            return;
        }
        self.records = read(file).map(|bytes| decode(&bytes)).unwrap_or_default();
        for (path, change) in &self.pending {
            match change {
                Some(record) => self.records.insert(path.clone(), *record),
                None => self.records.remove(path),
            };
        }
        self.read = Some(stamp);
    }

    fn set(&mut self, path: PathBuf, record: Option<Record>) {
        match record {
            Some(record) => self.records.insert(path.clone(), record),
            None => self.records.remove(&path),
        };
        if matches!(self.keeping, Keeping::File(_)) {
            self.pending.insert(path, record);
        }
    }

    fn forget_below(&mut self, relative: &Path, kept: &BTreeMap<PathBuf, Record>) {
        let below: Vec<PathBuf> = self
            .records
            .range(relative.to_path_buf()..)
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(relative))
            .filter(|path| !kept.contains_key(*path))
            .cloned()
            .collect();
        for path in below {
            self.set(path, None);
        }
    }

    /// Drop what is past the limits: the oldest first, the deepest of them
    /// before the folders above them.
    fn evict(&mut self, kept: usize) {
        let mut size: u64 = self.records.keys().map(|path| written(path)).sum();
        if self.records.len() <= kept && size <= LARGEST_FILE {
            return;
        }
        let mut order: Vec<_> = self
            .records
            .iter()
            .map(|(path, record)| {
                (
                    record.day,
                    std::cmp::Reverse(path.components().count()),
                    path.clone(),
                )
            })
            .collect();
        order.sort();
        for (_, _, path) in order {
            if self.records.len() <= kept && size <= LARGEST_FILE {
                break;
            }
            size -= written(&path);
            self.set(path, None);
        }
    }

    fn home(&self) -> bool {
        matches!(&self.keeping, Keeping::File(file) if file.file_name() == Some(OsStr::new(FILE)))
    }

    /// Write what changed down, or take the file away when nothing is left.
    /// Answers whether a file was written.
    fn persist(&mut self, kept: usize, uid: u32) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        // Another window may have written since this one read.
        self.refresh(uid);
        self.evict(kept);
        self.pending.clear();
        let Keeping::File(file) = self.keeping.clone() else {
            return false;
        };
        let written = if self.records.is_empty() {
            match fs::remove_file(&file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(()),
                _ => {
                    // Only goes when it holds nothing else.
                    if let Some(directory) = file.parent() {
                        let _ = fs::remove_dir(directory);
                    }
                    Ok(false)
                }
            }
        } else {
            saved::write_whole(
                &file,
                &encode(&self.records),
                saved::Format::unversioned(0).owner_only(),
            )
            .map(|()| true)
            .map_err(|_| ())
        };
        match written {
            Ok(wrote) => {
                self.read = Some(stamp(&file));
                wrote
            }
            // A file that cannot be written keeps what was learned for as
            // long as File Explorer runs, and is not tried again.
            Err(()) => {
                self.keeping = Keeping::Memory;
                false
            }
        }
    }
}

/// Whether the folder the totals are kept in, and the file in it, are what
/// this writes or are not there yet: a link in place of either could lead a
/// write anywhere, and somebody else's folder is not ours.
fn trusted(file: &Path, uid: u32) -> bool {
    let absent = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    let Some(directory) = file.parent() else {
        return false;
    };
    match fs::symlink_metadata(directory) {
        Ok(data) if !data.is_dir() || data.uid() != uid => return false,
        Ok(_) => {}
        Err(error) => return absent(&error),
    }
    match fs::symlink_metadata(file) {
        Ok(data) => data.is_file(),
        Err(error) => absent(&error),
    }
}

/// The file's bytes, when it is a real file of a size this could have
/// written.
fn read(file: &Path) -> Option<Vec<u8>> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags.bits()).ok()?)
        .open(file)
        .ok()?;
    if opened.metadata().ok()?.len() > LARGEST_FILE {
        return None;
    }
    saved::read_regular_file(opened).ok()
}

fn stamp(file: &Path) -> Option<Stamp> {
    let data = fs::symlink_metadata(file).ok()?;
    Some(Stamp {
        device: data.dev(),
        inode: data.ino(),
        length: data.len(),
        modified: data.mtime(),
        modified_nanoseconds: data.mtime_nsec(),
    })
}

fn today() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u32::try_from(since.as_secs() / 86_400).unwrap_or(u32::MAX)
        })
}

/// How much of the file one folder takes.
fn written(path: &Path) -> u64 {
    24 + path.as_os_str().len() as u64
}

/// The magic line, then for each folder its bytes, its items, the day it was
/// learned, the length of its path and the path's own bytes, all little
/// endian. Paths keep their exact bytes, whatever their encoding.
fn encode(records: &BTreeMap<PathBuf, Record>) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    for (path, record) in records {
        let name = path.as_os_str().as_bytes();
        let Ok(length) = u32::try_from(name.len()) else {
            continue;
        };
        bytes.extend_from_slice(&record.bytes.to_le_bytes());
        bytes.extend_from_slice(&record.items.to_le_bytes());
        bytes.extend_from_slice(&record.day.to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(name);
    }
    bytes
}

/// What [`encode`] wrote. A file that is not one is nothing remembered, and
/// the next write replaces it; a path that could lead off the drive is left
/// out.
fn decode(bytes: &[u8]) -> BTreeMap<PathBuf, Record> {
    let mut records = BTreeMap::new();
    let Some(mut rest) = bytes.strip_prefix(MAGIC) else {
        return records;
    };
    fn take<'a>(rest: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
        if rest.len() < count {
            return None;
        }
        let (taken, left) = rest.split_at(count);
        *rest = left;
        Some(taken)
    }
    while !rest.is_empty() {
        let read = (|| {
            let bytes = u64::from_le_bytes(take(&mut rest, 8)?.try_into().ok()?);
            let items = u64::from_le_bytes(take(&mut rest, 8)?.try_into().ok()?);
            let day = u32::from_le_bytes(take(&mut rest, 4)?.try_into().ok()?);
            let length = u32::from_le_bytes(take(&mut rest, 4)?.try_into().ok()?);
            let name = take(&mut rest, usize::try_from(length).ok()?)?;
            Some((
                PathBuf::from(OsStr::from_bytes(name)),
                Record { bytes, items, day },
            ))
        })();
        let Some((path, record)) = read else {
            return BTreeMap::new();
        };
        if record.items >= REMEMBERED_ITEMS
            && record.bytes <= LARGEST_TOTAL
            && path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            records.insert(path, record);
        }
    }
    records
}

#[cfg(test)]
#[path = "size_memory_tests.rs"]
mod tests;

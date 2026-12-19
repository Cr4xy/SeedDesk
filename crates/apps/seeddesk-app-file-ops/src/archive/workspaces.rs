//! Which workspaces are in use, so that one a run left behind can be removed.
//!
//! An archive operation, and a move between filesystems, works in a hidden
//! directory beside its destination — `.seeddesk-extract-<token>`,
//! `.seeddesk-compress-<token>` or `.seeddesk-transfer-<token>` — and removes
//! it when it ends, however it ends — unless its process never gets to: killed,
//! crashed, or its machine lost power. So before that directory is made, the
//! operation writes where it will be into a leased [`WorkDirectory`] of this
//! account's own, below [`records`], and holds the lease until the directory
//! is gone again.
//!
//! The kernel ends a lease's lock with the last process holding it, whatever
//! ended that process. A record whose lease is held therefore belongs to a run
//! that is still going, in whichever process, window or PID namespace it is
//! and however its process ID has been reused since; one whose lease is free
//! belongs to a run that is over. [`remove_leftovers`] removes the workspace
//! of every abandoned record, then the record.
//!
//! A leftover is removed only when it is the very directory its run made: a
//! real directory, not a link, owned by this account, with a workspace's name
//! and the device, inode and, where its filesystem keeps one, birth time
//! written into its record before anything was put in it, removed only while
//! its name still names the directory looked at. Where there is a birth time,
//! the device number may have changed since, because encrypted drives and
//! Btrfs can get another one at each start; without a birth time the parent's
//! device and inode must also match. A mount point whose drive is away keeps
//! the record for when it is back, and a record without the workspace's
//! identity lets only an empty directory go. Its own folders are made
//! accessible first, so an archive's read-only folders do not keep it.
//!
//! FAT and exFAT number every folder but the top one anew each time it is
//! loaded, so after the drive was away no recorded number names anything.
//! There the recorded path and the 128-bit random name decide; their mount
//! gives every folder the same owner and permissions, so an account that
//! could put another folder under the name could delete that folder itself.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags, StatxFlags};
use seeddesk_atomic_file::Permissions;

use crate::lock::LockPurpose;
use crate::work_directory::{self, WorkDirectory};

const PURPOSE: LockPurpose = LockPurpose::named("archive_workspace");

const PURPOSES: [&str; 3] = ["extract", "compress", "transfer"];

const WORKSPACE: &str = "workspace";

/// The file in a record that names the device and inode of the directory
/// the workspace is made in.
const PARENT: &str = "parent";

/// The file in a record that names the workspace's own device, inode and,
/// where its filesystem keeps one, birth time: written once the run made
/// and accepted the workspace, before anything is put in it.
const MADE: &str = "made";

/// statfs(2) magic for FAT (msdos/vfat) and exFAT, which reassign subdir inodes on remount.
const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
const EXFAT_SUPER_MAGIC: u64 = 0x2011_bab0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Made {
    device: u64,
    inode: u64,
    birth: Option<(i64, u32)>,
}

impl Made {
    fn of(held: impl AsFd, metadata: &fs::Metadata) -> Self {
        let birth = rustix::fs::statx(held, "", AtFlags::EMPTY_PATH, StatxFlags::BTIME)
            .ok()
            .filter(|stx| stx.stx_mask & StatxFlags::BTIME.bits() != 0)
            .map(|stx| (stx.stx_btime.tv_sec, stx.stx_btime.tv_nsec));
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            birth,
        }
    }

    fn to_record(self) -> String {
        match self.birth {
            Some((seconds, nanoseconds)) => {
                format!("{} {} {seconds} {nanoseconds}", self.device, self.inode)
            }
            None => format!("{} {}", self.device, self.inode),
        }
    }

    fn from_record(contents: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(contents).ok()?;
        let mut parts = text.split(' ');
        let device = parse_u64(parts.next()?)?;
        let inode = parse_u64(parts.next()?)?;
        let birth = match (parts.next(), parts.next(), parts.next()) {
            (None, None, None) => None,
            (Some(seconds), Some(nanoseconds), None) => {
                Some((parse_i64(seconds)?, parse_u32(nanoseconds)?))
            }
            _ => return None,
        };
        Some(Self {
            device,
            inode,
            birth,
        })
    }
}

fn parse_u64(part: &str) -> Option<u64> {
    (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
}

fn parse_u32(part: &str) -> Option<u32> {
    (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
}

fn parse_i64(part: &str) -> Option<i64> {
    let digits = part.strip_prefix('-').unwrap_or(part);
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
}

/// The longest record read back. A record holds one path, which no
/// filesystem lets be this long; anything longer was not written here.
const MAXIMUM_RECORD_BYTES: u64 = 64 * 1024;

/// Where this account's workspace records live. Test builds isolate theirs under a private test
/// directory so tests never read or delete real session records.
pub(crate) fn records() -> Option<PathBuf> {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        crate::homes::Home::State
            .app_directory("seeddesk-file-explorer")
            .map(|directory| directory.join("archive-workspaces"))
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        Some(crate::test_scratch_root("archive-workspace-records"))
    }
}

/// A run's claim on the workspace it is about to make. Dropping it removes
/// the record, for a workspace that is gone; [`Claim::keep`] leaves the
/// record for a workspace that may still be there.
pub(crate) struct Claim {
    record: WorkDirectory,
    /// The directory the workspace is made in, held as the run reached it.
    parent: File,
    name: OsString,
    workspace: PathBuf,
    made: Option<Made>,
    /// Whether what had the name after making it was refused as not the
    /// workspace this claim made.
    refused: bool,
}

impl Claim {
    /// Claims and records a new workspace for `purpose` in `parent`. The record is complete,
    /// flushed, and leased before return; the workspace itself is not made yet.
    #[cfg(test)]
    pub(crate) fn new(records: &Path, purpose: &str, parent: &Path) -> io::Result<Self> {
        let held = File::from(rustix::fs::open(
            parent,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        Self::in_folder(records, purpose, held, parent)
    }

    /// Claims and records a new workspace in the held `folder` fd regardless of path drift; the
    /// record is complete, flushed, and leased before creation. `parent_path` is only for recording
    /// and must be reopenable by a later process.
    pub(crate) fn in_folder(
        records: &Path,
        purpose: &str,
        folder: File,
        parent_path: &Path,
    ) -> io::Result<Self> {
        debug_assert!(PURPOSES.contains(&purpose));
        let parent_identity = identity(&folder.metadata()?);
        let record = WorkDirectory::create(records, PURPOSE)?;
        let name = OsString::from(format!(".seeddesk-{purpose}-{}", token()?));
        let workspace = parent_path.join(&name);
        for (file, contents) in [
            (
                PARENT,
                format!("{} {}", parent_identity.0, parent_identity.1).into_bytes(),
            ),
            (WORKSPACE, workspace.as_os_str().as_bytes().to_vec()),
        ] {
            let written = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(record.path().join(file))?;
            (&written).write_all(&contents)?;
            written.sync_all()?;
        }
        // fsync record, its dir, and parent records dir before creating the workspace so a crash
        // never orphans it.
        File::open(record.path())?.sync_all()?;
        File::open(records)?.sync_all()?;
        Ok(Self {
            record,
            parent: folder,
            name,
            workspace,
            made: None,
            refused: false,
        })
    }

    pub(crate) fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Creates an empty, owner-only workspace in the held parent (no symlink follow) to block
    /// directory-swap races; on FAT/exFAT/NTFS falls back to checking the mount is not
    /// world-writable, and refuses world-writable mounts. Caller checks `Claim::may_hold_workspace`
    /// on error to know whether the record must stay.
    pub(super) fn make(&mut self) -> io::Result<File> {
        self.make_with(|| {}, Some(|held| Permissions::of(held)))
    }

    /// Variant of `Claim::make` for FAT/exFAT/NTFS mounts where owner-only mode cannot be required.
    /// Still only accepts an empty directory reached without following a symlink.
    pub(crate) fn make_on_any_filesystem(&mut self) -> io::Result<File> {
        self.make_with(|| {}, None)
    }

    /// Creates the workspace using `private` to verify permissions when required. Records the
    /// accepted workspace's identity while still empty before returning it.
    fn make_with(
        &mut self,
        between: impl FnOnce(),
        private: Option<fn(&File) -> io::Result<Permissions>>,
    ) -> io::Result<File> {
        rustix::fs::mkdirat(&self.parent, &self.name, Mode::from_raw_mode(0o700))?;
        between();
        let opened = File::from(rustix::fs::openat(
            &self.parent,
            &self.name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let metadata = opened.metadata()?;
        let empty = fs::read_dir(format!(
            // descriptor-path: in-process lists this process's own held directory
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&opened)
        ))?
        .next()
        .is_none();
        let owner = metadata.uid() == rustix::process::geteuid().as_raw();
        let protected = match private {
            None => Ok(true),
            Some(_) if metadata.mode() & 0o7777 == 0o700 => Ok(true),
            Some(permissions) => permissions(&opened).and_then(|kept| match kept {
                // Where modes are kept, only exactly owner-only will do.
                Permissions::Kept => Ok(false),
                Permissions::SetByMount => kept.private(&metadata),
            }),
        };
        let protected = match protected {
            Ok(protected) => protected,
            Err(error) => {
                // Nothing private can be made here. The empty directory just
                // made goes again, and with it the record; one that cannot be
                // removed keeps its record for a later start to remove.
                self.refused = empty && self.discard_empty(&metadata);
                return Err(error);
            }
        };
        if (private.is_some() && !(owner && protected)) || !empty {
            self.refused = true;
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "something other than the new workspace took its name",
            ));
        }
        let made = Made::of(&opened, &metadata);
        let record_made = || -> io::Result<()> {
            let written = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(self.record.path().join(MADE))?;
            (&written).write_all(made.to_record().as_bytes())?;
            written.sync_all()?;
            File::open(self.record.path())?.sync_all()
        };
        if let Err(error) = record_made() {
            // The workspace is still empty; remove it while its name still
            // names it, and keep the record only if it could not be removed.
            self.refused = self.discard_empty(&metadata);
            return Err(error);
        }
        self.made = Some(made);
        Ok(opened)
    }

    fn discard_empty(&self, metadata: &fs::Metadata) -> bool {
        rustix::fs::statat(&self.parent, &self.name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|named| (named.st_dev, named.st_ino) == identity(metadata))
            && rustix::fs::unlinkat(&self.parent, &self.name, AtFlags::REMOVEDIR).is_ok()
    }

    /// Whether the workspace may exist, so that its record must stay for a
    /// later removal: neither certainly never made nor refused as not it.
    pub(crate) fn may_hold_workspace(&self) -> bool {
        !self.refused
            && !matches!(
                rustix::fs::statat(&self.parent, &self.name, AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            )
    }

    pub(crate) fn remove(&self) -> Result<(), seeddesk_filesystem::remove::Error> {
        let Some(made) = self.made else {
            return Ok(());
        };
        seeddesk_filesystem::remove::remove_own_directory_at(
            self.parent.as_fd(),
            &self.name,
            &self.workspace,
            (made.device, made.inode),
        )
    }

    /// End the claim and keep the record, for a workspace that could not be
    /// removed now: the next File Explorer removes it.
    pub(crate) fn keep(self) {
        self.record.keep();
    }
}

fn identity(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

fn token() -> io::Result<String> {
    let mut random = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn is_workspace_name(name: &[u8]) -> bool {
    PURPOSES.iter().any(|purpose| {
        name.strip_prefix(format!(".seeddesk-{purpose}-").as_bytes())
            .is_some_and(|token| {
                token.len() == 32
                    && token
                        .iter()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
            })
    })
}

fn kind_numbers_anew(kind: u64) -> bool {
    matches!(kind, MSDOS_SUPER_MAGIC | EXFAT_SUPER_MAGIC)
}

/// Whether the filesystem `held` is on gives a folder a new inode number each
/// time the kernel loads it, so that no recorded number outlives a mount: FAT
/// and exFAT.
fn numbers_anew(held: BorrowedFd<'_>) -> io::Result<bool> {
    Ok(u64::try_from(rustix::fs::fstatfs(held)?.f_type).is_ok_and(kind_numbers_anew))
}

#[derive(Debug, PartialEq, Eq)]
enum Leftover {
    /// The record names no workspace: its run ended before it finished
    /// writing it, so it never made one.
    Unwritten,
    /// The record names its folder by a descriptor of the process that wrote
    /// it, which no later process reaches.
    Descriptor,
    Workspace {
        parent: PathBuf,
        name: OsString,
    },
}

fn leftover(contents: Vec<u8>) -> Leftover {
    let path = PathBuf::from(OsString::from_vec(contents));
    if path.starts_with("/proc") {
        return Leftover::Descriptor;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if path.is_absolute() && is_workspace_name(name.as_bytes()) => {
            Leftover::Workspace {
                parent: parent.to_owned(),
                name: name.to_owned(),
            }
        }
        _ => Leftover::Unwritten,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Removal {
    /// It is gone, or was never a workspace: the record can go.
    Done,
    /// It cannot be reached now — a drive that is not attached, a share not
    /// connected — or could not be removed: keep the record and try again
    /// next time.
    Later,
}

fn remove_held_workspace(
    parent_fd: BorrowedFd<'_>,
    name: &OsString,
    parent: &Path,
    expected: (u64, u64),
) -> Removal {
    match seeddesk_filesystem::remove::remove_own_directory_at(
        parent_fd,
        name.as_os_str(),
        &parent.join(name),
        expected,
    ) {
        Ok(()) => Removal::Done,
        Err(_) => Removal::Later,
    }
}

fn remove_workspace(
    parent: &Path,
    recorded: (u64, u64),
    made: Option<Made>,
    name: &OsString,
    anew: impl Fn(BorrowedFd<'_>) -> io::Result<bool>,
) -> Removal {
    // The parent must be the very directory the run used, except where the
    // workspace's own birth time says more, and where the filesystem numbers
    // its folders anew; there the path and the random name say enough.
    let Ok(held) = rustix::fs::open(
        parent,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Removal::Later;
    };
    let same = rustix::fs::fstat(&held).map(|stat| (stat.st_dev, stat.st_ino)) == Ok(recorded);
    let Ok(anew) = anew(held.as_fd()) else {
        return Removal::Later;
    };
    if !same && !anew && made.and_then(|made| made.birth).is_none() {
        return Removal::Later;
    }
    let entry = match rustix::fs::openat2(
        &held,
        name.as_os_str(),
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_XDEV,
    ) {
        Ok(entry) => entry,
        Err(rustix::io::Errno::NOENT) => {
            return if same { Removal::Done } else { Removal::Later };
        }
        Err(_) => return Removal::Later,
    };
    let Ok(found) = rustix::fs::fstat(&entry) else {
        return Removal::Later;
    };
    if rustix::fs::FileType::from_raw_mode(found.st_mode) != rustix::fs::FileType::Directory
        || found.st_uid != rustix::process::geteuid().as_raw()
    {
        // Something else has the name now. It is not a workspace, so it
        // stays, and the workspace the record named is gone.
        return Removal::Done;
    }
    if anew {
        if found.st_mode & 0o200 == 0 {
            return Removal::Done;
        }
        // Keep entry fd open until after removal so the kernel cannot reuse its inode number.
        let outcome =
            remove_held_workspace(held.as_fd(), name, parent, (found.st_dev, found.st_ino));
        drop(entry);
        return outcome;
    }
    let Some(made) = made else {
        drop(entry);
        return match rustix::fs::unlinkat(&held, name.as_os_str(), AtFlags::REMOVEDIR) {
            Ok(())
            | Err(
                rustix::io::Errno::NOENT | rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST,
            ) => Removal::Done,
            Err(_) => Removal::Later,
        };
    };
    let matches = match made.birth {
        Some(birth) => {
            found.st_ino == made.inode
                && rustix::fs::statx(&entry, "", AtFlags::EMPTY_PATH, StatxFlags::BTIME).is_ok_and(
                    |stx| {
                        stx.stx_mask & StatxFlags::BTIME.bits() != 0
                            && (stx.stx_btime.tv_sec, stx.stx_btime.tv_nsec) == birth
                    },
                )
        }
        None => (found.st_dev, found.st_ino) == (made.device, made.inode),
    };
    if !matches {
        return if same { Removal::Done } else { Removal::Later };
    }
    // Keep entry fd open until after removal so the kernel cannot reuse its inode number.
    let outcome = remove_held_workspace(held.as_fd(), name, parent, (found.st_dev, found.st_ino));
    drop(entry);
    outcome
}

fn read_record(record: &Path, file: &str) -> io::Result<Option<Vec<u8>>> {
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(record.join(file));
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut contents = Vec::new();
    opened
        .take(MAXIMUM_RECORD_BYTES)
        .read_to_end(&mut contents)?;
    Ok(Some(contents))
}

fn parent_identity(contents: &[u8]) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(contents).ok()?;
    let (device, inode) = text.split_once(' ')?;
    Some((device.parse().ok()?, inode.parse().ok()?))
}

/// Do what the abandoned record at `record` asks: true once nothing it names
/// is left.
fn finish(record: &Path) -> bool {
    finish_with(record, numbers_anew)
}

fn finish_with(record: &Path, anew: impl Fn(BorrowedFd<'_>) -> io::Result<bool>) -> bool {
    let (Ok(parent), Ok(workspace), Ok(made)) = (
        read_record(record, PARENT),
        read_record(record, WORKSPACE),
        read_record(record, MADE),
    ) else {
        return false;
    };
    // Its run ended before writing both, so before making the workspace.
    let (Some(parent), Some(workspace)) = (parent.as_deref().and_then(parent_identity), workspace)
    else {
        return true;
    };
    let made = made.as_deref().and_then(Made::from_record);
    match leftover(workspace) {
        Leftover::Unwritten | Leftover::Descriptor => true,
        Leftover::Workspace { parent: path, name } => {
            remove_workspace(&path, parent, made, &name, anew) == Removal::Done
        }
    }
}

pub(super) fn remove_leftovers(records: &Path) {
    let _ = work_directory::reclaim_with(records, finish);
}

#[cfg(test)]
#[path = "workspaces_tests.rs"]
mod tests;

//! Publish a file whole: a process waiting for it sees none of it or all of it.
//!
//! `std::fs::write` and `File::create` create a file before they fill it, so a
//! process that polls for the name and then reads the file can read nothing or
//! half of it. The flake hunt met that five times ("Anti-pattern:
//! publishing a file another process waits for, in place" in
//! `docs/agents/reference/TESTING.md`). Clippy refuses both calls everywhere in the repository
//! (`clippy.toml`, `apps/clippy.toml`); a write goes through here instead, and a
//! statement that must write in place — a kernel file, a FIFO, a live log —
//! carries `#[allow(clippy::disallowed_methods)]` with a comment
//! `// atomic-write: exempt <reason>`.
//!
//! The replacement API writes a new sibling file, then renames it over the
//! target in one step. Otherwise it behaves as `fs::write` did:
//! it follows a symbolic link to the file the link names, an existing file
//! keeps its access ACL and permission bits (unless
//! [`Replacing::commit_with_permissions`] chooses the bits explicitly) and
//! its owner, where the writer may keep it, and
//! a new file gets the mode the process's umask gives a plain write. Like
//! `fs::write` it does not sync: a reader sees the file whole, and durability
//! across a power loss is opt-in through [`Replacing::commit_synced`].
//! A stage replacing an existing target starts owner-only, restricted further
//! by the process's umask. Its final access ACL is applied before publication.
//!
//! A destination resolved once already, such as a document save admitted
//! before a slow encoding, is written with [`Replacing::create_exact`]: it
//! follows no link at the final name, so a link put there meanwhile is
//! replaced rather than followed somewhere else. Its
//! [`Replacing::commit_new`] publishes only while nothing stands at the name.
//!
//! For a new name that must never replace an existing entry, use
//! [`PublishDirectory`] and [`NewFile`]. They retain directory authority through
//! pathname changes, stream into a private stage, and publish using Linux's
//! no-replace rename. Failed or abandoned stages remain for explicit recovery
//! or disposal, unlike an uncommitted [`Replacing`].

mod pinned;
pub use pinned::{
    access_change, destination_changed, AccessChange, AccessChangeRequired, AccessSettings,
    DestinationChanged, PinnedFile, PinnedReplacing, ReplacementReceipt,
};

mod publish_new;
pub use publish_new::{
    FileIdentity, NewFile, Permissions, PublishDirectory, Published, ReservationFailure,
};

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn write<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> io::Result<()> {
    let mut replacing = Replacing::create(path)?;
    replacing.write_all(contents.as_ref())?;
    replacing.commit()
}

/// A file's new content, streamed: [`Replacing::commit`] puts it in place in
/// one step, and dropping it uncommitted leaves the old file and nothing else.
#[derive(Debug)]
pub struct Replacing {
    file: Option<File>,
    staged: PathBuf,
    target: PathBuf,
    /// Whether the target's metadata is read through a symbolic link standing
    /// at it; [`Replacing::create_exact`] reads the entry itself.
    follow: bool,
    /// Whether the staged name is still this replacement's to remove: before
    /// publication, and after a hard-link publication whose second name
    /// could not be removed yet.
    owns_stage: bool,
}

impl Replacing {
    /// Start replacing `path`, which is untouched until [`Replacing::commit`].
    /// An existing target caps the stage's initial read/write permissions;
    /// a new target gets the permissions a plain write would get.
    pub fn create<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::start(target(path.as_ref())?, true)
    }

    /// Replaces the exact final entry (including a symlink) without following it, preventing
    /// symlink swaps while content is produced after path admission. Regular files keep owner,
    /// mode, and ACL as in [`Self::create`]; symlinks pass on none of their target's, and parent
    /// dirs are looked up as given.
    pub fn create_exact<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::start(path.as_ref().to_path_buf(), false)
    }

    fn start(target: PathBuf, follow: bool) -> io::Result<Self> {
        // A parent's default ACL may name readers that the target never had.
        // Keep every non-owner masked off until the intended ACL is installed.
        let mode =
            existing_entry(&target, follow)?.map_or(0o666, |metadata| metadata.mode() & 0o600);
        let (file, staged) = staged(&target, mode)?;
        Ok(Self {
            file: Some(file),
            staged,
            target,
            follow,
            owns_stage: true,
        })
    }

    /// The path publication puts the content at: a symbolic link's target
    /// for [`Self::create`], exactly the path given for [`Self::create_exact`].
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Create missing target parents, making their directory entries durable
    /// immediately when `synced` is true.
    /// Explicit directory permissions restrict new parents at creation.
    pub fn create_with_parent_directories<P: AsRef<Path>>(
        path: P,
        directory_permissions: Option<fs::Permissions>,
        synced: bool,
    ) -> io::Result<Self> {
        let resolved = target(path.as_ref())?;
        let parent = resolved
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        create_directories(parent, directory_permissions, synced)?;
        Self::create(path)
    }

    pub fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("an uncommitted replacement has its file")
    }

    /// The private stage for a producer that writes through a pathname.
    /// Stop and reap every pathname writer before committing or dropping this
    /// replacement; the writer must preserve the stage's inode.
    pub fn staged_path(&self) -> &Path {
        &self.staged
    }

    /// Put the written content in place of the target, keeping an existing
    /// target's permissions. A new target keeps the staged file's permissions.
    pub fn commit(mut self) -> io::Result<()> {
        self.publish(None, false, sync_directory)
    }

    /// Publishes only while nothing (not even a symlink) stands at the target, otherwise leaving it
    /// intact, failing with [`io::ErrorKind::AlreadyExists`], and removing the stage. The new file
    /// keeps the staged file's permissions.
    pub fn commit_new(mut self) -> io::Result<()> {
        self.publish_as(None, false, false, sync_directory)
    }

    pub fn commit_new_synced(mut self) -> io::Result<()> {
        self.publish_as(None, true, false, sync_directory)
    }

    /// Publishes with explicit final permissions instead of an existing target's, while keeping
    /// ownership as in [`Self::commit`]. Restrict [`Self::file`] before writing if staged content
    /// needs stricter permissions than [`Self::create`] sets.
    pub fn commit_with_permissions(mut self, permissions: fs::Permissions) -> io::Result<()> {
        self.publish(Some(permissions), false, sync_directory)
    }

    /// Durably syncs file, ownership/permissions, and resolved target directory (parent creation is
    /// synced separately via [`Self::create_with_parent_directories`]). A directory-sync error is
    /// returned even after bytes were published.
    pub fn commit_synced(mut self) -> io::Result<()> {
        self.publish(None, true, sync_directory)
    }

    /// Publish durably even when earlier unsynced operations created parents.
    /// Flush the canonical ancestry deepest-first through this filesystem's root.
    pub fn commit_synced_with_ancestors(mut self) -> io::Result<()> {
        self.publish(None, true, sync_directory_with_ancestors)
    }

    pub fn commit_synced_with_permissions(
        mut self,
        permissions: fs::Permissions,
    ) -> io::Result<()> {
        self.publish(Some(permissions), true, sync_directory)
    }

    fn publish(
        &mut self,
        permissions: Option<fs::Permissions>,
        synced: bool,
        sync: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        self.publish_as(permissions, synced, true, sync)
    }

    fn publish_as(
        &mut self,
        permissions: Option<fs::Permissions>,
        synced: bool,
        replace: bool,
        sync: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let file = self.file.take().expect("a replacement commits once");
        let mut final_permissions = permissions;
        // A create-only publication replaces nothing, so nothing standing
        // there passes on its owner, mode or ACL.
        let existing = if replace {
            existing_entry(&self.target, self.follow)?
        } else {
            None
        };
        if let Some(existing) = existing {
            let mode = final_permissions
                .get_or_insert_with(|| fs::Permissions::from_mode(existing.mode() & 0o7777));
            let acl = access_acl(&self.target, self.follow)?;
            let owner = (existing.uid(), existing.gid());
            let staged = file.metadata()?;
            if owner != (staged.uid(), staged.gid()) {
                // Keeping another owner needs the privilege a plain write
                // would not have needed either; without it the file becomes
                // the writer's, as a plain write of a new file would.
                match std::os::unix::fs::fchown(&file, Some(owner.0), Some(owner.1)) {
                    Err(error)
                        if error.kind() == io::ErrorKind::PermissionDenied && acl.is_none() => {}
                    result => result?,
                }
            }
            apply_access_acl(&file, acl, mode.mode())?;
        }
        if let Some(permissions) = final_permissions {
            // Changing ownership can clear permission bits, so apply an
            // explicit final choice after keeping the existing owner.
            file.set_permissions(permissions)?;
        }
        if synced {
            sync_file(&file, &self.staged)?;
        }
        drop(file);
        let stage = if replace {
            fs::rename(&self.staged, &self.target)?;
            Stage::Gone
        } else {
            publish_without_replacing(&self.staged, &self.target, rename_no_replace)?
        };
        // A hard link leaves the stage name as a second name of the published
        // file. Removing it is cleanup: a failure never fails the publication,
        // and the name stays this replacement's to remove when dropped.
        self.owns_stage = stage == Stage::Linked && remove_stage(&self.staged).is_err();
        if synced {
            let parent = self
                .target
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let parent = fs::canonicalize(parent)?;
            sync(&parent)?;
        }
        Ok(())
    }
}

const ACCESS_ACL: &str = "system.posix_acl_access";

/// Returns `None` only when unsupported or absent (absence still matters to clear ACLs inherited
/// from the stage's parent); other errors fail closed. With `!follow`, reads the entry itself so a
/// symlink passes on none of its target's ACL.
fn access_acl(path: &Path, follow: bool) -> io::Result<Option<Vec<u8>>> {
    let size = match if follow {
        rustix::fs::getxattr_query(path, ACCESS_ACL)
    } else {
        rustix::fs::lgetxattr_query(path, ACCESS_ACL)
    } {
        Ok(size) => size,
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(io::Error::other)?;
    bytes.resize(size, 0);
    let count = if follow {
        rustix::fs::getxattr(path, ACCESS_ACL, bytes.as_mut_slice())
    } else {
        rustix::fs::lgetxattr(path, ACCESS_ACL, bytes.as_mut_slice())
    }?;
    bytes.truncate(count);
    Ok(Some(bytes))
}

fn apply_access_acl(file: &File, acl: Option<Vec<u8>>, mode: u32) -> io::Result<()> {
    if let Some(mut acl) = acl {
        acl_permissions(&mut acl, mode)?;
        rustix::fs::fsetxattr(file, ACCESS_ACL, &acl, rustix::fs::XattrFlags::empty())?;
    } else {
        match rustix::fs::fremovexattr(file, ACCESS_ACL) {
            Ok(()) | Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Match chmod's owner/mask/other semantics in Linux's ACL xattr format before
/// installing it. An explicit restrictive mode must never briefly expose the
/// staged bytes under the old, broader ACL. Named entries themselves survive.
fn acl_permissions(acl: &mut [u8], mode: u32) -> io::Result<()> {
    if acl.len() < 4 || acl[..4] != 2_u32.to_le_bytes() || (acl.len() - 4) % 8 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid access ACL",
        ));
    }
    let has_mask = acl[4..]
        .chunks_exact(8)
        .any(|entry| u16::from_le_bytes([entry[0], entry[1]]) == 0x10);
    for entry in acl[4..].chunks_exact_mut(8) {
        let bits = match u16::from_le_bytes([entry[0], entry[1]]) {
            0x01 => Some((mode >> 6) & 7),
            0x04 if !has_mask => Some((mode >> 3) & 7),
            0x10 => Some((mode >> 3) & 7),
            0x20 => Some(mode & 7),
            _ => None,
        };
        if let Some(bits) = bits {
            entry[2..4].copy_from_slice(&(bits as u16).to_le_bytes());
        }
    }
    Ok(())
}

pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    test_support::before_sync(test_support::SyncKind::Directory, path)?;
    File::open(path)?.sync_all()
}

pub fn sync_file(file: &File, path: &Path) -> io::Result<()> {
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = path;
    #[cfg(any(test, feature = "test-support"))]
    test_support::before_sync(test_support::SyncKind::File, path)?;
    file.sync_all()
}

/// Settle an already opened record and its resolved directory ancestry.
/// The caller retains the record's semantic write lock throughout.
pub fn sync_file_with_ancestors(file: &File, path: &Path) -> io::Result<()> {
    sync_file(file, path)?;
    sync_directory_with_ancestors(path.parent().unwrap_or(Path::new(".")))
}

/// Flush the canonical directory and every ancestor on the same filesystem.
pub fn sync_directory_with_ancestors(path: &Path) -> io::Result<()> {
    let mut directory = fs::canonicalize(path)?;
    let device = fs::metadata(&directory)?.dev();
    loop {
        match sync_directory(&directory) {
            // Directory fsync can be unsupported; there is then nothing to flush.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) => {}
            result => result?,
        }
        let Some(parent) = directory.parent() else {
            break;
        };
        if fs::metadata(parent)?.dev() != device {
            break;
        }
        directory = parent.to_owned();
    }
    Ok(())
}

/// Create a directory and its missing parents with the chosen initial mode.
/// When `synced`, sync the parent of each directory this call created,
/// deepest first. Existing directories require no extra sync.
pub fn create_directories(
    path: &Path,
    permissions: Option<fs::Permissions>,
    synced: bool,
) -> io::Result<()> {
    if !synced {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        if let Some(permissions) = permissions {
            builder.mode(permissions.mode());
        }
        return builder.create(path);
    }
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let mut created = Vec::new();
    let result = make_directories(path, permissions.as_ref(), &mut created);
    for directory in created.iter().rev() {
        let directory = fs::canonicalize(directory)?;
        sync_directory(
            directory
                .parent()
                .expect("a created directory has a parent"),
        )?;
    }
    result
}

fn make_directories(
    path: &Path,
    permissions: Option<&fs::Permissions>,
    created: &mut Vec<PathBuf>,
) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "a save parent is not a directory",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        make_directories(parent, permissions, created)?;
    }
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    if let Some(permissions) = permissions {
        builder.mode(permissions.mode());
    }
    match builder.create(path) {
        Ok(()) => created.push(path.to_owned()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Scoped sync observation and failure injection for deterministic callers'
/// tests. The callback runs before the real sync on this thread only.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SyncKind {
        File,
        Directory,
    }

    type Observer = Rc<RefCell<dyn FnMut(SyncKind, &Path) -> io::Result<()>>>;
    thread_local! {
        static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) };
    }

    pub fn with_sync<T>(
        observe: impl FnMut(SyncKind, &Path) -> io::Result<()> + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Restore(Option<Observer>);
        impl Drop for Restore {
            fn drop(&mut self) {
                OBSERVER.with(|slot| *slot.borrow_mut() = self.0.take());
            }
        }
        let _restore =
            Restore(OBSERVER.with(|slot| slot.replace(Some(Rc::new(RefCell::new(observe))))));
        operation()
    }

    pub(super) fn before_sync(kind: SyncKind, path: &Path) -> io::Result<()> {
        let observer = OBSERVER.with(|slot| slot.borrow().clone());
        if let Some(observer) = observer {
            (observer.borrow_mut())(kind, path)?;
        }
        Ok(())
    }
}

impl Write for Replacing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.file
            .as_mut()
            .expect("an uncommitted replacement has its file")
            .write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file
            .as_mut()
            .expect("an uncommitted replacement has its file")
            .flush()
    }
}

impl Drop for Replacing {
    fn drop(&mut self) {
        // Closes the file before unlinking `staged` on pre-publication failure or leftover
        // hard-link second name. Cleanup never removes the published target name.
        drop(self.file.take());
        if self.owns_stage {
            let _ = remove_stage(&self.staged);
        }
    }
}

/// The file a plain write would fill: a symbolic link's target, never the link.
fn target(path: &Path) -> io::Result<PathBuf> {
    let mut target = path.to_path_buf();
    // A chain longer than the kernel's own limit fails the plain write too.
    for _ in 0..40 {
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let named = fs::read_link(&target)?;
                target = match target.parent() {
                    Some(parent) if named.is_relative() => parent.join(named),
                    _ => named,
                };
            }
            Ok(_) => return Ok(target),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(target),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(format!(
        "too many levels of symbolic links at {}",
        path.display()
    )))
}

fn existing(target: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::metadata(target) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// What stands at the target. Without following, a symbolic link there is
/// an entry to replace, and nothing of the file it names is kept.
fn existing_entry(target: &Path, follow: bool) -> io::Result<Option<fs::Metadata>> {
    if follow {
        return existing(target);
    }
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(None),
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::CWD;
    #[cfg(test)]
    if tests::FALLBACK.with_borrow(|fallback| fallback.no_replace_unsupported) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    publish_new::rename_new(CWD, from.as_os_str(), CWD, to.as_os_str())
}

/// Remove a staged name; a name already gone counts as removed.
fn remove_stage(stage: &Path) -> io::Result<()> {
    #[cfg(test)]
    if tests::FALLBACK.with_borrow_mut(|fallback| {
        fallback.removals += 1;
        let fail = fallback.failing_removals > 0;
        fallback.failing_removals = fallback.failing_removals.saturating_sub(1);
        fail
    }) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    match fs::remove_file(stage) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Gone,
    /// Hard-linked to the target: the staged name remains a second name of
    /// the published file, for the caller to remove.
    Linked,
}

/// Publishes `from` at `to` only while absent (`AlreadyExists` otherwise). Only kernels/filesystems
/// lacking `RENAME_NOREPLACE` (NFS, many FUSE filesystems) fall back first to a hard link, which
/// also refuses to overwrite an existing entry.
fn publish_without_replacing(
    from: &Path,
    to: &Path,
    no_replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<Stage> {
    match no_replace(from, to) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        result => return result.map(|()| Stage::Gone),
    }
    match fs::hard_link(from, to) {
        Ok(()) => return Ok(Stage::Linked),
        Err(error)
            if matches!(
                rustix::io::Errno::from_io_error(&error),
                Some(
                    rustix::io::Errno::PERM
                        | rustix::io::Errno::OPNOTSUPP
                        | rustix::io::Errno::NOSYS
                )
            ) => {}
        Err(error) => return Err(error),
    }
    // Neither works on this filesystem: look, then rename. This keeps a race
    // window an entry made between the two steps falls into and is replaced.
    match fs::symlink_metadata(to) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::rename(from, to).map(|()| Stage::Gone)
        }
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) => Err(error),
    }
}

fn staged(target: &Path, mode: u32) -> io::Result<(File, PathBuf)> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} names no file", target.display()),
        )
    })?;
    staged_with(target, mode, || SEQUENCE.fetch_add(1, Ordering::Relaxed))
}

fn stage_name(pid: u32, sequence: u64) -> std::ffi::OsString {
    format!(".seeddesk-atomic.{pid}.{sequence}.partial").into()
}

fn staged_with(
    target: &Path,
    mode: u32,
    mut next: impl FnMut() -> u64,
) -> io::Result<(File, PathBuf)> {
    loop {
        let staged = target.with_file_name(stage_name(std::process::id(), next()));
        if staged.file_name() == target.file_name() {
            continue;
        }
        // Set the permission cap at creation, before any payload can be
        // written. `create_new` never adopts a file another writer staged.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&staged)
        {
            Ok(file) => return Ok((file, staged)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[derive(Default)]
    pub(super) struct Fallback {
        pub no_replace_unsupported: bool,
        /// How many staged-name removals still fail.
        pub failing_removals: u32,
        pub removals: u32,
    }
    thread_local! {
        pub(super) static FALLBACK: std::cell::RefCell<Fallback> =
            std::cell::RefCell::new(Fallback::default());
    }

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn maximum_length_names_can_be_created_and_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let name = "a".repeat(255);
        let path = directory.path().join(&name);
        write(&path, b"before").unwrap();
        let mut replacement = Replacing::create(&path).unwrap();
        replacement.write_all(b"after").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"before");
        replacement.commit().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(names(directory.path()), [name]);
    }

    #[test]
    fn staging_never_adopts_the_target_or_an_occupied_candidate() {
        let directory = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let target = directory.path().join(stage_name(pid, 0));
        let occupied = directory.path().join(stage_name(pid, 1));
        write(&occupied, b"kept").unwrap();
        let mut sequence = 0;
        let (file, stage) = staged_with(&target, 0o600, || {
            let next = sequence;
            sequence += 1;
            next
        })
        .unwrap();
        assert_eq!(stage.file_name(), Some(stage_name(pid, 2).as_os_str()));
        assert!(!target.exists());
        assert_eq!(fs::read(&occupied).unwrap(), b"kept");
        let replacement = Replacing {
            file: Some(file),
            staged: stage.clone(),
            target: target.clone(),
            follow: true,
            owns_stage: true,
        };
        drop(replacement);
        assert!(!target.exists());
        assert!(!stage.exists());
        assert_eq!(fs::read(&occupied).unwrap(), b"kept");
        assert!(stage_name(u32::MAX, u64::MAX).len() <= 56);
    }

    #[test]
    fn ancestor_commits_flush_deepest_first_and_report_uncertain_publication() {
        use std::{cell::RefCell, rc::Rc};
        use test_support::{with_sync, SyncKind};
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("earlier-created/nested/record");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        write(&target, b"old").unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let recorded = seen.clone();
        with_sync(
            move |kind, path| {
                recorded.borrow_mut().push((kind, path.to_owned()));
                Ok(())
            },
            || {
                let mut stage =
                    Replacing::create_with_parent_directories(&target, None, false).unwrap();
                stage.write_all(b"new").unwrap();
                stage.commit_synced_with_ancestors().unwrap();
            },
        );
        let seen = seen.borrow();
        assert_eq!(seen[0].0, SyncKind::File);
        let directories = seen[1..]
            .iter()
            .map(|(kind, path)| {
                assert_eq!(*kind, SyncKind::Directory);
                path.clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            directories[0],
            fs::canonicalize(target.parent().unwrap()).unwrap()
        );
        for pair in directories.windows(2) {
            assert_eq!(pair[0].parent(), Some(pair[1].as_path()));
        }
        assert_eq!(fs::read(&target).unwrap(), b"new");
        drop(seen);
        for failure in 0..3 {
            write(&target, b"old").unwrap();
            let calls = Rc::new(RefCell::new(0));
            let recorded = calls.clone();
            let result = with_sync(
                move |_, _| {
                    let index = *recorded.borrow();
                    *recorded.borrow_mut() += 1;
                    if index == failure {
                        Err(io::Error::other("injected flush failure"))
                    } else {
                        Ok(())
                    }
                },
                || {
                    let mut stage = Replacing::create(&target).unwrap();
                    stage.write_all(b"new").unwrap();
                    stage.commit_synced_with_ancestors()
                },
            );
            assert!(result.is_err());
            assert_eq!(
                fs::read(&target).unwrap(),
                if failure == 0 { b"old" } else { b"new" }
            );
        }
    }

    #[test]
    fn synced_commits_flush_only_the_resolved_directory_and_new_parents() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use test_support::{with_sync, SyncKind};
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("new/nested/document");
        let link = root.path().join("link");
        symlink(&target, &link).unwrap();
        let flushed = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&flushed);
        with_sync(
            move |kind, path| {
                if kind == SyncKind::Directory {
                    observed.borrow_mut().push(path.to_owned());
                }
                Ok(())
            },
            || {
                let mut replacement =
                    Replacing::create_with_parent_directories(&link, None, true).unwrap();
                assert_eq!(
                    *flushed.borrow(),
                    [root.path().join("new"), root.path().to_owned()]
                );
                replacement.write_all(b"new").unwrap();
                replacement
                    .publish(Some(fs::Permissions::from_mode(0o600)), true, |path| {
                        assert_eq!(fs::read(&target).unwrap(), b"new");
                        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
                        sync_directory(path)
                    })
                    .unwrap();
                assert_eq!(
                    *flushed.borrow(),
                    [
                        root.path().join("new"),
                        root.path().to_owned(),
                        target.parent().unwrap().to_owned()
                    ]
                );
                assert!(fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink());
                flushed.borrow_mut().clear();
                let mut replacement =
                    Replacing::create_with_parent_directories(&link, None, true).unwrap();
                replacement.write_all(b"again").unwrap();
                replacement.commit_synced().unwrap();
                assert_eq!(*flushed.borrow(), [target.parent().unwrap().to_owned()]);
            },
        );
    }

    #[test]
    fn a_relative_first_save_syncs_the_new_directory_entry_in_the_current_directory() {
        // Run only this case in a writable working directory. Changing the
        // parent test process's cwd would race every other test in this crate.
        const HELPER: &str = "SEEDDESK_ATOMIC_RELATIVE_SAVE_HELPER";
        if std::env::var_os(HELPER).is_none() {
            let directory = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::a_relative_first_save_syncs_the_new_directory_entry_in_the_current_directory",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .current_dir(directory.path())
                .env(HELPER, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "relative save helper failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }
        use std::cell::RefCell;
        use std::rc::Rc;
        use test_support::{with_sync, SyncKind};
        let root = tempfile::tempdir_in(".").unwrap();
        let relative = Path::new(root.path().file_name().unwrap());
        fs::remove_dir(root.path()).unwrap();
        let target = relative.join("document");
        let flushed = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&flushed);
        with_sync(
            move |kind, path| {
                if kind == SyncKind::Directory {
                    observed.borrow_mut().push(path.to_owned());
                }
                Ok(())
            },
            || {
                let mut replacement =
                    Replacing::create_with_parent_directories(&target, None, true).unwrap();
                replacement.write_all(b"first").unwrap();
                replacement.commit_synced().unwrap();
            },
        );
        assert_eq!(
            *flushed.borrow(),
            [
                fs::canonicalize(".").unwrap(),
                fs::canonicalize(relative).unwrap()
            ]
        );
    }

    #[test]
    fn a_failed_directory_sync_reports_failure_and_keeps_published_bytes_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("document");
        write(&path, b"before").unwrap();
        let mut replacement = Replacing::create(&path).unwrap();
        replacement.write_all(b"after").unwrap();
        let error = replacement
            .publish(None, true, |_| Err(io::Error::other("sync failed")))
            .unwrap_err();
        assert_eq!(error.to_string(), "sync failed");
        drop(replacement);
        assert_eq!(fs::read(&path).unwrap(), b"after");
        let mut retry = Replacing::create(&path).unwrap();
        retry.write_all(b"after").unwrap();
        retry.commit_synced().unwrap();
        assert_eq!(names(root.path()), ["document"]);
    }

    #[test]
    fn a_new_file_gets_the_plain_writes_mode_and_no_leftovers() {
        let directory = tempfile::tempdir().unwrap();
        let plain = directory.path().join("plain");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt the reference a plain write sets
        fs::write(&plain, "x").unwrap();
        let published = directory.path().join("published");
        write(&published, "x").unwrap();
        assert_eq!(
            fs::metadata(&published).unwrap().mode(),
            fs::metadata(&plain).unwrap().mode()
        );
        assert_eq!(names(directory.path()), ["plain", "published"]);
    }

    #[test]
    fn an_existing_file_keeps_its_mode_and_is_replaced_in_one_step() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("script");
        write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
        let before = fs::metadata(&target).unwrap().ino();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing
            .file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        replacing.write_all(b"new!").unwrap();
        replacing.commit().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new!");
        let after = fs::metadata(&target).unwrap();
        assert_eq!(after.mode() & 0o7777, 0o750);
        assert_ne!(after.ino(), before, "the content arrived by rename");
    }

    #[test]
    fn an_existing_targets_mode_caps_the_stage_before_content_is_written() {
        for mode in [0o600, 0o644] {
            let directory = tempfile::tempdir().unwrap();
            let target = directory.path().join("document");
            write(&target, "old content").unwrap();
            let plain_mode = fs::metadata(&target).unwrap().mode() & 0o666;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();

            let mut replacing = Replacing::create(&target).unwrap();

            let staged_mode = replacing.file().metadata().unwrap().mode() & 0o7777;
            assert_eq!(staged_mode, 0o600 & plain_mode);
            replacing.write_all(b"new content").unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"old content");
            assert_eq!(
                replacing.file().metadata().unwrap().mode() & 0o7777,
                staged_mode
            );
            replacing.commit().unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new content");
            assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, mode);
            assert_eq!(names(directory.path()), ["document"]);
        }
    }

    /// Linux ACL xattr v2, with a named user and no owning-group access.
    /// The mode's group bits are the ACL mask, not that group's permission.
    fn named_acl(uid: u32, owner: u16, mask: u16) -> Vec<u8> {
        let mut acl = 2_u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in [
            (0x01_u16, owner, u32::MAX),
            (0x02, 6, uid),
            (0x04, 0, u32::MAX),
            (0x10, mask, u32::MAX),
            (0x20, 0, u32::MAX),
        ] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&permissions.to_le_bytes());
            acl.extend_from_slice(&id.to_le_bytes());
        }
        acl
    }

    #[test]
    fn ordinary_replacement_preserves_named_access_and_mask_before_publication() {
        use test_support::{with_sync, SyncKind};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        write(&path, b"old").unwrap();
        let old = fs::metadata(&path).unwrap();
        let acl = named_acl(old.uid(), 6, 6);
        rustix::fs::setxattr(&path, ACCESS_ACL, &acl, rustix::fs::XattrFlags::empty()).unwrap();
        let mut replacing = Replacing::create(&path).unwrap();
        assert_eq!(replacing.file().metadata().unwrap().mode() & 0o777, 0o600);
        replacing.write_all(b"new").unwrap();
        let observed_acl = acl.clone();
        let observed_path = path.clone();
        with_sync(
            move |kind, staged| {
                if kind == SyncKind::File {
                    assert_eq!(
                        access_acl(staged, true).unwrap(),
                        Some(observed_acl.clone())
                    );
                    assert_eq!(fs::read(&observed_path).unwrap(), b"old");
                }
                Ok(())
            },
            || replacing.commit_synced().unwrap(),
        );
        let new = fs::metadata(&path).unwrap();
        assert_ne!(old.ino(), new.ino());
        assert_eq!(new.mode() & 0o777, 0o660);
        assert_eq!(access_acl(&path, true).unwrap(), Some(acl));
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn replacement_does_not_adopt_a_parent_default_named_grant() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let uid = fs::metadata(&path).unwrap().uid();
        rustix::fs::setxattr(
            directory.path(),
            "system.posix_acl_default",
            &named_acl(uid, 7, 4),
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        assert!(access_acl(&path, true).unwrap().is_none());
        let mut replacing = Replacing::create(&path).unwrap();
        assert!(access_acl(replacing.staged_path(), true).unwrap().is_some());
        assert_eq!(replacing.file().metadata().unwrap().mode() & 0o777, 0o600);
        replacing.write_all(b"new").unwrap();
        replacing.commit().unwrap();
        assert!(access_acl(&path, true).unwrap().is_none());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn explicit_mode_restricts_the_acl_before_the_staged_bytes_become_accessible() {
        use test_support::{with_sync, SyncKind};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        write(&path, b"old").unwrap();
        let uid = fs::metadata(&path).unwrap().uid();
        rustix::fs::setxattr(
            &path,
            ACCESS_ACL,
            &named_acl(uid, 6, 6),
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        let mut replacing = Replacing::create(&path).unwrap();
        replacing.write_all(b"private").unwrap();
        let expected = named_acl(uid, 6, 0);
        let observed = expected.clone();
        with_sync(
            move |kind, staged| {
                if kind == SyncKind::File {
                    assert_eq!(access_acl(staged, true).unwrap(), Some(observed.clone()));
                    assert_eq!(fs::metadata(staged).unwrap().mode() & 0o777, 0o600);
                }
                Ok(())
            },
            || {
                replacing
                    .commit_synced_with_permissions(fs::Permissions::from_mode(0o600))
                    .unwrap();
            },
        );
        assert_eq!(access_acl(&path, true).unwrap(), Some(expected));
        assert_eq!(fs::read(&path).unwrap(), b"private");
    }

    #[test]
    fn an_unusable_acl_is_refused_with_the_original_and_stage_cleanup_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        write(&path, b"old").unwrap();
        let mut replacing = Replacing::create(&path).unwrap();
        replacing.write_all(b"new").unwrap();
        assert_eq!(
            apply_access_acl(replacing.file(), Some(vec![0; 4]), 0o600)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
        );
        drop(replacing);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(names(directory.path()), ["document"]);
    }

    #[test]
    fn a_symbolic_link_keeps_naming_the_file_it_named() {
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        write(&real, "old").unwrap();
        let link = directory.path().join("link");
        symlink("real", &link).unwrap();
        write(&link, "new").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        let dangling = directory.path().join("dangling");
        symlink("created", &dangling).unwrap();
        write(&dangling, "made").unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join("created")).unwrap(),
            "made"
        );
    }

    #[test]
    fn an_exact_replacement_replaces_a_link_put_at_the_name_instead_of_following_it() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        write(&elsewhere, "not to be touched").unwrap();
        let name = directory.path().join("picture");
        write(&name, "old").unwrap();
        let mut replacing = Replacing::create_exact(&name).unwrap();
        assert_eq!(replacing.target(), name);
        replacing.write_all(b"new").unwrap();
        // Another account swaps the file for a link while the content is made.
        fs::remove_file(&name).unwrap();
        symlink(&elsewhere, &name).unwrap();

        replacing.commit().unwrap();

        assert!(fs::symlink_metadata(&name).unwrap().file_type().is_file());
        assert_eq!(fs::read_to_string(&name).unwrap(), "new");
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "not to be touched");
        assert_eq!(names(directory.path()), ["elsewhere", "picture"]);
    }

    #[test]
    fn an_exact_replacement_at_a_link_takes_nothing_from_the_file_it_names() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        write(&elsewhere, "private").unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o604)).unwrap();
        let name = directory.path().join("picture");
        symlink(&elsewhere, &name).unwrap();
        let mut replacing = Replacing::create_exact(&name).unwrap();
        replacing.write_all(b"new").unwrap();
        let staged = replacing.file().metadata().unwrap().mode() & 0o7777;

        replacing.commit().unwrap();

        assert_eq!(fs::metadata(&name).unwrap().mode() & 0o7777, staged);
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "private");
    }

    #[test]
    fn a_new_publication_creates_a_free_name() {
        let directory = tempfile::tempdir().unwrap();
        let name = directory.path().join("picture");
        let mut replacing = Replacing::create_exact(&name).unwrap();
        replacing.write_all(b"new").unwrap();
        replacing.commit_new_synced().unwrap();
        assert_eq!(fs::read_to_string(&name).unwrap(), "new");
        assert_eq!(names(directory.path()), ["picture"]);
    }

    #[test]
    fn a_new_publication_leaves_an_entry_that_appeared_and_its_stage_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        write(&elsewhere, "theirs").unwrap();
        let file = directory.path().join("file");
        let link = directory.path().join("link");
        for name in [&file, &link] {
            let mut replacing = Replacing::create_exact(name).unwrap();
            replacing.write_all(b"new").unwrap();
            if name == &file {
                write(name, "appeared").unwrap();
            } else {
                symlink("elsewhere", name).unwrap();
            }

            let error = replacing.commit_new().unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "appeared");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "theirs");
        assert_eq!(names(directory.path()), ["elsewhere", "file", "link"]);
    }

    #[test]
    fn without_the_no_replace_rename_a_hard_link_publishes_and_never_replaces() {
        let directory = tempfile::tempdir().unwrap();
        let unsupported = |_: &Path, _: &Path| Err(io::ErrorKind::Unsupported.into());
        let stage = directory.path().join("stage");
        let free = directory.path().join("free");
        write(&stage, "new").unwrap();
        assert_eq!(
            publish_without_replacing(&stage, &free, unsupported).unwrap(),
            Stage::Linked
        );
        assert_eq!(fs::read_to_string(&free).unwrap(), "new");
        assert_eq!(names(directory.path()), ["free", "stage"]);
        fs::remove_file(&stage).unwrap();

        write(&stage, "newer").unwrap();
        let error = publish_without_replacing(&stage, &free, unsupported).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&free).unwrap(), "new");
    }

    #[test]
    fn a_stage_left_after_a_hard_link_publication_is_removed_later_and_never_fails_it() {
        let directory = tempfile::tempdir().unwrap();
        let publish = |name: &str, failing_removals| {
            FALLBACK.set(Fallback {
                no_replace_unsupported: true,
                failing_removals,
                removals: 0,
            });
            let target = directory.path().join(name);
            let mut replacing = Replacing::create_exact(&target).unwrap();
            replacing.write_all(name.as_bytes()).unwrap();
            let published = replacing.commit_new();
            let removals = FALLBACK.with_borrow(|fallback| fallback.removals);
            FALLBACK.set(Fallback::default());
            (published, removals)
        };

        // The first removal fails; dropping the replacement removes the name.
        let (published, removals) = publish("retried", 1);
        published.unwrap();
        assert_eq!(removals, 2);
        assert_eq!(names(directory.path()), ["retried"]);
        assert_eq!(
            fs::read_to_string(directory.path().join("retried")).unwrap(),
            "retried"
        );

        // When neither removal works the publication still succeeded, and
        // only the second name stays behind.
        let (published, removals) = publish("kept", 2);
        published.unwrap();
        assert_eq!(removals, 2);
        assert_eq!(
            fs::read_to_string(directory.path().join("kept")).unwrap(),
            "kept"
        );
        let left: Vec<_> = names(directory.path())
            .into_iter()
            .filter(|name| name != "kept" && name != "retried")
            .collect();
        assert_eq!(left.len(), 1);
        assert_eq!(
            fs::read_to_string(directory.path().join(&left[0])).unwrap(),
            "kept"
        );
    }

    #[test]
    fn only_an_unsupported_no_replace_rename_falls_back() {
        let directory = tempfile::tempdir().unwrap();
        let stage = directory.path().join("stage");
        let free = directory.path().join("free");
        write(&stage, "new").unwrap();
        let error = publish_without_replacing(&stage, &free, |_, _| {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(names(directory.path()), ["stage"]);
    }

    #[test]
    fn a_pathname_writer_uses_the_owned_stage() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("movie");
        super::write(&target, b"previous").unwrap();
        let replacement = Replacing::create(&target).unwrap();
        let stage = replacement.staged_path().to_owned();
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&stage)
            .unwrap();
        writer.write_all(b"complete").unwrap();
        drop(writer);
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        replacement.commit().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"complete");
        assert!(!stage.exists());
    }

    #[test]
    fn an_uncommitted_replacement_leaves_the_old_content_and_nothing_else() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        write(&target, "old").unwrap();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"half").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        drop(replacing);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(directory.path()), ["document"]);
    }

    #[test]
    fn a_failed_rename_removes_the_stage_and_keeps_the_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        fs::create_dir(&target).unwrap();
        write(target.join("old"), "old content").unwrap();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"private new content").unwrap();
        let staged = replacing.staged.clone();

        let error = replacing.commit().unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        assert_eq!(fs::read(target.join("old")).unwrap(), b"old content");
        assert!(!staged.exists());
        assert_eq!(names(directory.path()), ["document"]);
    }

    #[test]
    fn a_failed_metadata_read_removes_the_stage_and_keeps_the_old_content() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        write(&target, "old content").unwrap();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"private new content").unwrap();
        let staged = replacing.staged.clone();
        let unusable = directory.path().join("loop");
        symlink("loop", &unusable).unwrap();
        let expected = fs::metadata(&unusable).unwrap_err();
        // Inject a real metadata failure after staging, without changing the
        // original target or relying on the test process's privileges.
        replacing.target = unusable.clone();

        let error = replacing.commit().unwrap_err();

        assert_eq!(error.raw_os_error(), expected.raw_os_error());
        assert_eq!(fs::read(&target).unwrap(), b"old content");
        assert!(fs::symlink_metadata(&unusable)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!staged.exists());
        assert_eq!(names(directory.path()), ["document", "loop"]);
    }

    #[test]
    fn a_published_replacement_never_unlinks_its_former_staged_name() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        write(&target, "old content").unwrap();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"new content").unwrap();
        let staged = replacing.staged.clone();

        replacing.publish(None, false, sync_directory).unwrap();
        // Another writer may reuse the former name before this object drops.
        write(&staged, "another writer's file").unwrap();
        drop(replacing);

        assert_eq!(fs::read(&target).unwrap(), b"new content");
        assert_eq!(fs::read(&staged).unwrap(), b"another writer's file");
    }

    #[test]
    fn explicit_final_permissions_override_an_existing_mode() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        write(&target, "old content").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"private new content").unwrap();

        replacing
            .commit_with_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"private new content");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o600);
        assert_eq!(names(directory.path()), ["document"]);
    }

    #[test]
    fn explicit_final_permissions_also_apply_to_a_new_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        let mut replacing = Replacing::create(&target).unwrap();
        replacing.write_all(b"private content").unwrap();

        replacing
            .commit_with_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"private content");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o600);
        assert_eq!(names(directory.path()), ["document"]);
    }

    #[test]
    fn a_missing_directory_fails_as_a_plain_write_fails() {
        let directory = tempfile::tempdir().unwrap();
        let error = write(directory.path().join("absent/file"), "x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

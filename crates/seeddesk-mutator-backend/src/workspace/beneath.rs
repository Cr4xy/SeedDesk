//! Work below a folder a chat's sandboxes can write, without following a
//! link the chat's agent may have left there.
//!
//! A chat's directory, its worktrees, its gate checkout, its private Git
//! directories and a Quarantine cell are written by the chat's own sandboxes,
//! so whatever stands at a name below them may become a symbolic link at any
//! moment. [`HeldDirectory`] holds such a folder as an open descriptor and
//! takes every later step relative to it: it walks, creates, opens, replaces,
//! removes and moves entries without following a link, and binds the folder
//! or one of its files into a sandbox by descriptor. A link the agent leaves
//! is then replaced or refused, never followed out of the chat.
//!
//! Only open an anchor whose own name no sandbox can replace: the chat's
//! directory, a worktree, the gate checkout, a soak worktree, a private Git
//! directory, the Quarantine cell, a chat's branch folders and `objects` in
//! a common Git directory, a staging folder, or the common Git directory.
//! Each is a mount point in the sandboxes that bind it, or lies in a folder
//! no sandbox writes.

use super::copy::{open_pinned_workspace_directory, read_pinned_workspace_directory};
use crate::gate::DescriptorBinds;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Create {
    IfMissing,
    Never,
}

/// A directory held open by descriptor, named for messages by the path its
/// caller knows it as.
#[derive(Debug)]
pub struct HeldDirectory {
    directory: File,
    path: PathBuf,
}

impl AsFd for HeldDirectory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.directory.as_fd()
    }
}

impl HeldDirectory {
    /// Hold the real directory the user owns at `path`. A link or anything
    /// but a directory at `path` itself is refused.
    pub fn open(path: &Path, label: &str) -> Result<Self> {
        Ok(Self {
            directory: open_pinned_workspace_directory(path, label)?,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The held descriptor, for a Landlock rule or a bind.
    pub fn descriptor(&self) -> BorrowedFd<'_> {
        self.directory.as_fd()
    }

    /// A path that names exactly the held folder, through this process's
    /// descriptor, for an API that takes a path. A name below it is looked
    /// up in the held folder, never by the folder's own name again.
    pub fn pinned_path(&self) -> PathBuf {
        seeddesk_workflow::credential_mirror::pinned_directory_path(&self.directory)
    }

    /// The folder `relative` below this one, walking normal components only
    /// and creating missing ones with mode `0777` less the umask when
    /// `create` asks, as `create_or_verify_real_subdirectory` does.
    pub fn child(&self, relative: impl AsRef<Path>, create: Create) -> Result<Self> {
        self.child_with_mode(relative.as_ref(), create, 0o777)
    }

    /// [`Self::child`], creating missing components with `mode` less the
    /// umask. A component it creates is made durable in its parent.
    pub fn child_with_mode(&self, relative: &Path, create: Create, mode: u32) -> Result<Self> {
        let mut current: Option<Self> = None;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                bail!(
                    "{} must name a folder below {} by normal components only",
                    relative.display(),
                    self.path.display()
                );
            };
            let parent = current.as_ref().unwrap_or(self);
            let next = parent.step(name, create, mode)?;
            current = Some(next);
        }
        match current {
            Some(held) => Ok(held),
            None => self.try_clone(),
        }
    }

    /// Like `Self::child` for owner-only folders: creates components with `0700`, tightens the
    /// final component to `0700` if needed, and syncs it.
    pub fn private_child(&self, relative: impl AsRef<Path>) -> Result<Self> {
        let held = self.child_with_mode(relative.as_ref(), Create::IfMissing, 0o700)?;
        let mode = held
            .directory
            .metadata()
            .with_context(|| format!("inspect {}", held.path.display()))?
            .permissions()
            .mode()
            & 0o7777;
        if mode != 0o700 {
            held.set_mode(0o700)?;
            held.directory
                .sync_all()
                .with_context(|| format!("make the mode of {} durable", held.path.display()))?;
        }
        Ok(held)
    }

    fn step(&self, name: &OsStr, create: Create, mode: u32) -> Result<Self> {
        let path = self.path.join(name);
        let c_name = entry_name(name, &path)?;
        if create == Create::IfMissing {
            if unsafe { libc::mkdirat(self.raw(), c_name.as_ptr(), mode as libc::mode_t) } == 0 {
                self.directory
                    .sync_all()
                    .with_context(|| format!("make the new folder {} durable", path.display()))?;
            } else {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error).with_context(|| format!("create {}", path.display()));
                }
            }
        }
        let descriptor = unsafe {
            libc::openat(
                self.raw(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if descriptor < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ELOOP | libc::ENOTDIR) => in_the_way(&path),
                _ => anyhow::Error::new(error).context(format!("open {}", path.display())),
            });
        }
        let directory = unsafe { File::from_raw_fd(descriptor) };
        let metadata = directory
            .metadata()
            .with_context(|| format!("inspect {}", path.display()))?;
        if !metadata.is_dir() || metadata.uid() != effective_uid() {
            return Err(in_the_way(&path));
        }
        Ok(Self { directory, path })
    }

    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            directory: self
                .directory
                .try_clone()
                .with_context(|| format!("hold {} again", self.path.display()))?,
            path: self.path.clone(),
        })
    }

    /// Replace the file `name` with `bytes`, published whole. A link at the
    /// name is replaced, never written through.
    pub fn replace(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> Result<()> {
        self.replace_from(name, &mut &bytes[..], bytes.len() as u64)
    }

    pub fn replace_from(
        &self,
        name: impl AsRef<OsStr>,
        reader: &mut dyn Read,
        max_bytes: u64,
    ) -> Result<()> {
        let name = name.as_ref();
        let path = self.path.join(name);
        entry_name(name, &path)?;
        let mut replacement =
            seeddesk_atomic_file::Replacing::create_exact(self.pinned_path().join(name))
                .with_context(|| format!("stage {}", path.display()))?;
        let copied = io::copy(
            &mut reader.take(max_bytes.saturating_add(1)),
            &mut replacement,
        )
        .with_context(|| format!("write {}", path.display()))?;
        ensure!(
            copied <= max_bytes,
            "{} would be larger than {max_bytes} bytes",
            path.display()
        );
        replacement.flush()?;
        replacement
            .commit()
            .with_context(|| format!("write {}", path.display()))
    }

    /// Create the new file `name` with `mode` less the umask, open for
    /// writing. An entry already at the name, a link included, refuses it.
    pub fn create_new(&self, name: impl AsRef<OsStr>, mode: u32) -> Result<File> {
        let name = name.as_ref();
        let path = self.path.join(name);
        self.open_entry(
            name,
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            mode,
            &path,
        )
        .with_context(|| format!("create {}", path.display()))
    }

    /// Open the lock file `name` for reading and writing, creating it owner
    /// only when missing. Only a regular file the user owns is opened.
    pub fn open_or_create_lock(&self, name: impl AsRef<OsStr>) -> Result<File> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let file = match self.open_entry(name, libc::O_CREAT | libc::O_RDWR, 0o600, &path) {
            Ok(file) => file,
            Err(error) if is_link_error(&error) => return Err(in_the_way(&path)),
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!("open {}", path.display())))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect {}", path.display()))?;
        if !metadata.is_file() || metadata.uid() != effective_uid() {
            return Err(in_the_way(&path));
        }
        Ok(file)
    }

    /// Open the regular file `name` for reading: owned by the user, with one
    /// link, of at most `max_bytes`. Opening never waits, not even on a pipe.
    pub fn open_regular(&self, name: impl AsRef<OsStr>, max_bytes: u64) -> Result<File> {
        self.open_regular_file(name.as_ref(), max_bytes, true)?
            .with_context(|| format!("{} is missing", self.path.join(name.as_ref()).display()))
    }

    pub fn open_regular_if_present(
        &self,
        name: impl AsRef<OsStr>,
        max_bytes: u64,
    ) -> Result<Option<File>> {
        self.open_regular_file(name.as_ref(), max_bytes, true)
    }

    /// Allows nlink > 1 for files temporarily hard-linked during atomic publication.
    pub fn open_regular_shared(
        &self,
        name: impl AsRef<OsStr>,
        max_bytes: u64,
    ) -> Result<Option<File>> {
        self.open_regular_file(name.as_ref(), max_bytes, false)
    }

    fn open_regular_file(
        &self,
        name: &OsStr,
        max_bytes: u64,
        single_link: bool,
    ) -> Result<Option<File>> {
        let path = self.path.join(name);
        let file = match self.open_entry(name, libc::O_RDONLY | libc::O_NONBLOCK, 0, &path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if is_link_error(&error) => {
                bail!("{} is not a regular file", path.display())
            }
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!("open {}", path.display())))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect {}", path.display()))?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == effective_uid()
                && (!single_link || metadata.nlink() == 1),
            "{} is not a regular file of its own",
            path.display()
        );
        ensure!(
            metadata.len() <= max_bytes,
            "{} is larger than {max_bytes} bytes",
            path.display()
        );
        Ok(Some(file))
    }

    /// What stands at `name`, without following a link: `None` when nothing.
    pub fn entry(&self, name: impl AsRef<OsStr>) -> Result<Option<EntryKind>> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let c_name = entry_name(name, &path)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.raw(),
                c_name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("inspect {}", path.display()));
        }
        let stat = unsafe { stat.assume_init() };
        let owned = stat.st_uid == effective_uid();
        Ok(Some(match stat.st_mode & libc::S_IFMT {
            libc::S_IFDIR if owned => EntryKind::Directory,
            libc::S_IFREG if owned => EntryKind::File,
            _ => EntryKind::Other,
        }))
    }

    pub fn remove_file(&self, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let c_name = entry_name(name, &path)?;
        if unsafe { libc::unlinkat(self.raw(), c_name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("remove {}", path.display()));
        }
        Ok(())
    }

    /// Create the new folder `name` with `mode` less the umask and hold it:
    /// `None` when an entry, a link included, already stands at the name.
    pub fn create_new_child(&self, name: impl AsRef<OsStr>, mode: u32) -> Result<Option<Self>> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let c_name = entry_name(name, &path)?;
        if unsafe { libc::mkdirat(self.raw(), c_name.as_ptr(), mode as libc::mode_t) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("create {}", path.display()));
        }
        self.step(name, Create::Never, mode).map(Some)
    }

    /// Remove the empty folder `name`, never a link's target.
    pub fn remove_empty_folder(&self, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let c_name = entry_name(name, &path)?;
        if unsafe { libc::unlinkat(self.raw(), c_name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("remove {}", path.display()));
        }
        Ok(())
    }

    /// Remove `name` and everything below it, following no link.
    pub fn remove_tree(&self, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        let path = self.path.join(name);
        entry_name(name, &path)?;
        fs::remove_dir_all(self.pinned_path().join(name))
            .with_context(|| format!("remove {}", path.display()))
    }

    pub fn rename_to(
        &self,
        name: impl AsRef<OsStr>,
        other: &HeldDirectory,
        other_name: impl AsRef<OsStr>,
    ) -> Result<()> {
        self.rename(name.as_ref(), other, other_name.as_ref(), 0)
    }

    /// Move `name` here to `other_name` in `other`, only while nothing
    /// stands there. Whatever is at `name`, a link included, moves as it is.
    pub fn move_to(
        &self,
        name: impl AsRef<OsStr>,
        other: &HeldDirectory,
        other_name: impl AsRef<OsStr>,
    ) -> Result<()> {
        self.rename(
            name.as_ref(),
            other,
            other_name.as_ref(),
            libc::RENAME_NOREPLACE,
        )
    }

    fn rename(
        &self,
        name: &OsStr,
        other: &HeldDirectory,
        other_name: &OsStr,
        flags: libc::c_uint,
    ) -> Result<()> {
        let from = self.path.join(name);
        let to = other.path.join(other_name);
        let c_from = entry_name(name, &from)?;
        let c_to = entry_name(other_name, &to)?;
        if unsafe {
            libc::renameat2(
                self.raw(),
                c_from.as_ptr(),
                other.raw(),
                c_to.as_ptr(),
                flags,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(in_the_way(&to));
            }
            return Err(error)
                .with_context(|| format!("move {} to {}", from.display(), to.display()));
        }
        Ok(())
    }

    /// Give the file `name` the second name `new_name` in this folder, never
    /// replacing an entry: `false` when something already stands there.
    pub fn link(&self, name: impl AsRef<OsStr>, new_name: impl AsRef<OsStr>) -> Result<bool> {
        let (name, new_name) = (name.as_ref(), new_name.as_ref());
        let from = self.path.join(name);
        let to = self.path.join(new_name);
        let c_from = entry_name(name, &from)?;
        let c_to = entry_name(new_name, &to)?;
        if unsafe { libc::linkat(self.raw(), c_from.as_ptr(), self.raw(), c_to.as_ptr(), 0) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Ok(false);
            }
            return Err(error)
                .with_context(|| format!("link {} to {}", to.display(), from.display()));
        }
        Ok(true)
    }

    pub fn entries(&self) -> Result<fs::ReadDir> {
        read_pinned_workspace_directory(&self.directory, &self.path.display().to_string())
    }

    pub fn set_mode(&self, mode: u32) -> Result<()> {
        if unsafe { libc::fchmod(self.raw(), (mode & 0o7777) as libc::mode_t) } != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("set the mode of {}", self.path.display()));
        }
        Ok(())
    }

    /// Bind the held folder at `destination` in the sandbox `command`
    /// builds, from its descriptor, with its place in the check inside.
    pub fn bind(
        &self,
        binds: &mut DescriptorBinds,
        command: &Command,
        destination: &Path,
        writable: bool,
    ) -> Result<()> {
        binds
            .bind(command, self.descriptor(), destination, writable)
            .with_context(|| {
                format!(
                    "bind {} at {} in the sandbox",
                    self.path.display(),
                    destination.display()
                )
            })
    }

    /// Bind the opened regular `file` read-only at `destination`, as
    /// [`Self::bind`] does a folder.
    pub fn bind_file(
        binds: &mut DescriptorBinds,
        command: &Command,
        file: &File,
        destination: &Path,
    ) -> Result<()> {
        binds
            .bind(command, file.as_fd(), destination, false)
            .with_context(|| format!("bind {} in the sandbox", destination.display()))
    }

    fn open_entry(
        &self,
        name: &OsStr,
        flags: libc::c_int,
        mode: u32,
        path: &Path,
    ) -> io::Result<File> {
        let c_name = entry_name(name, path).map_err(io::Error::other)?;
        let descriptor = unsafe {
            libc::openat(
                self.raw(),
                c_name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::c_uint,
            )
        };
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(descriptor) })
    }

    fn raw(&self) -> libc::c_int {
        self.directory.as_raw_fd()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A real directory the user owns.
    Directory,
    /// A regular file the user owns.
    File,
    /// A link, a special file, or an entry of another owner.
    Other,
}

/// The refusal for an entry SeedDesk must not walk into or replace.
pub fn in_the_way(path: &Path) -> anyhow::Error {
    anyhow::anyhow!("{} is in the way: remove it", path.display())
}

fn is_link_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR))
}

fn effective_uid() -> libc::uid_t {
    unsafe { libc::geteuid() }
}

/// Reads `relative` under `checkout` as UTF-8 up to `limit` bytes without following symlinks or
/// blocking on special files; allows hard-linked regular files (e.g. canonical copies).
pub fn checkout_text(checkout: &Path, relative: &str, limit: u64) -> Option<String> {
    let (file, _) =
        seeddesk_core::beneath::open_regular_file(checkout, Path::new(relative)).ok()?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn entry_name(name: &OsStr, path: &Path) -> Result<CString> {
    let mut components = Path::new(name).components();
    ensure!(
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
        "{} must name one entry",
        path.display()
    );
    CString::new(name.as_bytes()).with_context(|| format!("{} contains a NUL byte", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn held(root: &Path) -> HeldDirectory {
        HeldDirectory::open(root, "test folder").unwrap()
    }

    #[test]
    fn a_child_walk_creates_folders_and_refuses_a_link_in_the_way() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        let anchor = held(&root);
        let created = anchor.child("a/b", Create::IfMissing).unwrap();
        assert_eq!(created.path(), root.join("a/b"));
        assert!(root.join("a/b").is_dir());

        symlink(&outside, root.join("link")).unwrap();
        let error = anchor.child("link/c", Create::IfMissing).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("{} is in the way: remove it", root.join("link").display())
        );
        assert!(!outside.join("c").exists());
        seeddesk_atomic_file::write(root.join("file"), b"x").unwrap();
        assert!(anchor
            .child("file", Create::Never)
            .unwrap_err()
            .to_string()
            .contains("is in the way"));
        assert!(anchor.child("missing", Create::Never).is_err());
        assert!(anchor.child("../escape", Create::IfMissing).is_err());
    }

    #[test]
    fn replacing_a_name_replaces_a_link_and_never_writes_through_it() {
        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("target");
        seeddesk_atomic_file::write(&target, b"kept").unwrap();
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        symlink(&target, root.join("file")).unwrap();
        held(&root).replace("file", b"new").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"kept");
        assert!(!fs::symlink_metadata(root.join("file"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(root.join("file")).unwrap(), b"new");
        assert!(held(&root)
            .replace_from("big", &mut &b"too long"[..], 3)
            .is_err());
        assert!(!root.join("big").exists());
    }

    #[test]
    fn regular_files_open_only_without_links_and_within_their_bound() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        let anchor = held(&root);
        seeddesk_atomic_file::write(root.join("file"), b"bytes").unwrap();
        let mut read = String::new();
        anchor
            .open_regular("file", 5)
            .unwrap()
            .read_to_string(&mut read)
            .unwrap();
        assert_eq!(read, "bytes");
        assert!(anchor.open_regular("file", 4).is_err());
        fs::hard_link(root.join("file"), root.join("second")).unwrap();
        assert!(anchor.open_regular("file", 5).is_err());
        assert!(anchor.open_regular_shared("file", 5).unwrap().is_some());
        symlink(root.join("file"), root.join("link")).unwrap();
        assert!(anchor.open_regular_shared("link", 5).is_err());
        assert!(anchor
            .open_regular_if_present("absent", 5)
            .unwrap()
            .is_none());
        let fifo = CString::new(root.join("pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(anchor.open_regular("pipe", 5).is_err());
        assert_eq!(anchor.entry("link").unwrap(), Some(EntryKind::Other));
        assert_eq!(anchor.entry("file").unwrap(), Some(EntryKind::File));
        assert_eq!(anchor.entry("absent").unwrap(), None);
    }

    #[test]
    fn a_move_never_replaces_what_stands_at_the_name() {
        let temporary = tempfile::tempdir().unwrap();
        let one = temporary.path().join("one");
        let two = temporary.path().join("two");
        fs::create_dir(&one).unwrap();
        fs::create_dir(&two).unwrap();
        fs::create_dir(one.join("tree")).unwrap();
        fs::create_dir(two.join("tree")).unwrap();
        let error = held(&one).move_to("tree", &held(&two), "tree").unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("{} is in the way: remove it", two.join("tree").display())
        );
        fs::remove_dir(two.join("tree")).unwrap();
        held(&one).move_to("tree", &held(&two), "tree").unwrap();
        assert!(two.join("tree").is_dir() && !one.join("tree").exists());
    }

    #[test]
    fn a_lock_file_is_created_once_and_a_link_at_its_name_is_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        let anchor = held(&root);
        anchor.open_or_create_lock("held.lock").unwrap();
        anchor.open_or_create_lock("held.lock").unwrap();
        let target = temporary.path().join("target");
        symlink(&target, root.join("other.lock")).unwrap();
        assert!(anchor
            .open_or_create_lock("other.lock")
            .unwrap_err()
            .to_string()
            .contains("is in the way"));
        assert!(!target.exists());
        assert!(anchor.create_new("held.lock", 0o600).is_err());
        anchor.remove_file("held.lock").unwrap();
        anchor.create_new("held.lock", 0o600).unwrap();
    }

    #[test]
    fn a_private_child_gets_owner_only_mode() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("open")).unwrap();
        fs::set_permissions(root.join("open"), fs::Permissions::from_mode(0o755)).unwrap();
        let anchor = held(&root);
        anchor.private_child("open").unwrap();
        anchor.private_child("new/deeper").unwrap();
        for path in ["open", "new", "new/deeper"] {
            assert_eq!(
                fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o7777,
                0o700,
                "{path}"
            );
        }
    }
}

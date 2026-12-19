//! Publish a file whole: a process waiting for it sees none of it or all of it.
//!
//! `std::fs::write` and `File::create` create a file before they fill it, so a
//! process that polls for the name and then reads the file can read nothing or
//! half of it. Clippy refuses both calls everywhere in `root/` (`root/clippy.toml`);
//! a write goes through here instead, and a statement that must write in place
//! carries `#[allow(clippy::disallowed_methods)]` with a comment
//! `// atomic-write: exempt <reason>`.
//!
//! The replacement API writes a new sibling file, then renames it over the
//! target in one step. It follows a symbolic link to the file the link names;
//! an existing file keeps its access ACL, permission bits, and owner where the
//! writer may keep it; a new file gets the mode the process's umask gives a
//! plain write.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `std::fs::write`, published whole.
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
    unpublished: bool,
}

impl Replacing {
    /// Start replacing `path`, which is untouched until [`Replacing::commit`].
    /// An existing target caps the stage's initial read/write permissions;
    /// a new target gets the permissions a plain write would get.
    pub fn create<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let target = target(path.as_ref())?;
        // A parent's default ACL may name readers that the target never had.
        // Keep every non-owner masked off until the intended ACL is installed.
        let mode = existing(&target)?.map_or(0o666, |metadata| metadata.mode() & 0o600);
        let (file, staged) = staged(&target, mode)?;
        Ok(Self {
            file: Some(file),
            staged,
            target,
            unpublished: true,
        })
    }

    /// The staged file, for what `Write` does not cover: its length or permissions.
    pub fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("an uncommitted replacement has its file")
    }

    /// Put the written content in place of the target, keeping an existing
    /// target's permissions. A new target keeps the staged file's permissions.
    pub fn commit(mut self) -> io::Result<()> {
        self.publish(None, false)
    }

    /// Publish durably with the chosen final permissions and flush the parent directory.
    pub fn commit_synced_with_permissions(
        mut self,
        permissions: fs::Permissions,
    ) -> io::Result<()> {
        self.publish(Some(permissions), true)
    }

    fn publish(&mut self, permissions: Option<fs::Permissions>, synced: bool) -> io::Result<()> {
        let file = self.file.take().expect("a replacement commits once");
        let mut final_permissions = permissions;
        if let Some(existing) = existing(&self.target)? {
            let mode = final_permissions
                .get_or_insert_with(|| fs::Permissions::from_mode(existing.mode() & 0o7777));
            let acl = access_acl(&self.target)?;
            let owner = (existing.uid(), existing.gid());
            let staged = file.metadata()?;
            if owner != (staged.uid(), staged.gid()) {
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
            file.sync_all()?;
        }
        drop(file);
        fs::rename(&self.staged, &self.target)?;
        self.unpublished = false;
        if synced {
            let parent = self
                .target
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(fs::canonicalize(parent)?)?.sync_all()?;
        }
        Ok(())
    }
}

const ACCESS_ACL: &str = "system.posix_acl_access";

fn access_acl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let size = match rustix::fs::getxattr_query(path, ACCESS_ACL) {
        Ok(size) => size,
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(io::Error::other)?;
    bytes.resize(size, 0);
    let count = rustix::fs::getxattr(path, ACCESS_ACL, bytes.as_mut_slice())?;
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
        drop(self.file.take());
        if self.unpublished {
            let _ = fs::remove_file(&self.staged);
        }
    }
}

fn target(path: &Path) -> io::Result<PathBuf> {
    let mut target = path.to_path_buf();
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
            unpublished: true,
        };
        drop(replacement);
        assert!(!target.exists());
        assert!(!stage.exists());
        assert_eq!(fs::read(&occupied).unwrap(), b"kept");
        assert!(stage_name(u32::MAX, u64::MAX).len() <= 56);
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
    fn ordinary_replacement_preserves_named_access_and_mask() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        write(&path, b"old").unwrap();
        let old = fs::metadata(&path).unwrap();
        let acl = named_acl(old.uid(), 6, 6);
        rustix::fs::setxattr(&path, ACCESS_ACL, &acl, rustix::fs::XattrFlags::empty()).unwrap();
        let mut replacing = Replacing::create(&path).unwrap();
        assert_eq!(replacing.file().metadata().unwrap().mode() & 0o777, 0o600);
        replacing.write_all(b"new").unwrap();
        replacing.commit().unwrap();
        let new = fs::metadata(&path).unwrap();
        assert_ne!(old.ino(), new.ino());
        assert_eq!(new.mode() & 0o777, 0o660);
        assert_eq!(access_acl(&path).unwrap(), Some(acl));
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
        assert!(access_acl(&path).unwrap().is_none());
        let mut replacing = Replacing::create(&path).unwrap();
        assert!(access_acl(&replacing.staged).unwrap().is_some());
        assert_eq!(replacing.file().metadata().unwrap().mode() & 0o777, 0o600);
        replacing.write_all(b"new").unwrap();
        replacing.commit().unwrap();
        assert!(access_acl(&path).unwrap().is_none());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        assert_eq!(fs::read(&path).unwrap(), b"new");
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

        replacing.commit().unwrap();
        write(&staged, "another writer's file").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new content");
        assert_eq!(fs::read(&staged).unwrap(), b"another writer's file");
    }

    #[test]
    fn a_missing_directory_fails_as_a_plain_write_fails() {
        let directory = tempfile::tempdir().unwrap();
        let error = write(directory.path().join("absent/file"), "x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

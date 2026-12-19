//! Resolve only a deliberately selected Open target, or pin one already
//! opened without following a link, retaining the opened kernel object
//! through document registration. Save never uses this path.
use super::*;
use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    kind: u32,
}

fn identity(metadata: &fs::Metadata) -> Identity {
    Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
        kind: metadata.mode() & libc::S_IFMT,
    }
}

pub struct SelectedOpen {
    pub path: PathBuf,
    descriptor: fs::File,
    identity: Identity,
}

impl SelectedOpen {
    pub fn identity_pair(&self) -> (u64, u64) {
        (self.identity.device, self.identity.inode)
    }

    pub fn matches_path(&self, path: &Path) -> Result<bool> {
        Ok(identity(&fs::metadata(path)?) == self.identity)
    }

    pub fn resolve(path: &Path, directory: bool, writable: bool) -> Result<Self> {
        let descriptor = fs::OpenOptions::new()
            .read(true)
            .write(writable)
            .custom_flags(
                libc::O_NONBLOCK | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 },
            )
            .open(path)
            .context("open the selected link target")?;
        let metadata = descriptor
            .metadata()
            .context("inspect the selected target")?;
        if metadata.nlink() == 0
            || if directory {
                !metadata.is_dir()
            } else {
                !metadata.is_file()
            }
        {
            bail!("the selected object has the wrong file type or has been deleted");
        }
        // The kernel names the object actually opened, including resolution of
        // intermediate and final links. Do not canonicalize the original alias
        // afterwards: it may already refer to another object.
        // descriptor-path: in-process this process reads the name of the document it opened
        let path = fs::read_link(format!("/proc/self/fd/{}", descriptor.as_raw_fd()))
            .context("resolve the opened document name")?;
        bounded_path(path.as_os_str().as_bytes())?;
        let selected = Self {
            path,
            descriptor,
            identity: identity(&metadata),
        };
        selected.revalidate()?;
        Ok(selected)
    }

    /// Pins an already link-free descriptor at link-free `path` without reopening; identity is
    /// taken from the descriptor, whose access mode must match `writable` (read-write vs
    /// read-only).
    pub fn from_descriptor(descriptor: OwnedFd, path: &Path, writable: bool) -> Result<Self> {
        bounded_path(path.as_os_str().as_bytes())?;
        // SAFETY: F_GETFL only inspects the live descriptor.
        let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error()).context("inspect the selected access");
        }
        let expected = if writable {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
        if flags & libc::O_PATH != 0 || flags & libc::O_ACCMODE != expected {
            bail!("the selected object was opened with the wrong access");
        }
        let descriptor = fs::File::from(descriptor);
        let metadata = descriptor
            .metadata()
            .context("inspect the selected target")?;
        if metadata.nlink() == 0 || !(metadata.is_file() || metadata.is_dir()) {
            bail!("the selected object has the wrong file type or has been deleted");
        }
        let selected = Self {
            path: path.to_owned(),
            descriptor,
            identity: identity(&metadata),
        };
        selected.revalidate()?;
        Ok(selected)
    }

    pub fn revalidate(&self) -> Result<()> {
        let current = fs::symlink_metadata(&self.path).context("inspect the resolved document")?;
        if identity(&current) != self.identity
            || identity(&self.descriptor.metadata()?) != self.identity
        {
            bail!("the selected document changed before it could be returned");
        }
        Ok(())
    }

    pub fn descriptor(&self) -> Result<OwnedFd> {
        self.revalidate()?;
        Ok(self.descriptor.try_clone()?.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn deliberate_open_resolves_file_and_directory_links_but_save_keeps_no_follow() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        seeddesk_atomic_file::write(&target, b"document").unwrap();
        let link = directory.path().join("alias");
        symlink("target", &link).unwrap();
        let open = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            directory.path(),
        );
        let selected = super::super::tests::selection(&link, false);
        let prepared = prepare_selection(
            None,
            &classify_caller(std::process::id()).unwrap(),
            &open,
            &selected,
        )
        .unwrap();
        assert_eq!(prepared.uris, [file_uri(&target.canonicalize().unwrap())]);
        assert_eq!(prepared._opened.len(), 1);
        let folder_link = directory.path().join("folder-alias");
        symlink(directory.path(), &folder_link).unwrap();
        assert!(SelectedOpen::resolve(&folder_link, true, false).is_ok());
        assert!(SelectedOpen::resolve(&folder_link, false, false).is_err());
        assert!(SelectedOpen::resolve(&link, true, false).is_err());
        let save = super::super::tests::request(FileChooserKind::SaveFile, directory.path());
        assert!(validated_paths(&save, &super::super::tests::selection(&link, true)).is_err());
    }

    #[test]
    fn replacing_a_resolved_target_refuses_the_grant_while_alias_changes_keep_the_chosen_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let other = directory.path().join("other");
        let link = directory.path().join("alias");
        seeddesk_atomic_file::write(&target, b"chosen").unwrap();
        seeddesk_atomic_file::write(&other, b"other").unwrap();
        symlink(&target, &link).unwrap();
        let selected = SelectedOpen::resolve(&link, false, false).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        selected.revalidate().unwrap();
        assert_eq!(selected.path, target);
        fs::rename(&target, directory.path().join("old")).unwrap();
        seeddesk_atomic_file::write(&target, b"replacement").unwrap();
        assert!(selected.revalidate().is_err());
        assert!(selected.descriptor().is_err());
    }

    #[test]
    fn open_access_matches_descriptor_mode_and_grants_only_explicit_editing() {
        let directory =
            tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = directory.path().join("file");
        seeddesk_atomic_file::write(&path, b"chosen").unwrap();
        let request = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            directory.path(),
        );
        let selection = super::super::tests::selection(&path, false);
        for caller in [
            super::super::tests::native(),
            super::super::tests::confined(),
        ] {
            for (access, mode, permissions) in [
                (
                    OpenAccess::ReadOnly,
                    libc::O_RDONLY,
                    vec!["read", "grant-permissions"],
                ),
                (
                    OpenAccess::Editable,
                    libc::O_RDWR,
                    vec!["read", "write", "grant-permissions"],
                ),
            ] {
                let opened = validated_selection(&caller, &request, &selection, access)
                    .unwrap()
                    .opened;
                let descriptor = opened[0].descriptor().unwrap();
                // SAFETY: F_GETFL only reads a live descriptor's status flags.
                assert_eq!(
                    unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE,
                    mode
                );
                assert_eq!(
                    document_permissions(access == OpenAccess::Editable),
                    permissions
                );
            }
            let save = super::super::tests::request(FileChooserKind::SaveFile, directory.path());
            assert!(validated_selection(
                &caller,
                &save,
                &super::super::tests::selection(&path, true),
                OpenAccess::Editable
            )
            .is_err());
        }
    }

    #[test]
    fn a_pin_from_a_descriptor_records_that_descriptors_identity_and_access() {
        use seeddesk_core::link_free::{open_link_free, ObjectKind};
        let directory =
            tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = directory.path().join("file");
        seeddesk_atomic_file::write(&path, b"chosen").unwrap();
        let opened = open_link_free(&path, ObjectKind::File, true).unwrap();
        let expected = fs::File::from(opened.try_clone().unwrap())
            .metadata()
            .unwrap();
        let pinned = SelectedOpen::from_descriptor(opened, &path, true).unwrap();
        assert_eq!(pinned.path, path);
        let descriptor = fs::File::from(pinned.descriptor().unwrap());
        // SAFETY: F_GETFL only reads a live descriptor's status flags.
        assert_eq!(
            unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE,
            libc::O_RDWR
        );
        let held = descriptor.metadata().unwrap();
        assert_eq!((held.dev(), held.ino()), (expected.dev(), expected.ino()));
        for (writable, asked) in [(true, false), (false, true)] {
            let opened = open_link_free(&path, ObjectKind::File, writable).unwrap();
            assert!(SelectedOpen::from_descriptor(opened, &path, asked).is_err());
        }
        let read_only = SelectedOpen::from_descriptor(
            open_link_free(directory.path(), ObjectKind::Folder, false).unwrap(),
            directory.path(),
            false,
        )
        .unwrap();
        // SAFETY: F_GETFL only reads a live descriptor's status flags.
        assert_eq!(
            unsafe { libc::fcntl(read_only.descriptor().unwrap().as_raw_fd(), libc::F_GETFL) }
                & libc::O_ACCMODE,
            libc::O_RDONLY
        );
        fs::rename(&path, directory.path().join("old")).unwrap();
        seeddesk_atomic_file::write(&path, b"replacement").unwrap();
        assert!(pinned.revalidate().is_err());
    }

    #[test]
    fn broken_cyclic_and_nonregular_links_fail_without_waiting_for_a_writer() {
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("link");
        symlink("missing", &link).unwrap();
        assert!(SelectedOpen::resolve(&link, false, false).is_err());
        fs::remove_file(&link).unwrap();
        symlink("link", &link).unwrap();
        assert!(SelectedOpen::resolve(&link, false, false).is_err());
        let fifo = directory.path().join("fifo");
        let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a complete pathname inside this test's directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        fs::remove_file(&link).unwrap();
        symlink(&fifo, &link).unwrap();
        assert!(SelectedOpen::resolve(&link, false, false).is_err());
    }
}

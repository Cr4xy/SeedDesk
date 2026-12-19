//! Shared host directories: package creation, runtime read-only verification.
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path},
};

pub const ROOT: &str = "/run/seeddesk";
pub const X11: &str = "/tmp/.X11-unix";
// The standalone component has no broker dependency; the parity test keeps
// this fixed package path bound to the shared location declaration.
pub(crate) const LAUNCH_OPERATION_LOCK: &str = "/run/lock/seeddesk-run.lock";

/// The only owners the launch-operation lock may have: root, which creates
/// it, and the installed desktop account, to which root hands it.
#[derive(Clone, Copy)]
struct LockOwners {
    root: u32,
    account: u32,
}
impl LockOwners {
    /// Whom to hand an existing inode to. Anyone else could open it, hold it
    /// for ever and write the acquisition record readers show, so another
    /// owner's inode is refused and never locked, changed or removed.
    fn handover(self, owner: u32) -> io::Result<Option<u32>> {
        if owner == self.account {
            Ok(None)
        } else if owner == self.root {
            Ok(Some(self.account))
        } else {
            Err(io::Error::other(format!(
                "the launch-operation lock belongs to another account (UID {owner}); \
                 restart the computer, or remove the file as root, then try again"
            )))
        }
    }
}

fn prepare_launch_lock_in(parent: &File, name: &OsStr, owners: LockOwners) -> io::Result<File> {
    if !parent.metadata()?.is_dir()
        || Path::new(name).components().count() != 1
        || !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
    {
        return Err(io::Error::other(
            "invalid launch-operation lock directory or name",
        ));
    }
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::other("invalid launch-operation lock name"))?;
    let flags = super::sys::O_RDWR
        | super::sys::O_NOFOLLOW
        | super::sys::O_CLOEXEC
        | super::sys::O_NONBLOCK;
    let open = |extra| -> io::Result<File> {
        super::sys::open_at(parent.as_fd(), &name, flags | extra, 0o600).map(File::from)
    };
    // Do not use O_CREAT on a safe account-created inode in a sticky parent:
    // protected_regular may refuse it. Never replace or truncate that inode.
    let file = match open(0) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match open(super::sys::O_CREAT | super::sys::O_EXCL) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open(0)?,
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other(
            "the launch-operation lock is not a regular file with one link",
        ));
    }
    // The account stages under this lock even below a 0755 parent, and an
    // earlier version left it root-owned 0666. Hand the same inode over in
    // place, owner before mode so the account can open it throughout; neither
    // change disturbs a lock already held on it, by old or new SeedDesk.
    if let Some(account) = owners.handover(metadata.uid())? {
        std::os::unix::fs::fchown(&file, Some(account), None)?;
    }
    if metadata.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let metadata = file.metadata()?;
    if metadata.uid() != owners.account || metadata.mode() & 0o7777 != 0o600 {
        return Err(io::Error::other(
            "the launch-operation lock did not become the desktop account's private file",
        ));
    }
    Ok(file)
}

fn prepare_launch_lock(path: &Path) -> io::Result<()> {
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(super::sys::O_DIRECTORY | super::sys::O_NOFOLLOW | super::sys::O_CLOEXEC)
        .open(
            path.parent()
                .ok_or_else(|| io::Error::other("launch-operation lock has no parent"))?,
        )?;
    if parent.metadata()?.uid() != 0 {
        return Err(io::Error::other(
            "the launch-operation lock directory is not root-owned",
        ));
    }
    prepare_launch_lock_in(
        &parent,
        path.file_name()
            .ok_or_else(|| io::Error::other("launch-operation lock has no name"))?,
        LockOwners {
            root: 0,
            account: super::policy::configured_uid()?,
        },
    )?;
    Ok(())
}

pub fn protected_directory(metadata: &fs::Metadata) -> bool {
    protected_directory_facts(metadata.uid(), metadata.mode())
}
fn protected_directory_facts(uid: u32, mode: u32) -> bool {
    mode & 0o170000 == 0o040000 && uid == 0 && mode & 0o022 == 0
}
fn x11_directory_facts(uid: u32, mode: u32) -> bool {
    mode & 0o170000 == 0o040000 && uid == 0
        // Existing administrator-private directories (such as 0711) stay
        // private. A shared writable directory must have the sticky bit.
        && (mode & 0o022 == 0 || mode & 0o1000 != 0)
}
pub fn x11_directory(metadata: &fs::Metadata) -> bool {
    x11_directory_facts(metadata.uid(), metadata.mode())
}
pub fn verify_x11(path: &Path) -> io::Result<()> {
    if x11_directory(&fs::symlink_metadata(path)?) {
        Ok(())
    } else {
        Err(io::Error::other(
            "the machine X11 directory is not a protected root directory; run sudo make run-fast",
        ))
    }
}
fn unit_identity(uid: u32, parent: i32, group: &str, wanted: &str) -> bool {
    uid == 0
        && parent == 1
        && group
            .lines()
            .any(|line| line.strip_prefix("0::") == Some(wanted))
}
pub fn require_unit(group: &str) -> io::Result<()> {
    if !unit_identity(
        super::sys::euid(),
        std::os::unix::process::parent_id() as i32,
        &fs::read_to_string("/proc/self/cgroup")?,
        group,
    ) {
        return Err(io::Error::other(
            "this personality requires its fixed package-owned system unit",
        ));
    }
    Ok(())
}
pub fn prepare() -> io::Result<()> {
    require_unit("/system.slice/seeddesk-host-runtime.service")?;
    verify_x11(Path::new("/tmp"))?;
    for (name, mode) in [(ROOT, 0o711), (X11, 0o1777)] {
        let path = Path::new(name);
        match fs::DirBuilder::new().mode(mode).create(path) {
            Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(mode))?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let metadata = fs::symlink_metadata(path)?;
        if !(if name == ROOT {
            protected_directory(&metadata)
        } else {
            x11_directory(&metadata)
        }) {
            return Err(io::Error::other(
                "host runtime directory has an unsafe owner or mode",
            ));
        }
    }
    prepare_launch_lock(Path::new(LAUNCH_OPERATION_LOCK)).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("prepare launch-operation lock {LAUNCH_OPERATION_LOCK}: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_diagnostics::{
        publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance,
    };

    fn scratch_lock() -> (tempfile::TempDir, File, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(LAUNCH_OPERATION_LOCK.trim_start_matches('/'));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        let parent = File::open(path.parent().unwrap()).unwrap();
        (root, parent, path)
    }

    #[test]
    fn launch_lock_matches_the_shared_location_table() {
        assert_eq!(
            LAUNCH_OPERATION_LOCK,
            crate::locations::LAUNCH_OPERATION_LOCK_PATH
        );
    }

    /// Unprivileged tests stand in for root with their own UID: the files
    /// they create are then "root-created" and the account is the same UID.
    fn test_owners() -> LockOwners {
        let uid = super::super::sys::euid();
        LockOwners {
            root: uid,
            account: uid,
        }
    }

    #[test]
    fn lock_owners_hand_roots_inode_to_the_account_and_refuse_anyone_else() {
        let owners = LockOwners {
            root: 0,
            account: 1000,
        };
        assert_eq!(owners.handover(1000).unwrap(), None);
        assert_eq!(owners.handover(0).unwrap(), Some(1000));
        for foreign in [1, 999, 1001, 65534, u32::MAX] {
            let error = owners.handover(foreign).unwrap_err();
            assert!(error
                .to_string()
                .contains(&format!("belongs to another account (UID {foreign})")));
        }
    }

    #[test]
    fn cold_launch_lock_is_the_accounts_private_file_under_a_private_parent() {
        let (_root, parent, path) = scratch_lock();
        let file =
            prepare_launch_lock_in(&parent, path.file_name().unwrap(), test_owners()).unwrap();
        let metadata = file.metadata().unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        assert_eq!(metadata.uid(), super::super::sys::euid());
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(parent.metadata().unwrap().mode() & 0o7777, 0o755);
        assert_eq!(fs::metadata(path).unwrap().ino(), metadata.ino());
    }

    #[test]
    fn preparing_an_existing_shared_launch_lock_keeps_its_held_inode_and_record() {
        let (_root, parent, path) = scratch_lock();
        // An earlier version's world-writable inode, held through another
        // descriptor while it is handed over.
        seeddesk_root_atomic_file::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let original = File::options().read(true).write(true).open(&path).unwrap();
        let purpose = CrossProcessLockPurpose::LauncherLaunch;
        let held = HeldFlock::acquire(original, LockMode::Exclusive, true, purpose)
            .unwrap()
            .unwrap();
        publish_lock_context(
            held.file(),
            purpose,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
            // The spawner reads no wall clock; a fixed acquisition time
            // stands for the controller's reading.
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        )
        .unwrap();
        let before = held.file().metadata().unwrap();
        let record = fs::read(&path).unwrap();
        assert!(!record.is_empty());
        let prepared =
            prepare_launch_lock_in(&parent, path.file_name().unwrap(), test_owners()).unwrap();
        let after = prepared.metadata().unwrap();
        assert_eq!(
            (after.dev(), after.ino(), after.uid(), after.mode() & 0o7777),
            (before.dev(), before.ino(), before.uid(), 0o600)
        );
        assert_eq!(fs::read(&path).unwrap(), record);
        assert!(
            HeldFlock::acquire(prepared, LockMode::Exclusive, true, purpose)
                .unwrap()
                .is_err()
        );
        drop(held);
        let prepared =
            prepare_launch_lock_in(&parent, path.file_name().unwrap(), test_owners()).unwrap();
        assert!(
            HeldFlock::acquire(prepared, LockMode::Exclusive, true, purpose)
                .unwrap()
                .is_ok()
        );
    }

    #[test]
    fn launch_lock_preparation_refuses_another_accounts_inode_unchanged() {
        let (_root, parent, path) = scratch_lock();
        seeddesk_root_atomic_file::write(&path, b"forged acquisition").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let before = fs::symlink_metadata(&path).unwrap();
        // Neither root nor the account owns the test's file here.
        let uid = super::super::sys::euid();
        let owners = LockOwners {
            root: uid.wrapping_add(1),
            account: uid.wrapping_add(2),
        };
        let error = prepare_launch_lock_in(&parent, path.file_name().unwrap(), owners).unwrap_err();
        assert!(error.to_string().contains("belongs to another account"));
        let after = fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            (after.dev(), after.ino(), after.uid(), after.mode()),
            (before.dev(), before.ino(), before.uid(), before.mode())
        );
        assert_eq!(fs::read(&path).unwrap(), b"forged acquisition");
    }

    #[test]
    fn launch_lock_preparation_refuses_unsafe_objects_without_replacing_them() {
        for shape in ["symlink", "directory", "fifo", "hard-link"] {
            let (_root, parent, path) = scratch_lock();
            let target = path.with_file_name("unchanged-target");
            seeddesk_root_atomic_file::write(&target, b"unchanged").unwrap();
            let target_before = fs::metadata(&target).unwrap();
            match shape {
                "symlink" => std::os::unix::fs::symlink(&target, &path).unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                "fifo" => {
                    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
                "hard-link" => fs::hard_link(&target, &path).unwrap(),
                _ => unreachable!(),
            }
            let before = fs::symlink_metadata(&path).unwrap();
            assert!(
                prepare_launch_lock_in(&parent, path.file_name().unwrap(), test_owners()).is_err(),
                "{shape}"
            );
            let after = fs::symlink_metadata(&path).unwrap();
            assert_eq!(
                (after.dev(), after.ino(), after.mode()),
                (before.dev(), before.ino(), before.mode())
            );
            let target_after = fs::metadata(&target).unwrap();
            assert_eq!(
                (target_after.ino(), target_after.mode()),
                (target_before.ino(), target_before.mode())
            );
            assert_eq!(fs::read(&target).unwrap(), b"unchanged");
        }
    }
    #[test]
    fn fixed_personalities_refuse_an_account_or_other_parent_group() {
        let wanted = "/seeddesk-background-work.service/work";
        assert!(unit_identity(0, 1, &format!("0::{wanted}\n"), wanted));
        for (uid, parent, group) in [
            (1000, 1, wanted),
            (0, 42, wanted),
            (0, 1, "/user.slice"),
            (0, 1, "/seeddesk-background-work.service"),
        ] {
            assert!(!unit_identity(
                uid,
                parent,
                &format!("0::{group}\n"),
                wanted
            ));
        }
    }
    #[test]
    fn root_parent_and_shared_x11_have_distinct_write_rules() {
        assert!(protected_directory_facts(0, 0o40711));
        assert!(x11_directory_facts(0, 0o40711));
        assert!(!protected_directory_facts(0, 0o41777));
        assert!(x11_directory_facts(0, 0o41777));
        for (uid, mode) in [(0, 0o40777), (1000, 0o40711), (0, 0o120777)] {
            assert!(!protected_directory_facts(uid, mode));
            assert!(!x11_directory_facts(uid, mode));
        }
    }
}

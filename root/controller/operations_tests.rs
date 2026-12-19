use super::*;
use std::{
    cell::RefCell,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

/// The unprivileged test's own UID stands in for the installed account.
fn test_owners() -> crate::operation_lock::LockOwners {
    crate::operation_lock::LockOwners {
        root: |uid| uid == 0,
        account: Some(rustix::process::geteuid().as_raw()),
        acting: None,
    }
}

fn account_lock(path: &Path) -> File {
    let parent = File::open(path.parent().unwrap()).unwrap();
    crate::operation_lock::open_in(&parent, path.file_name().unwrap(), test_owners())
        .unwrap()
        .0
}

#[test]
fn cleanup_stops_before_recovering_and_holds_the_operation_lock_through_both() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    assert!(!rustix::process::geteuid().is_root());
    seeddesk_root_atomic_file::write(&path, b"previous acquisition").unwrap();
    assert_eq!(
        path.metadata().unwrap().uid(),
        rustix::process::geteuid().as_raw()
    );
    let events = RefCell::new(Vec::new());
    run(
        account_lock(&path),
        true,
        || {
            assert!(acquire(
                account_lock(&path),
                CrossProcessLockPurpose::LauncherLaunch,
                true
            )
            .is_err());
            assert!(acquire(
                account_lock(&path),
                CrossProcessLockPurpose::LauncherUninstall,
                true
            )
            .is_err());
            events.borrow_mut().push("stop");
            Ok(())
        },
        || {
            assert_eq!(*events.borrow(), ["stop"]);
            assert!(acquire(
                account_lock(&path),
                CrossProcessLockPurpose::LauncherStop,
                true
            )
            .is_err());
            events.borrow_mut().push("recover");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(*events.borrow(), ["stop", "recover"]);
    acquire(
        account_lock(&path),
        CrossProcessLockPurpose::LauncherLaunch,
        true,
    )
    .unwrap();
}

#[test]
fn a_live_setup_or_uninstall_holder_prevents_stop_and_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    for purpose in [
        CrossProcessLockPurpose::LauncherLaunch,
        CrossProcessLockPurpose::LauncherUninstall,
    ] {
        let held = acquire(account_lock(&path), purpose, true).unwrap();
        for cleanup in [false, true] {
            assert!(run(
                account_lock(&path),
                cleanup,
                || panic!("stop must wait"),
                || panic!("recovery must wait")
            )
            .is_err());
        }
        drop(held);
    }
    assert!(run(
        account_lock(&path),
        true,
        || anyhow::bail!("stop failed"),
        || panic!("a failed stop must not recover")
    )
    .is_err());
    run(
        account_lock(&path),
        false,
        || Ok(()),
        || panic!("stop must not recover"),
    )
    .unwrap();
}

#[test]
fn shared_opener_keeps_existing_permissions_and_rejects_untrusted_parents_and_links() {
    assert!(!rustix::process::geteuid().is_root());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let parent = File::open(directory.path()).unwrap();
    seeddesk_root_atomic_file::write(&path, b"previous acquisition").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let (file, created) =
        crate::operation_lock::open_in(&parent, path.file_name().unwrap(), test_owners()).unwrap();
    assert!(!created);
    assert_eq!(
        file.metadata().unwrap().uid(),
        rustix::process::geteuid().as_raw()
    );
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(rustix::io::fcntl_getfd(&file)
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));
    assert!(rustix::fs::fcntl_getfl(&file)
        .unwrap()
        .contains(rustix::fs::OFlags::NONBLOCK));
    assert!(crate::operation_lock::open(&path, test_owners())
        .unwrap_err()
        .to_string()
        .contains("directory is not root-owned"));
    let alias = directory.path().join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(
        crate::operation_lock::open_in(&parent, path.file_name().unwrap(), test_owners()).is_err()
    );
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    assert!(
        crate::operation_lock::open_in(&parent, alias.file_name().unwrap(), test_owners()).is_err()
    );
    let (created_file, created) =
        crate::operation_lock::open_in(&parent, std::ffi::OsStr::new("new.lock"), test_owners())
            .unwrap();
    assert!(created);
    assert_eq!(created_file.metadata().unwrap().mode() & 0o7777, 0o600);
    assert_eq!(
        created_file.metadata().unwrap().uid(),
        rustix::process::geteuid().as_raw()
    );
}

#[test]
fn lock_owners_hand_roots_inode_to_the_account_and_refuse_anyone_else() {
    let installed = crate::operation_lock::LockOwners {
        root: |uid| uid == 0,
        account: Some(1000),
        acting: None,
    };
    assert_eq!(installed.handover(1000).unwrap(), None);
    assert_eq!(installed.handover(0).unwrap(), Some(1000));
    // Setup gives the lock to the account it installs for before the package
    // names that account; the controller it runs meanwhile keeps that lock.
    let switching = crate::operation_lock::LockOwners {
        acting: Some(1001),
        ..installed
    };
    assert_eq!(switching.handover(1001).unwrap(), None);
    assert_eq!(switching.handover(0).unwrap(), Some(1000));
    // Before an account is installed only root's own inode is usable.
    let fresh = crate::operation_lock::LockOwners {
        root: |uid| uid == 0,
        account: None,
        acting: None,
    };
    assert_eq!(fresh.handover(0).unwrap(), None);
    for (owners, foreign) in [
        (installed, 1),
        (installed, 1001),
        (installed, u32::MAX),
        (switching, 1002),
        (fresh, 1000),
    ] {
        let error = owners.handover(foreign).unwrap_err().to_string();
        assert!(
            error.contains(&format!("belongs to another account (UID {foreign})")),
            "{error}"
        );
        assert!(error.contains(crate::locations::LAUNCH_OPERATION_LOCK_PATH));
    }
}

#[test]
fn a_shared_lock_becomes_private_in_place_while_another_holder_keeps_it() {
    assert!(!rustix::process::geteuid().is_root());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let parent = File::open(directory.path()).unwrap();
    // An earlier version's world-writable inode, held by a running operation.
    seeddesk_root_atomic_file::write(&path, b"").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    let before = path.metadata().unwrap();
    let held = acquire(
        File::options().read(true).write(true).open(&path).unwrap(),
        CrossProcessLockPurpose::LauncherLaunch,
        true,
    )
    .unwrap();
    let record = fs::read(&path).unwrap();
    assert!(!record.is_empty());
    // The test's UID plays root here, before any account is installed.
    let (file, created) = crate::operation_lock::open_in(
        &parent,
        path.file_name().unwrap(),
        crate::operation_lock::LockOwners {
            root: |uid| uid == rustix::process::geteuid().as_raw(),
            account: None,
            acting: None,
        },
    )
    .unwrap();
    assert!(!created);
    let after = file.metadata().unwrap();
    assert_eq!(
        (after.dev(), after.ino(), after.uid(), after.mode() & 0o7777),
        (before.dev(), before.ino(), before.uid(), 0o600)
    );
    assert_eq!(fs::read(&path).unwrap(), record);
    assert!(acquire(file, CrossProcessLockPurpose::LauncherStop, true).is_err());
    drop(held);
    acquire(
        account_lock(&path),
        CrossProcessLockPurpose::LauncherStop,
        true,
    )
    .unwrap();
}

#[test]
fn another_accounts_lock_is_refused_unchanged() {
    assert!(!rustix::process::geteuid().is_root());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let parent = File::open(directory.path()).unwrap();
    seeddesk_root_atomic_file::write(&path, b"forged acquisition").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    let before = path.metadata().unwrap();
    // Neither root nor the installed account owns the test's file here.
    let owners = crate::operation_lock::LockOwners {
        root: |uid| uid == 0,
        account: Some(rustix::process::geteuid().as_raw().wrapping_add(1)),
        acting: Some(rustix::process::geteuid().as_raw().wrapping_add(2)),
    };
    let error = crate::operation_lock::open_in(&parent, path.file_name().unwrap(), owners)
        .unwrap_err()
        .to_string();
    assert!(error.contains("belongs to another account"), "{error}");
    let after = path.metadata().unwrap();
    assert_eq!(
        (after.dev(), after.ino(), after.uid(), after.mode()),
        (before.dev(), before.ino(), before.uid(), before.mode())
    );
    assert_eq!(fs::read(&path).unwrap(), b"forged acquisition");
}

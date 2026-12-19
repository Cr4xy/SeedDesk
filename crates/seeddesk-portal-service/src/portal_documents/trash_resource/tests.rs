use super::*;
use std::{
    ffi::OsStr,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::PathBuf,
};

fn fixture(name: &OsStr) -> (tempfile::TempDir, PathBuf, File) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(name);
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(b"original").unwrap();
    (directory, path, file)
}

/// Temporary names are used only as controlled mapping fixtures, never through
/// the public resolver's persistent-path/storage policy. Those refusals have
/// their own tests; mapping fixtures call only revalidate_view.
fn resource(path: &Path, file: File) -> TrashResource {
    let pid = std::process::id();
    let caller = classify_caller(pid).unwrap();
    let mounts = MountTable::read_current().unwrap();
    let root = open_caller_root(pid, &mounts).unwrap();
    let entry = CheckedEntry::from_file(file, path, &mounts).unwrap();
    let origin =
        open_resource::resolve(None, pid, entry.file().try_clone().unwrap().into(), true).unwrap();
    TrashResource {
        entry,
        origin,
        caller,
        root_identity: FileIdentity::read_fd(&root).unwrap(),
        caller_root: root,
    }
}

#[test]
fn ordinary_caller_view_pins_raw_name_and_detects_replacement() {
    let (directory, path, file) = fixture(OsStr::from_bytes(b"literal-\xff (deleted)"));
    let resource = resource(&path, file);
    let mounts = MountTable::read_current().unwrap();
    assert_eq!(
        resource.entry().basename().as_bytes(),
        b"literal-\xff (deleted)"
    );
    resource.revalidate_view(&mounts).unwrap();
    verify_caller_view(
        &resource.caller_root,
        &path,
        resource.entry.identity(),
        &mounts,
    )
    .unwrap();
    let moved = directory.path().join("moved");
    fs::rename(&path, &moved).unwrap();
    let replacement = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    assert!(matches!(
        verify_caller_view(
            &resource.caller_root,
            &path,
            resource.entry.identity(),
            &mounts
        ),
        Err(TrashResourceError::UnsupportedMapping)
    ));
    assert!(resource.revalidate_view(&mounts).is_err());
    assert_ne!(
        FileIdentity::read_fd(&replacement).unwrap(),
        resource.entry.identity()
    );
    assert_eq!(fs::read(moved).unwrap(), b"original");
}

#[test]
fn caller_start_identity_is_rechecked_before_storage() {
    let (_directory, path, file) = fixture(OsStr::new("file"));
    let mut resource = resource(&path, file);
    let CallerAccess::Native { start_ticks, .. } = &mut resource.caller else {
        panic!("fixture caller must be native");
    };
    *start_ticks += 1;
    assert!(matches!(
        resource.revalidate_view(&MountTable::read_current().unwrap()),
        Err(TrashResourceError::CallerGone)
    ));
    assert_eq!(fs::read(path).unwrap(), b"original");
}

#[test]
fn symlinked_caller_names_and_wrong_root_do_not_translate_to_a_host_file() {
    let (directory, path, file) = fixture(OsStr::new("file"));
    let expected = FileIdentity::read_fd(&file).unwrap();
    let mounts = MountTable::read_current().unwrap();
    let root = open_caller_root(std::process::id(), &mounts).unwrap();
    let link = directory.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(matches!(
        verify_caller_view(&root, &link, expected, &mounts),
        Err(TrashResourceError::UnsupportedMapping)
    ));
    let different_root = File::open(directory.path()).unwrap();
    assert!(matches!(
        verify_caller_view(&different_root, &path, expected, &mounts),
        Err(TrashResourceError::UnsupportedMapping)
    ));
    verify_caller_view(&root, &path, expected, &mounts).unwrap();
}

#[test]
fn public_resolver_refuses_private_temporary_and_unknown_caller_views() {
    let (_directory, _path, file) = fixture(OsStr::new("file"));
    assert!(matches!(
        resolve(std::process::id(), file.into()),
        Err(TrashResourceError::UnsupportedMapping)
    ));
    let (_directory, _path, file) = fixture(OsStr::new("file"));
    assert!(matches!(
        resolve(0, file.into()),
        Err(TrashResourceError::CallerIdentity)
    ));
    assert!(matches!(
        native_pid(&CallerAccess::Flatpak {
            pid: 1,
            start_ticks: 1,
            application_id: "org.example.Test".into()
        }),
        Err(TrashResourceError::UnsupportedMapping)
    ));
    for path in [
        "/tmp/a",
        "/var/tmp/a",
        "/run/user/1/doc/a",
        "/proc/a",
        "/sys/a",
        "/dev/a",
        "relative",
        "/home/test/../a",
    ] {
        assert!(!persistent_path(Path::new(path)), "{path}");
    }
    assert!(persistent_path(Path::new("/home/test/a (deleted)")));
    assert!(persistent_path(Path::new(OsStr::from_bytes(
        b"/home/test/name-\xff"
    ))));
    assert!(persistent_path(Path::new("/temporary-looking-name")));
}

#[test]
fn public_source_mount_requires_persistent_local_storage() {
    let path = Path::new("/home/test/private/file");
    assert!(persistent_path(path));
    for filesystem in [
        "ext2",
        "ext3",
        "ext4",
        "btrfs",
        "xfs",
        "f2fs",
        "bcachefs",
        "zfs",
        "jfs",
        "reiserfs",
        "nilfs2",
        "tmpfs",
        "ramfs",
        "overlay",
        "fuse.sshfs",
        "nfs",
        "unknown",
    ] {
        let mountinfo = format!(
            "41 40 8:1 / / rw - ext4 /dev/test rw\n52 41 8:2 / /home/test/private rw - {filesystem} /dev/source rw\n"
        );
        let mounts = MountTable::from_bytes(mountinfo.as_bytes()).unwrap();
        let supported = !matches!(
            filesystem,
            "tmpfs" | "ramfs" | "overlay" | "fuse.sshfs" | "nfs" | "unknown"
        );
        assert_eq!(
            require_source_mount(&mounts, path, 52).is_ok(),
            supported,
            "{filesystem}"
        );
        assert!(require_source_mount(&mounts, path, 41).is_err());
        assert!(require_source_mount(&mounts, path.parent().unwrap(), 52).is_err());
        // This policy does not narrow generic traversal's local mount kinds.
        if matches!(filesystem, "tmpfs" | "ramfs" | "overlay") {
            assert!(mounts.mount_for(path).unwrap().supports_local_files());
        }
        let readonly = MountTable::from_bytes(mountinfo.replace(" rw", " ro").as_bytes()).unwrap();
        assert!(require_source_mount(&readonly, path, 52).is_err());
    }
}

#[test]
fn public_resolver_accepts_persistent_raw_entry_and_refuses_replacement() {
    seeddesk_test_seal::seal_test!(persistent_filesystem);
    let directory = seeddesk_test_seal::persistent_filesystem();
    let basename = OsStr::from_bytes(b"literal-\xff (deleted)");
    let path = directory.join(basename);
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(b"original").unwrap();
    let expected = FileIdentity::read_fd(&file).unwrap();
    let pid = std::process::id();
    let resource = resolve(pid, file.into()).unwrap();
    assert!(matches!(resource.caller, CallerAccess::Native { pid: caller, .. } if caller == pid));
    assert_eq!(resource.entry().logical_path(), path);
    assert_eq!(resource.entry().basename().as_bytes(), basename.as_bytes());
    assert_eq!(resource.entry().identity(), expected);
    resource.revalidate().unwrap();

    let moved = directory.join("held-original");
    fs::rename(&path, &moved).unwrap();
    let mut replacement = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    replacement.write_all(b"replacement").unwrap();
    assert!(resource.revalidate().is_err());
    assert_ne!(FileIdentity::read_fd(&replacement).unwrap(), expected);
    assert_eq!(
        FileIdentity::read_fd(resource.entry().file()).unwrap(),
        expected
    );
    // Observation never moves, deletes or overwrites either disposable object.
    assert_eq!(fs::read(&moved).unwrap(), b"original");
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

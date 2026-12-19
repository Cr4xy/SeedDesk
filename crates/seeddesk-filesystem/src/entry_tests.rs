use super::*;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{symlink, PermissionsExt},
};

fn fixture(name: &OsStr) -> (tempfile::TempDir, PathBuf, MountTable) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(name);
    write_new(&path, b"original");
    let mounts = MountTable::read_current().unwrap();
    (directory, path, mounts)
}

fn write_new(path: &Path, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
}

fn writable(path: &Path) -> File {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}

fn checked(path: &Path, mounts: &MountTable) -> CheckedEntry {
    CheckedEntry::from_file(writable(path), path, mounts).unwrap()
}

fn changed_mount(id: u64, change: impl Fn(&mut Vec<Vec<u8>>)) -> MountTable {
    let bytes = fs::read("/proc/self/mountinfo").unwrap();
    let mut output = Vec::new();
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let mut fields: Vec<_> = line
            .split(|byte| *byte == b' ')
            .map(<[u8]>::to_vec)
            .collect();
        if fields[0] == id.to_string().as_bytes() {
            change(&mut fields);
        }
        output.extend(fields.join(&b' '));
        output.push(b'\n');
    }
    MountTable::from_bytes(&output).unwrap()
}

#[test]
fn regular_descriptor_preserves_raw_names_and_deleted_suffix() {
    for name in [
        OsStr::from_bytes(b"name-\xff"),
        OsStr::new("literal (deleted)"),
    ] {
        let (_directory, path, mounts) = fixture(name);
        let entry = checked(&path, &mounts);
        assert_eq!(entry.basename().as_bytes(), name.as_bytes());
        assert_eq!(
            entry.logical_path().as_os_str().as_bytes(),
            path.as_os_str().as_bytes()
        );
        assert_eq!(
            entry.identity(),
            FileIdentity::read_fd(entry.file()).unwrap()
        );
        assert_eq!(
            descriptor_mount_id(entry.file()).unwrap(),
            entry.identity().mount_id
        );
        assert_eq!(entry.access_flags() & libc::O_ACCMODE, libc::O_RDWR);
        entry.revalidate(&mounts).unwrap();
    }
}

#[test]
fn descriptor_access_mode_is_not_a_path_permission_claim() {
    let (_directory, path, mounts) = fixture(OsStr::new("access"));
    let readonly = File::open(&path).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(readonly, &path, &mounts),
        Err(EntryError::AccessMode)
    ));
    let writeonly = fs::OpenOptions::new().write(true).open(&path).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(writeonly, &path, &mounts),
        Err(EntryError::AccessMode)
    ));
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: terminated disposable fixture name, no mutation, new descriptor.
    let fd = unsafe { libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: the successful open owns this descriptor exactly once.
    let path_only = unsafe { File::from_raw_fd(fd) };
    assert!(matches!(
        CheckedEntry::from_file(path_only, &path, &mounts),
        Err(EntryError::AccessMode)
    ));
    let parent = File::open(path.parent().unwrap()).unwrap();
    assert_eq!(
        FileIdentity::read_at(&parent, path.file_name().unwrap()).unwrap(),
        FileIdentity::read_fd(&writable(&path)).unwrap()
    );
}

#[test]
fn unlinked_descriptor_is_refused_without_stripping_its_kernel_name() {
    let (_directory, path, mounts) = fixture(OsStr::new("literal (deleted)"));
    let file = writable(&path);
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(file, &path, &mounts),
        Err(EntryError::Unlinked)
    ));
}

#[test]
fn rename_and_replacement_do_not_retarget_the_held_original() {
    let (directory, path, mounts) = fixture(OsStr::new("before"));
    let entry = checked(&path, &mounts);
    let after = directory.path().join("after");
    fs::rename(&path, &after).unwrap();
    assert!(entry.revalidate(&mounts).is_err());
    entry.verify_source_parent(&mounts).unwrap();
    entry
        .verify_at(entry.parent(), OsStr::new("after"))
        .unwrap();
    write_new(&path, b"replacement");
    assert!(matches!(
        entry.revalidate(&mounts),
        Err(EntryError::IdentityChanged)
    ));
    assert!(matches!(
        entry.verify_at(entry.parent(), OsStr::new("before")),
        Err(EntryError::IdentityChanged)
    ));
    let mut bytes = Vec::new();
    entry
        .file()
        .try_clone()
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"original");
    // Restoration can only be considered after the occupant is accounted for;
    // the entry checker itself moves/deletes nothing and preserves both files.
    assert!(after.exists());
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[test]
fn deletion_after_admission_invalidates_the_entry() {
    let (_directory, path, mounts) = fixture(OsStr::new("delete"));
    let entry = checked(&path, &mounts);
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        entry.revalidate(&mounts),
        Err(EntryError::Unlinked)
    ));
}

#[test]
fn replaced_parent_cannot_redirect_the_pinned_directory() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("folder");
    fs::create_dir(&parent).unwrap();
    let path = parent.join("file");
    write_new(&path, b"original");
    let mounts = MountTable::read_current().unwrap();
    let entry = checked(&path, &mounts);
    let old = directory.path().join("old-folder");
    fs::rename(&parent, &old).unwrap();
    fs::create_dir(&parent).unwrap();
    write_new(&path, b"replacement");
    assert!(matches!(
        entry.revalidate(&mounts),
        Err(EntryError::ParentChanged)
    ));
    assert!(matches!(
        entry.verify_source_parent(&mounts),
        Err(EntryError::ParentChanged)
    ));
    entry.verify_at(entry.parent(), OsStr::new("file")).unwrap();
    assert_eq!(fs::read(old.join("file")).unwrap(), b"original");
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[test]
fn symlink_name_and_ancestor_and_nonregular_objects_are_refused() {
    let (directory, path, mounts) = fixture(OsStr::new("file"));
    let link = directory.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(writable(&path), &link, &mounts),
        Err(EntryError::NotRegular)
    ));
    let folder = directory.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let nested = folder.join("file");
    write_new(&nested, b"nested");
    let alias = directory.path().join("alias");
    symlink(&folder, &alias).unwrap();
    assert!(CheckedEntry::from_file(writable(&nested), &alias.join("file"), &mounts).is_err());
    assert!(matches!(
        require_regular(&stat_fd(&File::open(&folder).unwrap()).unwrap()),
        Err(EntryError::NotRegular)
    ));
    let fifo = directory.path().join("fifo");
    let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: terminated name inside the disposable fixture, no live user data.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    assert!(matches!(
        CheckedEntry::from_file(file, &fifo, &mounts),
        Err(EntryError::NotRegular)
    ));
}

#[test]
fn existing_and_new_hardlinks_are_ambiguous() {
    let (directory, path, mounts) = fixture(OsStr::new("file"));
    let link = directory.path().join("other-name");
    fs::hard_link(&path, &link).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(writable(&path), &path, &mounts),
        Err(EntryError::AmbiguousLinks)
    ));
    fs::remove_file(&link).unwrap();
    let entry = checked(&path, &mounts);
    fs::hard_link(&path, &link).unwrap();
    assert!(matches!(
        entry.revalidate(&mounts),
        Err(EntryError::AmbiguousLinks)
    ));
}

#[test]
fn readonly_unsupported_and_changed_mount_fixtures_refuse_admission() {
    let (_directory, path, mounts) = fixture(OsStr::new("file"));
    let entry = checked(&path, &mounts);
    let id = entry.mount().id;
    let readonly = changed_mount(id, |fields| fields[5] = b"ro".to_vec());
    assert!(matches!(
        CheckedEntry::from_file(writable(&path), &path, &readonly),
        Err(EntryError::UnsupportedMount)
    ));
    assert!(matches!(
        entry.revalidate(&readonly),
        Err(EntryError::MountChanged)
    ));
    let remote = changed_mount(id, |fields| {
        let separator = fields.iter().position(|field| field == b"-").unwrap();
        fields[separator + 1] = b"fuse.sshfs".to_vec();
    });
    assert!(matches!(
        CheckedEntry::from_file(writable(&path), &path, &remote),
        Err(EntryError::UnsupportedMount)
    ));
    // Classification precedes regular/nlink metadata policy. The descriptor
    // remains live, but unsupported evidence must refuse before inspecting it.
    let held = writable(&path);
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        CheckedEntry::from_file(held, &path, &remote),
        Err(EntryError::UnsupportedMount)
    ));
    let remounted = changed_mount(id, |fields| fields[0] = b"18446744073709551614".to_vec());
    assert!(entry.revalidate(&remounted).is_err());
    let changed_root = changed_mount(id, |fields| fields[3] = b"/other-root".to_vec());
    assert!(matches!(
        entry.revalidate(&changed_root),
        Err(EntryError::MountChanged)
    ));
}

#[test]
fn effective_permissions_and_sticky_ownership_are_rechecked() {
    let (_directory, path, mounts) = fixture(OsStr::new("permissions"));
    let entry = checked(&path, &mounts);
    let parent = path.parent().unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o500)).unwrap();
    let access = effective_access(entry.parent(), libc::W_OK | libc::X_OK);
    assert_eq!(entry.revalidate(&mounts).is_ok(), access.is_ok());
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let access = effective_access(entry.file(), libc::W_OK);
    assert_eq!(entry.revalidate(&mounts).is_ok(), access.is_ok());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    entry.revalidate(&mounts).unwrap();
    let mut parent_stat = stat_fd(entry.parent()).unwrap();
    let mut source_stat = stat_fd(entry.file()).unwrap();
    parent_stat.stx_mode |= libc::S_ISVTX as u16;
    parent_stat.stx_uid = 10;
    source_stat.stx_uid = 20;
    assert!(sticky_allows(&parent_stat, &source_stat, 0));
    assert!(sticky_allows(&parent_stat, &source_stat, 10));
    assert!(sticky_allows(&parent_stat, &source_stat, 20));
    assert!(!sticky_allows(&parent_stat, &source_stat, 30));
}

#[test]
fn paths_are_explicit_and_system_objects_are_not_host_file_entries() {
    for path in ["relative", "/", "/a/../b", "/a/./b", "/a//b", "/a/"] {
        assert!(path_components(Path::new(path)).is_err());
    }
    for path in [
        // descriptor-path: in-process a path the test classifies, never opened or handed on
        "/proc/self/fd/1",
        "/sys/file",
        "/dev/file",
        "/run/user/1/doc/file",
    ] {
        assert!(system_path(Path::new(path)));
    }
    assert!(!system_path(Path::new("/home/test/proc-file")));
    assert!(!system_path(Path::new("/tmp/local-file")));
    assert!(stat_at(&File::open("/").unwrap(), OsStr::new("../etc")).is_err());
}

#[test]
fn unexpected_pin_mount_refuses_before_metadata_and_reopen_keeps_the_directory() {
    let (directory, path, mounts) = fixture(OsStr::new("file"));
    let file = writable(&path);
    let actual_mount = descriptor_mount_id(&file).unwrap();
    let called = std::cell::Cell::new(false);
    let result = stat_on_mount_with(&file, actual_mount + 1, |_| {
        called.set(true);
        panic!("A foreign mount must not be asked for metadata.");
    });
    assert!(result.is_err());
    assert!(!called.get());
    let root = File::open("/").unwrap();
    let folder = directory.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let pin = open_checked_view(&root, &folder, &mounts).unwrap();
    assert_ne!(read_access_flags(&pin).unwrap() & libc::O_PATH, 0);
    let expected = FileIdentity::read_fd(&pin).unwrap();
    let moved = directory.path().join("moved");
    fs::rename(&folder, &moved).unwrap();
    fs::create_dir(&folder).unwrap();
    let reopened = reopen_directory(&pin).unwrap();
    assert_eq!(read_access_flags(&reopened).unwrap() & libc::O_PATH, 0);
    assert_eq!(FileIdentity::read_fd(&reopened).unwrap(), expected);
    assert_ne!(
        FileIdentity::read_fd(&File::open(&folder).unwrap()).unwrap(),
        expected
    );
    assert_eq!(
        FileIdentity::read_fd(&open_checked_directory(&moved, &mounts).unwrap()).unwrap(),
        expected
    );
    let changed = changed_mount(actual_mount, |fields| {
        fields[0] = b"18446744073709551614".to_vec()
    });
    assert!(open_checked_view(&root, &path, &changed).is_err());
}

use super::{unescape_mount, MountTable};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[test]
fn mount_paths_keep_raw_bytes_and_component_boundaries() {
    let table = MountTable::from_bytes(
        b"1 99 8:1 / / rw - ext4 disk rw\n2 1 8:2 / /media/a\\040b\\377 rw - exfat disk rw\n",
    )
    .unwrap();
    assert_eq!(
        table.mounts()[1].point.as_os_str().as_bytes(),
        b"/media/a b\xff"
    );
    assert_eq!(
        table
            .mount_for(Path::new("/media/another/file"))
            .unwrap()
            .id,
        1
    );
    assert!(table.mount_for(Path::new("relative/path")).is_none());
    assert!(table.mount_for(Path::new("/media/a/../b")).is_none());
    assert_eq!(unescape_mount(b"a\\040b\\134c"), b"a b\\c");
    assert_eq!(unescape_mount(b"a\\777"), b"a\\777");
}

#[test]
fn a_bind_mount_is_a_boundary_even_with_the_same_device() {
    let table = MountTable::from_bytes(
        b"1 99 8:1 / / rw - ext4 disk rw\n2 1 8:1 /elsewhere /home/me/alias rw - ext4 disk rw\n",
    )
    .unwrap();
    assert!(!table.is_boundary(Path::new("/home/me/documents"), 1));
    assert!(table.is_boundary(Path::new("/home/me/alias/file"), 1));
    assert!(table.is_boundary(Path::new("relative"), 1));
}

#[test]
fn a_visible_overmount_hides_the_underlying_mount_and_its_children() {
    let table = MountTable::from_bytes(b"1 99 8:1 / / rw - ext4 disk rw\n2 1 0:2 / /mnt rw - autofs automount rw\n3 2 0:3 / /mnt/hidden rw - nfs remote rw\n4 2 8:2 / /mnt rw - exfat disk rw\n5 4 8:3 / /mnt/visible rw - ext4 disk rw\n").unwrap();
    assert_eq!(
        table
            .mounts()
            .iter()
            .map(|mount| mount.id)
            .collect::<Vec<_>>(),
        [1, 4, 5]
    );
    assert_eq!(
        table.mount_for(Path::new("/mnt/hidden/file")).unwrap().id,
        4
    );
    assert_eq!(
        table.mount_for(Path::new("/mnt/visible/file")).unwrap().id,
        5
    );
}

#[test]
fn local_file_storage_never_includes_bridges_remote_or_pseudo_filesystems() {
    for kind in [
        "autofs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
        "fuse.sshfs",
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "9p",
        "proc",
        "sysfs",
        "devtmpfs",
        "fuse.unknown",
        "unknown",
    ] {
        let document = format!("1 99 0:1 / / rw - {kind} source rw\n");
        let table = MountTable::from_bytes(document.as_bytes()).unwrap();
        assert!(!table.mounts()[0].local_files(), "{kind}");
    }
    for kind in [
        "ext4", "btrfs", "xfs", "tmpfs", "exfat", "ntfs3", "fuseblk", "overlay",
    ] {
        let document = format!("1 99 0:1 / / rw - {kind} source rw\n");
        let table = MountTable::from_bytes(document.as_bytes()).unwrap();
        assert!(table.mounts()[0].local_files(), "{kind}");
    }
}

#[test]
fn absent_types_are_explicit_and_malformed_mount_identity_is_refused() {
    let table = MountTable::from_bytes(b"1 99 8:1 / / rw shared:1\n").unwrap();
    assert!(table.mounts()[0].kind.is_empty());
    assert!(!table.mounts()[0].local_files());
    for document in [
        b"".as_slice(),
        b"broken\n",
        b"1 99 8:1 / relative rw - ext4 disk rw\n",
        b"1 99 8:1 / / rw - ext4 disk rw\n1 99 8:2 / /mnt rw - exfat disk rw\n",
        b"1 2 8:1 / / rw - ext4 disk rw\n2 1 8:2 / /mnt rw - ext4 disk rw\n",
    ] {
        assert!(MountTable::from_bytes(document).is_err());
    }
}

#[test]
fn self_parent_top_mount_is_accepted_without_hiding_its_branch() {
    let table = MountTable::from_bytes(
        b"1 1 8:1 / / rw - ext4 disk rw\n2 1 8:2 / /home rw - ext4 disk rw\n",
    )
    .unwrap();
    assert_eq!(table.mounts().len(), 2);
    assert_eq!(table.mount_for(Path::new("/")).unwrap().id, 1);
    assert_eq!(table.mount_for(Path::new("/home/me")).unwrap().id, 2);
}

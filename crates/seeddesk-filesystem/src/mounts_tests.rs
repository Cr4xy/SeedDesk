use super::*;

#[test]
fn raw_mount_paths_and_flags_are_preserved() {
    let table = MountTable::from_bytes(b"1 9 8:1 / / rw - ext4 /dev/a rw\n2 1 8:2 /nested /media/raw\\040\\377 rw - xfs /dev/b ro\n").unwrap();
    let raw = PathBuf::from(OsString::from_vec(b"/media/raw \xff/file".to_vec()));
    let mount = table.mount_for(&raw).unwrap();
    assert_eq!(mount.id, 2);
    assert_eq!(mount.root, Path::new("/nested"));
    assert!(matches!(
        table.select_checked(&raw, 2),
        Err(MountError::ReadOnly)
    ));
    assert!(matches!(
        table.select_checked(&raw, 1),
        Err(MountError::IdentityChanged)
    ));
}

#[test]
fn hidden_mount_branches_never_supply_admission() {
    let table = MountTable::from_bytes(b"1 9 8:1 / / rw - ext4 a rw\n2 1 8:2 / /tree rw - xfs b rw\n3 2 8:3 / /tree/child rw - ext4 c rw\n4 2 0:4 / /tree rw - fuse.portal p rw\n5 4 8:5 / /tree/new rw - tmpfs t rw\n").unwrap();
    assert_eq!(
        table.mount_for(Path::new("/tree/child/file")).unwrap().id,
        4
    );
    assert!(matches!(
        table.select_checked(Path::new("/tree/child/file"), 3),
        Err(MountError::IdentityChanged)
    ));
    assert!(matches!(
        table.select_checked(Path::new("/tree/child/file"), 4),
        Err(MountError::Unsupported)
    ));
    assert_eq!(
        table
            .select_checked(Path::new("/tree/new/file"), 5)
            .unwrap()
            .id,
        5
    );
}

#[test]
fn unknown_remote_and_fuse_filesystems_fail_closed() {
    for kind in [
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "autofs",
        "fuseblk",
        "fuse.sshfs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
        "fuse.custom",
        "vfat",
        "ntfs3",
        "unknown",
    ] {
        let text = format!("1 9 8:1 / / rw - {kind} source rw\n");
        let table = MountTable::from_bytes(text.as_bytes()).unwrap();
        assert!(
            matches!(
                table.select_checked(Path::new("/file"), 1),
                Err(MountError::Unsupported)
            ),
            "{kind}"
        );
    }
}

#[test]
fn malformed_ambiguous_and_mount_root_inputs_are_refused() {
    for table in [
        b"".as_slice(),
        b"1 9 8:1 / / rw",
        b"1 9 8:1 / /bad\\777 rw - ext4 a rw",
        b"1 2 8:1 / / rw - ext4 a rw\n2 1 8:2 / /loop rw - ext4 b rw",
        b"1 9 8:1 / / rw - ext4 a rw\n1 9 8:1 / / rw - ext4 a rw",
    ] {
        assert!(MountTable::from_bytes(table).is_err());
    }
    let table =
        MountTable::from_bytes(b"1 9 8:1 / / rw - ext4 a rw\n2 9 8:2 / / rw - xfs b rw").unwrap();
    assert!(matches!(
        table.mount_for(Path::new("/file")),
        Err(MountError::AmbiguousPath)
    ));
    let table = MountTable::from_bytes(b"1 9 8:1 / / rw - ext4 a rw").unwrap();
    assert!(matches!(
        table.select_checked(Path::new("/"), 1),
        Err(MountError::MountRoot)
    ));
    for path in ["relative", "/a/../b", "/a/./b", "/a//b", "/a/", "/nul\0"] {
        assert!(
            matches!(
                table.mount_for(Path::new(path)),
                Err(MountError::InvalidPath)
            ),
            "{path}"
        );
    }
}

#[test]
fn byte_budget_accepts_exact_fit_and_reads_only_one_excess_byte() {
    let prefix = b"1 90000 8:1 / / rw tag:";
    let suffix = b" - ext4 a rw\n";
    let mut exact = prefix.to_vec();
    exact.resize(MAX_MOUNTINFO_BYTES - suffix.len(), b'a');
    exact.extend_from_slice(suffix);
    assert_eq!(exact.len(), MAX_MOUNTINFO_BYTES);
    MountTable::from_bytes(&exact).unwrap();
    assert_eq!(
        read_bounded(exact.as_slice()).unwrap().len(),
        MAX_MOUNTINFO_BYTES
    );
    exact.push(b'\n');
    assert!(matches!(
        MountTable::from_bytes(&exact),
        Err(MountError::Limit(MountLimit::Bytes))
    ));
    let mut reader = std::io::Cursor::new(vec![b'\n'; MAX_MOUNTINFO_BYTES + 100]);
    assert!(matches!(
        read_bounded(&mut reader),
        Err(MountError::Limit(MountLimit::Bytes))
    ));
    assert_eq!(reader.position(), (MAX_MOUNTINFO_BYTES + 1) as u64);
}

#[test]
fn row_budget_refuses_a_larger_table_without_relaxing_admission() {
    let mut bytes = Vec::new();
    for id in 1..=MAX_MOUNTS {
        bytes.extend_from_slice(format!("{id} 90000 8:1 / /mount{id} rw - ext4 a rw\n").as_bytes());
    }
    assert_eq!(
        MountTable::from_bytes(&bytes).unwrap().mounts().len(),
        MAX_MOUNTS
    );
    bytes.extend_from_slice(b"90001 90000 8:1 / /extra rw - ext4 a rw\n");
    assert!(matches!(
        MountTable::from_bytes(&bytes),
        Err(MountError::Limit(MountLimit::Rows))
    ));
}

#[test]
fn ancestor_budget_bounds_visible_and_hidden_mount_tree_walks() {
    let mut bytes = b"1 90000 8:1 / / rw - ext4 a rw\n".to_vec();
    for id in 2..=MAX_ANCESTOR_LINKS + 1 {
        bytes
            .extend_from_slice(format!("{id} {} 8:1 / /stack rw - ext4 a rw\n", id - 1).as_bytes());
    }
    MountTable::from_bytes(&bytes).unwrap();
    let id = MAX_ANCESTOR_LINKS + 2;
    bytes.extend_from_slice(format!("{id} {} 8:1 / /stack rw - ext4 a rw\n", id - 1).as_bytes());
    assert!(matches!(
        MountTable::from_bytes(&bytes),
        Err(MountError::Limit(MountLimit::AncestorLinks))
    ));
}

#[test]
fn deleted_bind_root_is_preserved_but_cannot_admit_storage() {
    let table = MountTable::from_bytes(b"1 9 8:1 / / rw - ext4 a rw\n2 1 8:1 /fixture/old\\040name//deleted /bound rw - ext4 a rw\n3 1 8:1 /fixture/deleted /literal rw - ext4 a rw\n").unwrap();
    let deleted = table.mount_for(Path::new("/bound/file")).unwrap();
    assert_eq!(
        deleted.root.as_os_str().as_bytes(),
        b"/fixture/old name//deleted"
    );
    assert!(deleted.root_deleted);
    assert!(!deleted.supports_local_files());
    assert!(matches!(
        table.select_checked(Path::new("/bound/file"), 2),
        Err(MountError::Unsupported)
    ));
    assert_eq!(
        table.select_checked(Path::new("/unrelated"), 1).unwrap().id,
        1
    );
    assert!(
        !table
            .select_checked(Path::new("/literal/file"), 3)
            .unwrap()
            .root_deleted
    );
    for root in ["/bad//path//deleted", "relative//deleted", "//deleted"] {
        let record = format!("1 9 8:1 {root} / rw - ext4 a rw\n");
        assert!(MountTable::from_bytes(record.as_bytes()).is_err());
    }
}

#[test]
fn self_parent_top_mount_terminates_without_hiding_its_branch() {
    let table =
        MountTable::from_bytes(b"1 1 8:1 / / rw - ext4 a rw\n2 1 8:2 / /volume rw - xfs b rw\n")
            .unwrap();
    assert_eq!(table.select_checked(Path::new("/file"), 1).unwrap().id, 1);
    assert_eq!(
        table
            .select_checked(Path::new("/volume/file"), 2)
            .unwrap()
            .id,
        2
    );
    assert_eq!(table.mounts().len(), 2);
}

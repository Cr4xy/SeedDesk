use super::*;
use crate::test_support::Directory;
use std::ffi::OsStr;
use std::os::unix::fs::{symlink, PermissionsExt};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn fixture(name: &str) -> (Directory, PathBuf, PathBuf) {
    let directory = Directory::new(&format!("archive-workspaces-{name}"));
    let records = directory.join("records");
    let parent = directory.join("Downloads");
    fs::create_dir(&parent).unwrap();
    (directory, records, parent)
}

fn recorded(records: &Path) -> usize {
    fs::read_dir(records).map_or(0, Iterator::count)
}

fn workspace_in(records: &Path, parent: &Path) -> Claim {
    let mut claim = Claim::new(records, "extract", parent).unwrap();
    claim.make().unwrap();
    fs::create_dir_all(claim.workspace().join("contents/nested")).unwrap();
    seeddesk_atomic_file::write(claim.workspace().join("contents/nested/big.bin"), [7; 4096])
        .unwrap();
    claim
}

fn abandoned(records: &Path, contents: Option<&[u8]>) -> PathBuf {
    let record = WorkDirectory::create(records, PURPOSE).unwrap();
    if let Some(contents) = contents {
        let parent = Path::new(OsStr::from_bytes(contents))
            .parent()
            .map(Path::to_owned);
        let stated = parent
            .and_then(|parent| fs::metadata(parent).ok())
            .map_or((0, 0), |metadata| identity(&metadata));
        seeddesk_atomic_file::write(
            record.path().join(PARENT),
            format!("{} {}", stated.0, stated.1),
        )
        .unwrap();
        seeddesk_atomic_file::write(record.path().join(WORKSPACE), contents).unwrap();
    }
    let path = record.path().to_owned();
    record.keep();
    path
}

fn workspace_name(token: &str) -> String {
    format!(".seeddesk-compress-{token}")
}

#[test]
fn workspace_names_claim_lifecycle_and_leftover_cleanup() {
    for name in [
        workspace_name(TOKEN),
        format!(".seeddesk-transfer-{TOKEN}"),
        format!(".seeddesk-extract-{TOKEN}"),
    ] {
        assert!(is_workspace_name(name.as_bytes()), "{name}");
    }
    for name in [
        format!(".seeddesk-copy-{TOKEN}"),
        format!(".seeddesk-extract-{}", &TOKEN[1..]),
        format!(".seeddesk-extract-{TOKEN}0"),
        format!(".seeddesk-extract-{}", TOKEN.to_uppercase()),
        ".seeddesk-extract-1234-0".to_owned(),
        "Documents".to_owned(),
    ] {
        assert!(!is_workspace_name(name.as_bytes()), "{name}");
    }

    let (_dir, records, parent) = fixture("lifecycle");
    let claim = Claim::new(&records, "compress", &parent).unwrap();
    assert!(is_workspace_name(
        claim.workspace().file_name().unwrap().as_bytes()
    ));
    assert_eq!(claim.workspace().parent(), Some(parent.as_path()));
    assert!(!claim.workspace().exists());
    assert_eq!(
        fs::read(claim.record.path().join(WORKSPACE)).unwrap(),
        claim.workspace().as_os_str().as_bytes()
    );
    let second = Claim::new(&records, "extract", &parent).unwrap();
    assert_ne!(claim.workspace(), second.workspace());
    assert_ne!(claim.record.path(), second.record.path());
    assert_eq!(recorded(&records), 2);
    drop(second);
    drop(claim);
    assert_eq!(recorded(&records), 0);

    let claim = workspace_in(&records, &parent);
    remove_leftovers(&records);
    assert!(claim.workspace().join("contents/nested/big.bin").is_file() && recorded(&records) == 1);
    let workspace = claim.workspace().to_owned();
    claim.keep();
    assert!(workspace.is_dir());
    remove_leftovers(&records);
    assert!(workspace.symlink_metadata().is_err());
    assert_eq!(
        (recorded(&records), fs::read_dir(&parent).unwrap().count()),
        (0, 0)
    );

    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    fs::set_permissions(
        workspace.join("contents/nested"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    fs::set_permissions(
        workspace.join("contents"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    claim.keep();
    remove_leftovers(&records);
    assert!(workspace.symlink_metadata().is_err() && recorded(&records) == 0);

    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    fs::set_permissions(
        workspace.join("contents/nested"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    claim.remove().unwrap();
    drop(claim);
    assert!(workspace.symlink_metadata().is_err() && recorded(&records) == 0);
}

#[test]
fn workspace_cleanup_refuses_strangers_unwritten_unreachable_and_swapped_dirs() {
    let (directory, records, parent) = fixture("strangers");
    let documents = parent.join("Documents");
    fs::create_dir(&documents).unwrap();
    seeddesk_atomic_file::write(documents.join("letter.txt"), "keep").unwrap();
    let elsewhere = directory.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    seeddesk_atomic_file::write(elsewhere.join("kept.txt"), "keep").unwrap();
    let link = parent.join(workspace_name(TOKEN));
    symlink(&elsewhere, &link).unwrap();
    let relative = parent.join(workspace_name("fedcba9876543210fedcba9876543210"));
    fs::create_dir(&relative).unwrap();
    for contents in [
        documents.as_os_str().as_bytes().to_vec(),
        link.as_os_str().as_bytes().to_vec(),
        relative
            .strip_prefix(&directory.path)
            .unwrap()
            .as_os_str()
            .as_bytes()
            .to_vec(),
    ] {
        abandoned(&records, Some(&contents));
    }
    remove_leftovers(&records);
    assert_eq!(
        fs::read_to_string(documents.join("letter.txt")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(elsewhere.join("kept.txt")).unwrap(),
        "keep"
    );
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink() && relative.is_dir());
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("unwritten");
    let workspace = parent.join(workspace_name(TOKEN));
    fs::create_dir(&workspace).unwrap();
    let whole = workspace.as_os_str().as_bytes();
    abandoned(&records, None);
    abandoned(&records, Some(b""));
    abandoned(&records, Some(&whole[..whole.len() - 3]));
    remove_leftovers(&records);
    assert!(recorded(&records) == 0 && workspace.is_dir());

    // Detached/empty mount point keeps record until original drive returns.
    let (directory, records, _parent) = fixture("unreachable");
    let stick = directory.join("media/stick");
    fs::create_dir_all(&stick).unwrap();
    let mut claim = Claim::new(&records, "extract", &stick).unwrap();
    claim.make().unwrap();
    fs::create_dir_all(claim.workspace().join("contents")).unwrap();
    claim.keep();
    let away = directory.join("media/stick-attached");
    fs::rename(&stick, &away).unwrap();
    remove_leftovers(&records);
    assert_eq!(recorded(&records), 1);
    fs::create_dir(&stick).unwrap();
    remove_leftovers(&records);
    assert_eq!(recorded(&records), 1);
    fs::remove_dir(&stick).unwrap();
    fs::rename(&away, &stick).unwrap();
    remove_leftovers(&records);
    assert_eq!(
        (recorded(&records), fs::read_dir(&stick).unwrap().count()),
        (0, 0)
    );

    let (directory, records, parent) = fixture("swapped");
    let mut claim = Claim::new(&records, "extract", &parent).unwrap();
    let workspace = claim.workspace().to_owned();
    let elsewhere = directory.join("elsewhere");
    let err = claim
        .make_with(
            || {
                fs::rename(&workspace, &elsewhere).unwrap();
                fs::create_dir(&workspace).unwrap();
                seeddesk_atomic_file::write(workspace.join("letter.txt"), "keep").unwrap();
            },
            Some(|held| Permissions::of(held)),
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert!(!claim.may_hold_workspace());
    claim.remove().unwrap();
    drop(claim);
    assert_eq!(recorded(&records), 0);
    assert_eq!(
        fs::read_to_string(workspace.join("letter.txt")).unwrap(),
        "keep"
    );
}

/// Make a workspace whose directory the filesystem shows with `mode`, as a
/// FAT or exFAT stick mounted with the usual `dmask=0022` shows 0755, on a
/// filesystem that keeps permissions as `permissions` says.
fn make_shown_with(
    claim: &mut Claim,
    mode: u32,
    permissions: fn(&File) -> io::Result<Permissions>,
) -> io::Result<File> {
    let workspace = claim.workspace().to_owned();
    claim.make_with(
        || fs::set_permissions(&workspace, fs::Permissions::from_mode(mode)).unwrap(),
        Some(permissions),
    )
}

#[test]
fn workspace_on_a_drive_whose_mount_decides_permissions_is_taken_when_no_other_account_writes() {
    let (_directory, records, parent) = fixture("mount-permissions");
    let mut claim = Claim::new(&records, "compress", &parent).unwrap();
    let held = make_shown_with(&mut claim, 0o755, |_| Ok(Permissions::SetByMount)).unwrap();
    rustix::fs::mkdirat(&held, "work", Mode::from_raw_mode(0o700)).unwrap();
    assert!(claim.may_hold_workspace());
    claim.remove().unwrap();
    drop(claim);
    assert_eq!(
        (recorded(&records), fs::read_dir(&parent).unwrap().count()),
        (0, 0)
    );

    // The same mode where the filesystem keeps permissions is not what was made.
    let mut claim = Claim::new(&records, "extract", &parent).unwrap();
    let workspace = claim.workspace().to_owned();
    let error = make_shown_with(&mut claim, 0o755, |_| Ok(Permissions::Kept)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(!claim.may_hold_workspace());
    drop(claim);
    assert_eq!(recorded(&records), 0);
    assert!(workspace.is_dir());
}

#[test]
fn workspace_on_a_drive_every_account_may_write_is_refused_in_plain_words_and_removed() {
    let (_directory, records, parent) = fixture("shared-drive");
    let mut claim = Claim::new(&records, "extract", &parent).unwrap();
    let error = make_shown_with(&mut claim, 0o777, |_| Ok(Permissions::SetByMount)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(
        error
            .to_string()
            .starts_with("this drive lets every account"),
        "{error}"
    );
    assert!(!claim.may_hold_workspace());
    drop(claim);
    assert_eq!(
        (recorded(&records), fs::read_dir(&parent).unwrap().count()),
        (0, 0)
    );
}

#[test]
fn workspace_identity_recording_and_verification() {
    // a. Recorded identity matches the held workspace and reports birth time iff statx does.
    let (_dir, records, parent) = fixture("made-identity");
    let mut claim = Claim::new(&records, "extract", &parent).unwrap();
    let held = claim.make().unwrap();
    let recorded_made = Made::from_record(&fs::read(claim.record.path().join(MADE)).unwrap());
    let actual_made = Made::of(&held, &held.metadata().unwrap());
    assert_eq!(recorded_made, Some(actual_made));
    let folder_has_birth = rustix::fs::statx(
        File::open(&parent).unwrap(),
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::BTIME,
    )
    .is_ok_and(|stx| stx.stx_mask & StatxFlags::BTIME.bits() != 0);
    assert_eq!(actual_made.birth.is_some(), folder_has_birth);
    assert_eq!(
        Made::from_record(b"12 34 -5 99"),
        Some(Made {
            device: 12,
            inode: 34,
            birth: Some((-5, 99)),
        })
    );
    for malformed in [
        b"".as_slice(),
        b"12",
        b"12 34 56",
        b"12 34 56 78 90",
        b"12  34",
        b"12 34\n",
        b"+12 34",
        b"\xff 34",
    ] {
        assert_eq!(Made::from_record(malformed), None);
    }
    claim.remove().unwrap();
    drop(claim);
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("renamed-after-run");
    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    claim.keep();
    let aside = parent.join("aside");
    fs::rename(&workspace, &aside).unwrap();
    fs::create_dir(&workspace).unwrap();
    seeddesk_atomic_file::write(workspace.join("letter.txt"), "keep").unwrap();
    remove_leftovers(&records);
    assert_eq!(
        fs::read_to_string(workspace.join("letter.txt")).unwrap(),
        "keep"
    );
    assert!(aside.is_dir());
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("wrong-btime");
    let dir = parent.join(workspace_name(TOKEN));
    fs::create_dir(&dir).unwrap();
    seeddesk_atomic_file::write(dir.join("letter.txt"), "keep").unwrap();
    let opened = File::open(&dir).unwrap();
    let actual = Made::of(&opened, &opened.metadata().unwrap());
    drop(opened);
    let other_birth = match actual.birth {
        Some((seconds, nanoseconds)) => (seconds - 1, nanoseconds),
        None => (1, 0),
    };
    let record = abandoned(&records, Some(dir.as_os_str().as_bytes()));
    seeddesk_atomic_file::write(
        record.join(MADE),
        Made {
            device: actual.device,
            inode: actual.inode,
            birth: Some(other_birth),
        }
        .to_record(),
    )
    .unwrap();
    remove_leftovers(&records);
    assert_eq!(fs::read_to_string(dir.join("letter.txt")).unwrap(), "keep");
    assert_eq!(recorded(&records), 0);

    let record = abandoned(&records, Some(dir.as_os_str().as_bytes()));
    seeddesk_atomic_file::write(
        record.join(MADE),
        Made {
            device: actual.device,
            inode: actual.inode,
            birth: None,
        }
        .to_record(),
    )
    .unwrap();
    remove_leftovers(&records);
    assert!(dir.symlink_metadata().is_err());
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("no-identity");
    let empty_dir = parent.join(workspace_name(TOKEN));
    fs::create_dir(&empty_dir).unwrap();
    abandoned(&records, Some(empty_dir.as_os_str().as_bytes()));
    let nonempty_dir = parent.join(workspace_name("fedcba9876543210fedcba9876543210"));
    fs::create_dir(&nonempty_dir).unwrap();
    seeddesk_atomic_file::write(nonempty_dir.join("letter.txt"), "keep").unwrap();
    abandoned(&records, Some(nonempty_dir.as_os_str().as_bytes()));
    remove_leftovers(&records);
    assert!(empty_dir.symlink_metadata().is_err());
    assert_eq!(
        fs::read_to_string(nonempty_dir.join("letter.txt")).unwrap(),
        "keep"
    );
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("unwritable-made");
    let mut claim = Claim::new(&records, "extract", &parent).unwrap();
    let workspace = claim.workspace().to_owned();
    let blocker = claim.record.path().join(MADE);
    fs::create_dir(&blocker).unwrap();
    assert!(claim.make().is_err());
    assert!(workspace.symlink_metadata().is_err());
    assert!(!claim.may_hold_workspace());
    fs::remove_dir(&blocker).unwrap();
    drop(claim);
    assert_eq!(recorded(&records), 0);

    // g. Descriptor record from an earlier build is dropped without opening anything.
    let (_dir, records, _parent) = fixture("descriptor-record");
    // descriptor-path: in-process a record's text, never opened
    let descriptor = format!("/proc/self/fd/987654/.seeddesk-transfer-{TOKEN}");
    let record = abandoned(&records, Some(descriptor.as_bytes()));
    assert_eq!(fs::read_to_string(record.join(PARENT)).unwrap(), "0 0");
    remove_leftovers(&records);
    assert_eq!(recorded(&records), 0);
}

#[test]
fn workspace_cleanup_on_renumbering_and_reattached_drives() {
    let reclaim_anew = |records: &Path| {
        let _ = work_directory::reclaim_with(records, |record| finish_with(record, |_| Ok(true)));
    };

    let (_dir, records, parent) = fixture("anew-goes");
    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    let record = claim.record.path().to_owned();
    claim.keep();
    seeddesk_atomic_file::write(record.join(PARENT), "0 0").unwrap();
    seeddesk_atomic_file::write(record.join(MADE), "0 0").unwrap();
    reclaim_anew(&records);
    assert!(workspace.symlink_metadata().is_err());
    assert_eq!(recorded(&records), 0);

    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    let record = claim.record.path().to_owned();
    claim.keep();
    seeddesk_atomic_file::write(record.join(PARENT), "0 0").unwrap();
    fs::remove_file(record.join(MADE)).unwrap();
    reclaim_anew(&records);
    assert!(workspace.symlink_metadata().is_err());
    assert_eq!(recorded(&records), 0);

    let (_dir, records, parent) = fixture("anew-stays");
    let missing = parent.join(workspace_name(TOKEN));
    let record = abandoned(&records, Some(missing.as_os_str().as_bytes()));
    seeddesk_atomic_file::write(record.join(PARENT), "0 0").unwrap();
    reclaim_anew(&records);
    assert_eq!(recorded(&records), 1);
    let real_parent = identity(&fs::metadata(&parent).unwrap());
    seeddesk_atomic_file::write(
        record.join(PARENT),
        format!("{} {}", real_parent.0, real_parent.1),
    )
    .unwrap();
    reclaim_anew(&records);
    assert_eq!(recorded(&records), 0);

    let readonly = parent.join(workspace_name(TOKEN));
    fs::create_dir(&readonly).unwrap();
    seeddesk_atomic_file::write(readonly.join("letter.txt"), "keep").unwrap();
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o555)).unwrap();
    abandoned(&records, Some(readonly.as_os_str().as_bytes()));
    reclaim_anew(&records);
    assert_eq!(
        fs::read_to_string(readonly.join("letter.txt")).unwrap(),
        "keep"
    );
    assert_eq!(recorded(&records), 0);
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();

    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    claim.keep();
    let _ = work_directory::reclaim_with(&records, |record| {
        finish_with(record, |_| Err(io::Error::other("unreadable")))
    });
    assert!(workspace.is_dir());
    assert_eq!(recorded(&records), 1);

    // j. Only FAT and exFAT are treated as numbering folders anew.
    assert!(kind_numbers_anew(0x4d44));
    assert!(kind_numbers_anew(0x2011_bab0));
    assert!(!kind_numbers_anew(0xef53));
    assert!(!kind_numbers_anew(0x7366_746e));
    assert!(!kind_numbers_anew(0x6573_5546));

    let (_dir, records, parent) = fixture("device-changed");
    let claim = workspace_in(&records, &parent);
    let workspace = claim.workspace().to_owned();
    let record = claim.record.path().to_owned();
    claim.keep();
    let recorded_parent = parent_identity(&fs::read(record.join(PARENT)).unwrap()).unwrap();
    let recorded_made = Made::from_record(&fs::read(record.join(MADE)).unwrap()).unwrap();
    seeddesk_atomic_file::write(
        record.join(PARENT),
        format!("{} {}", recorded_parent.0 + 1, recorded_parent.1),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        record.join(MADE),
        Made {
            device: recorded_made.device + 1,
            ..recorded_made
        }
        .to_record(),
    )
    .unwrap();
    remove_leftovers(&records);
    if recorded_made.birth.is_some() {
        assert!(workspace.symlink_metadata().is_err());
        assert_eq!(recorded(&records), 0);
    } else {
        assert!(workspace.is_dir());
        assert_eq!(recorded(&records), 1);
    }

    let (_dir, records, parent) = fixture("device-changed-wrong-btime");
    let dir = parent.join(workspace_name(TOKEN));
    fs::create_dir(&dir).unwrap();
    seeddesk_atomic_file::write(dir.join("letter.txt"), "keep").unwrap();
    let opened = File::open(&dir).unwrap();
    let actual = Made::of(&opened, &opened.metadata().unwrap());
    drop(opened);
    let other_birth = match actual.birth {
        Some((seconds, nanoseconds)) => (seconds - 1, nanoseconds),
        None => (1, 0),
    };
    let record = abandoned(&records, Some(dir.as_os_str().as_bytes()));
    let recorded_parent = parent_identity(&fs::read(record.join(PARENT)).unwrap()).unwrap();
    seeddesk_atomic_file::write(
        record.join(PARENT),
        format!("{} {}", recorded_parent.0 + 1, recorded_parent.1),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        record.join(MADE),
        Made {
            device: actual.device + 1,
            inode: actual.inode,
            birth: Some(other_birth),
        }
        .to_record(),
    )
    .unwrap();
    remove_leftovers(&records);
    assert_eq!(fs::read_to_string(dir.join("letter.txt")).unwrap(), "keep");
    assert_eq!(recorded(&records), 1);
}

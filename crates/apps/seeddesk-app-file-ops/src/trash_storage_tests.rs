//! Native policy and receipt adaptation; transaction fault injection lives in
//! the shared writer's tests. Every location here belongs to a disposable tree.
use super::*;
use std::io::Write;
use std::os::unix::fs::MetadataExt;

fn write_new(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}

fn store(fixture: &tests::Fixture) -> Store {
    Store {
        root: fixture.root.join("Trash"),
        base: fixture.root.clone(),
        home: true,
    }
}

fn moved(fixture: &tests::Fixture) -> Receipt {
    let path = fixture.root.join("source");
    write_new(&path, b"original").unwrap();
    let parent = File::open(&fixture.root).unwrap();
    let pin: File = openat(
        &parent,
        "source",
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
    .into();
    let source = source(&parent, OsStr::new("source"), &pin, &path).unwrap();
    let context = Context::new(
        fixture.root.clone(),
        uid().unwrap(),
        "2026-10-16T12:00:00".into(),
    )
    .unwrap();
    let store = store(fixture);
    let result = storage::put_from(
        source,
        &context,
        &[store.shared()],
        &mut NativeDirectories(std::slice::from_ref(&store)),
        &mut Unobserved,
        Admission::Native,
    );
    match result {
        Outcome::Moved { receipt, warnings } => {
            assert!(warnings.is_empty(), "{warnings:?}");
            receipt
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn native_hardlinks_keep_the_other_name_and_restore_the_same_inode() {
    let fixture = tests::Fixture::new("native-hardlink");
    let path = fixture.root.join("source");
    let other = fixture.root.join("other-name");
    write_new(&path, b"linked").unwrap();
    fs::hard_link(&path, &other).unwrap();
    let inode = fs::symlink_metadata(&path).unwrap().ino();
    let item = fixture.put(&path).unwrap();
    assert_eq!(
        item.identity,
        Some(Identity::read(&item.entry.path).unwrap())
    );
    assert_eq!(fs::symlink_metadata(&item.entry.path).unwrap().ino(), inode);
    assert_eq!(fs::read(&other).unwrap(), b"linked");
    restore(&item, None).unwrap();
    assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), inode);
    assert_eq!(fs::symlink_metadata(&path).unwrap().nlink(), 2);
}

#[test]
fn native_source_parent_without_read_access_can_move_with_a_flush_warning() {
    let fixture = tests::Fixture::new("native-search-only-parent");
    let parent = fixture.root.join("search-only");
    fs::create_dir(&parent).unwrap();
    let path = parent.join("source");
    write_new(&path, b"original").unwrap();
    let restricted = crate::test_support::Permissions::set(&parent, 0o300);
    let item = fixture.put(&path).unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(&item.entry.path).unwrap(), b"original");
    assert!(item.problem.as_ref().unwrap().contains("Moved to Trash"));
    drop(restricted);
    restore(&item, None).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"original");
}

#[test]
fn native_metadata_keeps_legacy_separators_interior_dots_and_date_bytes() {
    let fixture = tests::Fixture::new("native-codec");
    let (path, deleted) = parse(
        &store(&fixture),
        b"[Trash Info]\nPath=directory//./name%FF\nDeletionDate=older-date\xFF\n",
    )
    .unwrap();
    assert_eq!(
        path,
        fixture
            .root
            .join(OsString::from_vec(b"directory//./name\xff".to_vec()))
    );
    assert_eq!(deleted, "older-date\u{fffd}");
}

#[test]
fn post_move_inspection_error_reports_move_and_observations_without_source_promise() {
    let fixture = tests::Fixture::new("native-inspection-error");
    let receipt = moved(&fixture);
    fs::remove_file(named(&receipt.payload).unwrap()).unwrap();
    let error = present_outcome(
        Outcome::Moved {
            receipt,
            warnings: Vec::new(),
        },
        &[store(&fixture)],
        "2026-10-16T12:00:00",
    )
    .unwrap_err();
    assert!(error.text.contains("Moved to Trash"));
    assert!(error.text.contains("Trash payload"));
    assert!(error.text.contains("Trash metadata"));
    assert!(!error.text.contains("original was kept"));
    assert!(!fixture.root.join("source").exists());
}

#[test]
fn moved_item_uses_actual_held_entry_after_store_rename_and_keeps_flush_warning() {
    let fixture = tests::Fixture::new("native-moved-receipt");
    let receipt = moved(&fixture);
    let actual = fixture.root.join("Trash-renamed");
    fs::rename(store(&fixture).root, &actual).unwrap();
    let item = present_outcome(
        Outcome::Moved {
            receipt,
            warnings: vec![StorageError::io(
                Operation::SyncDirectories,
                io::Error::other("flush refused"),
            )],
        },
        &[store(&fixture)],
        "2026-10-16T12:00:00",
    )
    .unwrap();
    assert_eq!(item.entry.path, actual.join("files/source"));
    assert_eq!(item.info, actual.join("info/source.trashinfo"));
    assert_eq!(
        item.identity,
        Some(Identity::read(&item.entry.path).unwrap())
    );
    assert!(item.problem.as_ref().unwrap().contains("Moved to Trash"));
    assert!(item
        .problem_source()
        .unwrap()
        .text
        .contains("flush refused"));
    assert_eq!(fs::read(&item.entry.path).unwrap(), b"original");
    restore(&item, None).unwrap();
    assert_eq!(fs::read(fixture.root.join("source")).unwrap(), b"original");
}

#[test]
fn receipt_observation_reports_detached_parent_without_reachable_path_claim() {
    let fixture = tests::Fixture::new("native-detached-parent");
    let receipt = moved(&fixture);
    fs::remove_file(named(&receipt.payload).unwrap()).unwrap();
    fs::remove_dir(store(&fixture).root.join("files")).unwrap();
    let details = receipt_presentation(&receipt).text;
    assert!(
        details.contains("The held containing directory is detached"),
        "{details}"
    );
    assert!(details.contains("no reachable pathname is confirmed"));
    assert!(details.contains("Current entry identity"));
}

#[test]
fn recovery_guidance_and_headings_rerender_without_changing_raw_observations() {
    let fixture = tests::Fixture::new("native-recovery-language");
    let receipt = moved(&fixture);
    let payload = named(&receipt.payload).unwrap();
    let error = present_outcome(
        Outcome::RecoveryRequired {
            receipt,
            error: StorageError::ParentChanged,
        },
        &[store(&fixture)],
        "2026-10-16T12:00:00",
    )
    .unwrap_err();
    let parts = error.into_parts();
    let english =
        seeddesk_locale::messages::render_parts(&parts, crate::regional::Language::English)
            .unwrap();
    let german =
        seeddesk_locale::messages::render_parts(&parts, crate::regional::Language::German).unwrap();
    assert!(english.contains("Restoration could not be confirmed"));
    assert!(english.contains("Trash payload"));
    assert!(german.contains("Die Wiederherstellung konnte nicht bestätigt werden"));
    assert!(german.contains("Element im Papierkorb"));
    assert!(!german.contains("Restoration could not be confirmed"));
    for rendered in [&english, &german] {
        assert!(rendered.contains(&format!("{payload:?}")));
        assert!(!rendered.contains("ParentChanged"));
        assert!(!rendered.contains("[Trash Info]"));
    }
}

use super::*;
use std::{
    fs as stdfs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
};

// Opaque PNG snapshots: decoding is the icon module's responsibility. These
// fixtures exercise exact-byte storage, never a display, decoder or user home.
const PNG_A: &[u8] = b"\x89PNG\r\n\x1a\nfirst snapshot";
const PNG_B: &[u8] = b"\x89PNG\r\n\x1a\nsecond snapshot";

macro_rules! assert_err {
    ($expr:expr, $pat:pat) => {
        match $expr {
            Err($pat) => {}
            Err(other) => panic!("expected Err({}), got Err({other:?})", stringify!($pat)),
            Ok(_) => panic!("expected Err({}), got Ok", stringify!($pat)),
        }
    };
}

fn id() -> InstallationId<'static> {
    InstallationId {
        owner: "opaque stable owner",
        installation_key: "shortcut one",
        app_id: "org.example.Widget",
        desktop_file_id: "org.example.Widget-shortcut.desktop",
    }
}

fn render(path: &Path) -> io::Result<String> {
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Example\nExec=/usr/bin/example\nIcon={}\n",
        path.display()
    ))
}

fn install(store: &OwnedStore, expected: Option<&Revision>, png: &[u8]) -> Result<MutationReceipt> {
    store.install(
        InstallRequest {
            id: id(),
            metadata: b"\0opaque recipe\xff",
            png,
            expected_revision: expected,
        },
        render,
    )
}

#[track_caller]
fn fixture() -> (tempfile::TempDir, OwnedStore) {
    let root = tempfile::tempdir().unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    (root, store)
}

#[track_caller]
fn write_sparse(path: &Path, len: u64) {
    // A sparse file exercises logical charging without allocating a large
    // fixture or depending on the host filesystem's physical allocation unit.
    stdfs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .set_len(len)
        .unwrap();
}

fn export(root: &Path) -> PathBuf {
    root.join("applications").join(id().desktop_file_id)
}

#[track_caller]
fn slot(store: &OwnedStore) -> PathBuf {
    store.slot_path(&Identity::new(id()).unwrap())
}

#[track_caller]
fn rev_dir(store: &OwnedStore, rev: &Revision) -> PathBuf {
    slot(store).join(rev.as_str())
}

#[track_caller]
fn fail(store: &OwnedStore, point: FailurePoint) {
    *store.failure.lock().unwrap() = Some(point);
}

fn zero_revision() -> Revision {
    Revision(format!("r-{}", "0".repeat(32)))
}

#[test]
fn aggregate_quota_counts_unknown_bytes_without_blocking_owned_read_or_removal() {
    let (root, store) = fixture();
    let installed = install(&store, None, PNG_A).unwrap();
    let staged = store.stage_icon(PNG_B).unwrap();
    let unknown = root.path().join(PRIVATE).join("unreceipted-crash-data");
    write_sparse(&unknown, MAX_STORE_BYTES);
    assert_err!(store.stage_icon(PNG_A), StoreError::Capacity);
    assert_err!(
        install(&store, Some(&installed.revision), PNG_B),
        StoreError::Capacity
    );
    assert_eq!(store.read(id()).unwrap().revision, installed.revision);
    assert_eq!(store.read_icon(&staged).unwrap(), PNG_B);
    store.discard_icon(&staged).unwrap();
    assert_eq!(
        store.remove(id(), &installed.revision).unwrap().phase,
        Phase::Removed
    );
    assert_eq!(stdfs::metadata(&unknown).unwrap().len(), MAX_STORE_BYTES);
    assert_err!(store.stage_icon(PNG_A), StoreError::Capacity);
    // Only the fixture's explicit owner removes its unknown object. The store
    // never sweeps it, even though it prevents further writes.
    stdfs::remove_file(unknown).unwrap();
    assert!(store.stage_icon(PNG_A).is_ok());
}

#[test]
fn quota_walk_is_rooted_and_bounds_depth_and_total_object_work() {
    let (root, store) = fixture();
    let outside = root.path().join("outside-sparse-file");
    write_sparse(&outside, MAX_STORE_BYTES);
    symlink(&outside, root.path().join(PRIVATE).join("unknown-link")).unwrap();
    let staged = store.stage_icon(PNG_A).unwrap();
    let mut remaining = MAX_STORE_OBJECTS;
    assert!(store.private.charged_bytes(&mut remaining, 3).unwrap() < MAX_STORE_BYTES);
    assert_eq!(stdfs::metadata(&outside).unwrap().len(), MAX_STORE_BYTES);
    for (mut budget, depth) in [(0, 3), (MAX_STORE_OBJECTS, 0)] {
        assert_eq!(
            store
                .private
                .charged_bytes(&mut budget, depth)
                .unwrap_err()
                .kind(),
            io::ErrorKind::StorageFull
        );
    }
    let nested = root.path().join(PRIVATE).join("unknown-directory/a/b/c");
    stdfs::create_dir_all(&nested).unwrap();
    assert_err!(store.stage_icon(PNG_A), StoreError::Capacity);
    assert!(nested.exists());
    assert_eq!(store.read_icon(&staged).unwrap(), PNG_A);
    store.discard_icon(&staged).unwrap();
    assert!(nested.exists());
}

#[test]
fn round_trip_and_replacement_keep_entry_icon_revisions_paired() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    assert_eq!(
        (first.phase, first.durability, first.issue),
        (Phase::Published, Durability::Synced, None)
    );
    let original_link = stdfs::symlink_metadata(export(root.path())).unwrap().ino();
    let old = store.read(id()).unwrap();
    assert_eq!(old.png, PNG_A);
    assert_eq!(old.metadata, b"\0opaque recipe\xff");
    assert!(old.entry.contains(old.icon_path.to_str().unwrap()));
    assert_eq!(
        stdfs::read_to_string(export(root.path())).unwrap(),
        old.entry
    );
    let second = install(&store, Some(&first.revision), PNG_B).unwrap();
    assert_ne!(first.revision, second.revision);
    let new = store.read(id()).unwrap();
    assert_eq!(new.png, PNG_B);
    assert!(new.entry.contains(new.icon_path.to_str().unwrap()));
    assert_ne!(old.icon_path, new.icon_path);
    assert_eq!(stdfs::read(&old.icon_path).unwrap(), PNG_A);
    assert_eq!(stdfs::read(&new.icon_path).unwrap(), PNG_B);
    assert_eq!(
        stdfs::symlink_metadata(export(root.path())).unwrap().ino(),
        original_link
    );
    assert_err!(
        install(&store, Some(&first.revision), PNG_A),
        StoreError::Conflict
    );
    assert_err!(install(&store, None, PNG_A), StoreError::Conflict);
}

#[test]
fn initial_publication_preserves_all_foreign_destination_kinds() {
    for kind in ["file", "directory", "link", "dangling"] {
        let (root, store) = fixture();
        let outside = root.path().join("user-object");
        seeddesk_atomic_file::write(&outside, b"user data").unwrap();
        let destination = export(root.path());
        match kind {
            "file" => seeddesk_atomic_file::write(&destination, b"user launcher").unwrap(),
            "directory" => stdfs::create_dir(&destination).unwrap(),
            "link" => symlink(&outside, &destination).unwrap(),
            _ => symlink(root.path().join("absent"), &destination).unwrap(),
        }
        let before = stdfs::symlink_metadata(&destination).unwrap().ino();
        assert_err!(install(&store, None, PNG_A), StoreError::Conflict);
        assert_eq!(stdfs::symlink_metadata(&destination).unwrap().ino(), before);
        assert_eq!(stdfs::read(&outside).unwrap(), b"user data");
        assert!(!slot(&store).exists());
    }
}

#[test]
fn root_and_parent_symlinks_never_redirect_store_io() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join("alias")).unwrap();
    assert!(OwnedStore::open(&root.path().join("alias")).is_err());
    assert!(OwnedStore::open(&root.path().join("alias/nested")).is_err());
    symlink(outside.path(), root.path().join("applications")).unwrap();
    assert!(OwnedStore::open(root.path()).is_err());
    assert!(stdfs::read_dir(outside.path()).unwrap().next().is_none());
    stdfs::remove_file(root.path().join("applications")).unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    stdfs::rename(
        root.path().join("applications"),
        root.path().join("held-applications"),
    )
    .unwrap();
    symlink(outside.path(), root.path().join("applications")).unwrap();
    assert!(install(&store, None, PNG_A).is_err());
    assert!(stdfs::read_dir(outside.path()).unwrap().next().is_none());
}

#[test]
fn identity_and_expected_revision_are_required_for_owned_mutations() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    for wrong in [
        InstallationId {
            owner: "another owner",
            ..id()
        },
        InstallationId {
            installation_key: "another installation",
            ..id()
        },
        InstallationId {
            app_id: "org.example.Other",
            ..id()
        },
        InstallationId {
            desktop_file_id: "org.example.Other.desktop",
            ..id()
        },
    ] {
        assert!(store.read(wrong).is_err());
        assert!(store.remove(wrong, &first.revision).is_err());
    }
    assert_err!(store.remove(id(), &zero_revision()), StoreError::Conflict);
    assert_eq!(
        stdfs::read_to_string(export(root.path())).unwrap(),
        store.read(id()).unwrap().entry
    );
}

#[test]
fn a_user_replaced_export_is_preserved_even_with_the_original_target() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    let destination = export(root.path());
    let target = stdfs::read_link(&destination).unwrap();
    // Retain the inode so the test never depends on inode allocation/reuse.
    stdfs::rename(&destination, root.path().join("original-export")).unwrap();
    symlink(&target, &destination).unwrap();
    let replacement = stdfs::symlink_metadata(&destination).unwrap().ino();
    assert_err!(store.read(id()), StoreError::Conflict);
    assert_err!(
        install(&store, Some(&first.revision), PNG_B),
        StoreError::Conflict
    );
    assert_err!(store.remove(id(), &first.revision), StoreError::Conflict);
    assert_eq!(
        stdfs::symlink_metadata(&destination).unwrap().ino(),
        replacement
    );
    assert_eq!(stdfs::read_link(destination).unwrap(), target);
}

#[test]
fn edited_or_symlinked_bundle_objects_are_never_removed() {
    for object in ["entry.desktop", "icon.png", "receipt"] {
        let (root, store) = fixture();
        let first = install(&store, None, PNG_A).unwrap();
        let object_path = rev_dir(&store, &first.revision).join(object);
        stdfs::rename(&object_path, root.path().join("original-object")).unwrap();
        let user_path = root.path().join("user-file");
        seeddesk_atomic_file::write(&user_path, b"user owned content").unwrap();
        symlink(&user_path, &object_path).unwrap();
        assert!(store.read(id()).is_err());
        assert!(store.remove(id(), &first.revision).is_err());
        assert_eq!(stdfs::read(&user_path).unwrap(), b"user owned content");
        assert!(export(root.path()).exists());
    }
    let (_root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    let icon = rev_dir(&store, &first.revision).join("icon.png");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt deliberate in-place tampering of a retained bundle inode.
    stdfs::write(&icon, PNG_B).unwrap();
    assert_err!(store.read(id()), StoreError::Conflict);
    assert!(store.remove(id(), &first.revision).is_err());
    assert_eq!(stdfs::read(icon).unwrap(), PNG_B);
}

#[test]
fn a_failure_before_pointer_publication_keeps_the_old_revision() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    fail(&store, FailurePoint::BeforePublication);
    assert_err!(
        install(&store, Some(&first.revision), PNG_B),
        StoreError::Io(_)
    );
    assert_eq!(store.read(id()).unwrap().revision, first.revision);
    let all = store.revisions(id()).unwrap();
    assert_eq!(all.len(), 2);
    let abandoned = all
        .iter()
        .find(|revision| **revision != first.revision)
        .unwrap();
    store.discard_revision(id(), abandoned).unwrap();
    assert_eq!(
        store.revisions(id()).unwrap().as_slice(),
        std::slice::from_ref(&first.revision)
    );
    assert_err!(
        store.discard_revision(id(), &first.revision),
        StoreError::Conflict
    );
    assert!(stdfs::read_to_string(export(root.path()))
        .unwrap()
        .contains(first.revision.as_str()));
}

#[test]
fn initial_pointer_sync_failure_is_prepared_and_recovers_exclusively() {
    let (root, store) = fixture();
    fail(&store, FailurePoint::PointerSync);
    let prepared = install(&store, None, PNG_A).unwrap();
    assert_eq!(
        (prepared.phase, prepared.durability),
        (Phase::Prepared, Durability::NeedsSync)
    );
    assert!(!export(root.path()).exists());
    assert_eq!(store.read(id()).unwrap().phase, Phase::Prepared);
    let recovered = store.recover(id(), &prepared.revision).unwrap();
    assert_eq!(
        (recovered.phase, recovered.durability, recovered.issue),
        (Phase::Published, Durability::Synced, None)
    );
    assert_eq!(store.read(id()).unwrap().png, PNG_A);
    // Recovery of a later missing export cannot manufacture another ownership proof.
    stdfs::remove_file(export(root.path())).unwrap();
    let missing = store.recover(id(), &prepared.revision).unwrap();
    assert_eq!(
        (missing.phase, missing.issue),
        (Phase::Prepared, Some(ReceiptIssue::ExportUnavailable))
    );
    assert!(!export(root.path()).exists());
}

#[test]
fn publication_sync_failures_report_published_bytes_and_recover() {
    for point in [FailurePoint::ExportSync, FailurePoint::PointerSync] {
        let (root, store) = fixture();
        let previous = if point == FailurePoint::PointerSync {
            Some(install(&store, None, PNG_A).unwrap())
        } else {
            None
        };
        fail(&store, point);
        let receipt = install(&store, previous.as_ref().map(|r| &r.revision), PNG_B).unwrap();
        assert_eq!(
            (receipt.phase, receipt.durability, receipt.issue),
            (
                Phase::Published,
                Durability::NeedsSync,
                Some(ReceiptIssue::DirectorySync)
            )
        );
        assert!(stdfs::read_to_string(export(root.path()))
            .unwrap()
            .contains(receipt.revision.as_str()));
        assert_eq!(store.read(id()).unwrap().png, PNG_B);
        let recovered = store.recover(id(), &receipt.revision).unwrap();
        assert_eq!(
            (recovered.phase, recovered.durability),
            (Phase::Published, Durability::Synced)
        );
    }
}

#[test]
fn removal_sync_failure_is_removed_and_recovery_keeps_app_data() {
    let (root, store) = fixture();
    let app_data = root.path().join("org.example.Widget");
    stdfs::create_dir(&app_data).unwrap();
    seeddesk_atomic_file::write(app_data.join("document"), b"keep this").unwrap();
    let lower = root.path().join("system-applications");
    stdfs::create_dir(&lower).unwrap();
    seeddesk_atomic_file::write(lower.join(id().desktop_file_id), b"lower layer").unwrap();
    let first = install(&store, None, PNG_A).unwrap();
    let icon = store.read(id()).unwrap().icon_path;
    fail(&store, FailurePoint::RemovalSync);
    let removed = store.remove(id(), &first.revision).unwrap();
    assert_eq!(
        (removed.phase, removed.durability),
        (Phase::Removed, Durability::NeedsSync)
    );
    assert!(!export(root.path()).exists());
    assert_eq!(stdfs::read(&icon).unwrap(), PNG_A);
    assert_eq!(store.read(id()).unwrap().phase, Phase::Removed);
    assert_err!(store.recover(id(), &first.revision), StoreError::Conflict);
    let finished = store.finish_removal(id(), &first.revision).unwrap();
    assert_eq!((finished.phase, finished.issue), (Phase::Removed, None));
    assert!(!icon.exists());
    assert!(!slot(&store).exists());
    assert_err!(store.remove(id(), &first.revision), StoreError::NotFound);
    assert_eq!(
        stdfs::read(app_data.join("document")).unwrap(),
        b"keep this"
    );
    assert_eq!(
        stdfs::read(lower.join(id().desktop_file_id)).unwrap(),
        b"lower layer"
    );
}

#[test]
fn cleanup_failure_or_unknown_objects_never_turn_removal_into_generic_failure() {
    for inject in [true, false] {
        let (root, store) = fixture();
        let first = install(&store, None, PNG_A).unwrap();
        let unknown = rev_dir(&store, &first.revision).join("user-note");
        if inject {
            fail(&store, FailurePoint::Cleanup);
        } else {
            seeddesk_atomic_file::write(&unknown, b"retain").unwrap();
        }
        let removed = store.remove(id(), &first.revision).unwrap();
        assert_eq!(
            (removed.phase, removed.issue),
            (Phase::Removed, Some(ReceiptIssue::CleanupPending))
        );
        assert!(!export(root.path()).exists());
        assert_eq!(store.read(id()).unwrap().png, PNG_A);
        if !inject {
            assert_eq!(stdfs::read(&unknown).unwrap(), b"retain");
            stdfs::remove_file(&unknown).unwrap();
        }
        assert_eq!(
            store.finish_removal(id(), &first.revision).unwrap().issue,
            None
        );
    }
}

#[test]
fn interrupted_cleanup_with_intact_receipt_can_finish() {
    let (_root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    fail(&store, FailurePoint::RemovalSync);
    store.remove(id(), &first.revision).unwrap();
    let revision = rev_dir(&store, &first.revision);
    stdfs::remove_file(revision.join("entry.desktop")).unwrap();
    let done = store.finish_removal(id(), &first.revision).unwrap();
    assert_eq!((done.phase, done.issue), (Phase::Removed, None));
    assert!(!revision.exists());
}

#[test]
fn staged_icon_receipts_verify_snapshot_and_preserve_replacements() {
    let (root, store) = fixture();
    let receipt = store.stage_icon(PNG_A).unwrap();
    assert_eq!(receipt.encoded_length(), PNG_A.len() as u64);
    assert_eq!(receipt.digest(), seeddesk_core::digest::sha256(PNG_A));
    assert_eq!(store.read_icon(&receipt).unwrap(), PNG_A);
    let encoded = serde_json::to_vec(&receipt).unwrap();
    let restored = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(store.read_icon(&restored).unwrap(), PNG_A);
    let path = root.path().join(PRIVATE).join("icons").join(receipt.id());
    stdfs::rename(&path, root.path().join("original-stage")).unwrap();
    seeddesk_atomic_file::write(&path, PNG_B).unwrap();
    assert_err!(store.read_icon(&receipt), StoreError::Conflict);
    assert!(store.discard_icon(&receipt).is_err());
    assert_eq!(stdfs::read(&path).unwrap(), PNG_B);
    let mut forged = receipt.clone();
    forged.id = "../owner".into();
    assert_err!(store.read_icon(&forged), StoreError::InvalidInput);
    let another = store.stage_icon(PNG_A).unwrap();
    store.discard_icon(&another).unwrap();
    assert_err!(store.read_icon(&another), StoreError::NotFound);
}

#[test]
fn payloads_identifiers_staging_and_revision_counts_are_bounded() {
    let (root, store) = fixture();
    for bad in [
        "../escape.desktop",
        "sub/path.desktop",
        "x.desktop\n",
        ".desktop",
        "no-suffix",
    ] {
        let request = InstallRequest {
            id: InstallationId {
                desktop_file_id: bad,
                ..id()
            },
            metadata: b"",
            png: PNG_A,
            expected_revision: None,
        };
        assert_err!(store.install(request, render), StoreError::InvalidInput);
    }
    assert_err!(store.stage_icon(b"not png"), StoreError::InvalidInput);
    assert_err!(
        store.stage_icon(&vec![0; MAX_PNG_BYTES + 1]),
        StoreError::InvalidInput
    );
    assert_err!(
        store.install(
            InstallRequest {
                id: id(),
                metadata: &vec![0; MAX_METADATA_BYTES + 1],
                png: PNG_A,
                expected_revision: None,
            },
            render,
        ),
        StoreError::InvalidInput
    );
    let mut icons = Vec::new();
    for _ in 0..MAX_STAGED_ICONS {
        icons.push(store.stage_icon(PNG_A).unwrap());
    }
    assert_err!(store.stage_icon(PNG_A), StoreError::Capacity);
    store.discard_icon(&icons.pop().unwrap()).unwrap();
    store.stage_icon(PNG_A).unwrap();
    let mut current = install(&store, None, PNG_A).unwrap();
    let first = current.revision.clone();
    for _ in 1..MAX_REVISIONS {
        current = install(&store, Some(&current.revision), PNG_B).unwrap();
    }
    assert_err!(
        install(&store, Some(&current.revision), PNG_A),
        StoreError::Capacity
    );
    assert_eq!(store.read(id()).unwrap().revision, current.revision);
    store.discard_revision(id(), &first).unwrap();
    install(&store, Some(&current.revision), PNG_A).unwrap();
    assert!(export(root.path()).exists());
}

#[test]
fn unsafe_file_modes_and_missing_exports_fail_without_clobbering() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    let icon = store.read(id()).unwrap().icon_path;
    stdfs::set_permissions(&icon, stdfs::Permissions::from_mode(0o666)).unwrap();
    assert!(store.read(id()).is_err());
    assert!(store.remove(id(), &first.revision).is_err());
    assert_eq!(stdfs::read(&icon).unwrap(), PNG_A);
    stdfs::set_permissions(&icon, stdfs::Permissions::from_mode(0o600)).unwrap();
    // Mode changes are user edits too, so use an independent clean store.
    let (other_root, other_store) = fixture();
    let other = install(&other_store, None, PNG_A).unwrap();
    stdfs::remove_file(export(other_root.path())).unwrap();
    assert_err!(
        other_store.remove(id(), &other.revision),
        StoreError::NotFound
    );
    assert!(export(root.path()).exists());
}

#[test]
fn export_collision_after_render_is_prepared_and_preserves_user_bytes() {
    let (root, store) = fixture();
    let destination = export(root.path());
    let prepared = store
        .install(
            InstallRequest {
                id: id(),
                metadata: b"",
                png: PNG_A,
                expected_revision: None,
            },
            |icon| -> io::Result<String> {
                seeddesk_atomic_file::write(&destination, b"user launcher created during staging")?;
                render(icon)
            },
        )
        .unwrap();
    assert_eq!(
        (prepared.phase, prepared.issue),
        (Phase::Prepared, Some(ReceiptIssue::ExportUnavailable))
    );
    assert_eq!(
        stdfs::read(&destination).unwrap(),
        b"user launcher created during staging"
    );
    assert_err!(
        store.recover(id(), &prepared.revision),
        StoreError::Conflict
    );
    stdfs::remove_file(&destination).unwrap();
    assert_eq!(
        store.recover(id(), &prepared.revision).unwrap().phase,
        Phase::Published
    );
}

#[test]
fn replacing_a_private_pointer_or_its_parent_never_retargets_publication() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    let current = slot(&store).join("current");
    stdfs::rename(&current, root.path().join("original-current")).unwrap();
    symlink(first.revision.as_str(), &current).unwrap();
    let replacement = stdfs::symlink_metadata(&current).unwrap().ino();
    assert_err!(store.read(id()), StoreError::Conflict);
    assert!(install(&store, Some(&first.revision), PNG_B).is_err());
    assert!(store.remove(id(), &first.revision).is_err());
    assert_eq!(
        stdfs::symlink_metadata(&current).unwrap().ino(),
        replacement
    );
    let other = tempfile::tempdir().unwrap();
    stdfs::rename(slot(&store), root.path().join("original-slot")).unwrap();
    symlink(other.path(), slot(&store)).unwrap();
    assert!(store.read(id()).is_err());
    assert!(install(&store, Some(&first.revision), PNG_B).is_err());
    assert!(stdfs::read_dir(other.path()).unwrap().next().is_none());
}

#[test]
fn initial_staging_retry_reclaims_only_a_known_complete_orphan() {
    let (_root, store) = fixture();
    fail(&store, FailurePoint::BeforePublication);
    assert!(install(&store, None, PNG_A).is_err());
    assert_err!(store.read(id()), StoreError::NotFound);
    let abandoned = store.revisions(id()).unwrap();
    assert_eq!(abandoned.len(), 1);
    store.discard_revision(id(), &abandoned[0]).unwrap();
    let created = install(&store, None, PNG_B).unwrap();
    assert_eq!(created.phase, Phase::Published);
    assert_eq!(store.revisions(id()).unwrap(), [created.revision]);
}

#[test]
fn one_app_installation_owns_multiple_independent_launcher_ids() {
    let (root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    let other_name = format!("{}.desktop", "a".repeat(247));
    assert_eq!(other_name.len(), 255);
    let other_id = InstallationId {
        desktop_file_id: &other_name,
        ..id()
    };
    let other = store
        .install(
            InstallRequest {
                id: other_id,
                metadata: b"other launcher",
                png: PNG_B,
                expected_revision: None,
            },
            render,
        )
        .unwrap();
    assert_eq!(other.phase, Phase::Published);
    assert_eq!(store.read(id()).unwrap().png, PNG_A);
    assert_eq!(store.read(other_id).unwrap().png, PNG_B);
    store.remove(id(), &first.revision).unwrap();
    assert!(store.read(id()).is_err());
    assert_eq!(store.read(other_id).unwrap().revision, other.revision);
    assert!(root.path().join("applications").join(&other_name).exists());
    store.remove(other_id, &other.revision).unwrap();
}

#[test]
fn removal_recovery_retains_exact_revision_proof_after_current_is_gone() {
    let (_root, store) = fixture();
    let first = install(&store, None, PNG_A).unwrap();
    fail(&store, FailurePoint::Cleanup);
    let removed = store.remove(id(), &first.revision).unwrap();
    assert_eq!(removed.phase, Phase::Removed);
    stdfs::remove_file(slot(&store).join("current")).unwrap();
    assert_eq!(store.removed_revision(id()).unwrap(), first.revision);
    assert_err!(
        store.finish_removal(id(), &zero_revision()),
        StoreError::Conflict
    );
    assert!(rev_dir(&store, &first.revision).join("icon.png").exists());
    assert_eq!(
        store
            .finish_removal(id(), &first.revision)
            .unwrap()
            .revision,
        first.revision
    );
    assert!(!slot(&store).exists());

    let (_other_root, other_store) = fixture();
    let installed = install(&other_store, None, PNG_A).unwrap();
    fail(&other_store, FailurePoint::Cleanup);
    other_store.remove(id(), &installed.revision).unwrap();
    let private = slot(&other_store);
    stdfs::remove_file(private.join("current")).unwrap();
    stdfs::remove_file(private.join("removed")).unwrap();
    assert!(other_store.removed_revision(id()).is_err());
    assert!(other_store
        .finish_removal(id(), &installed.revision)
        .is_err());
    assert!(private
        .join(installed.revision.as_str())
        .join("icon.png")
        .exists());
}

#[test]
fn receipt_probe_reserves_bounded_sizes_without_treating_payloads_as_validated() {
    let (_root, store) = fixture();
    let installed = install(&store, None, PNG_A).unwrap();
    let original = store.read(id()).unwrap();
    let description = store.describe(id()).unwrap();
    assert_eq!(description.revision, installed.revision);
    assert_eq!(description.phase, Phase::Published);
    assert_eq!(description.entry_bytes as usize, original.entry.len());
    assert_eq!(description.icon_bytes as usize, PNG_A.len());
    assert_eq!(description.metadata, original.metadata);
    let pointer = original.icon_path.parent().unwrap().join("pointer");
    stdfs::remove_file(&pointer).unwrap();
    symlink(installed.revision.as_str(), &pointer).unwrap();
    assert_err!(store.describe(id()), StoreError::Conflict);
    stdfs::remove_file(&pointer).unwrap();
    stdfs::hard_link(slot(&store).join("current"), &pointer).unwrap();
    // The probe intentionally opens no payload. Its sizes reserve later IO;
    // only a full exact-revision read may return content or grant execution.
    stdfs::remove_file(&original.icon_path).unwrap();
    assert_eq!(
        store.describe(id()).unwrap().icon_bytes as usize,
        PNG_A.len()
    );
    assert_err!(store.read(id()), StoreError::NotFound);
    let receipt_path = original.icon_path.parent().unwrap().join("receipt");
    let mut changed: serde_json::Value =
        serde_json::from_slice(&stdfs::read(&receipt_path).unwrap()).unwrap();
    changed["icon"]["len"] = u64::MAX.into();
    seeddesk_atomic_file::write(receipt_path, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert_err!(store.describe(id()), StoreError::Conflict);
}

#[test]
fn unpublished_owned_receipt_can_be_removed_without_publishing_or_touching_foreign_files() {
    for foreign in [false, true] {
        let (root, store) = fixture();
        let app_data = root.path().join("application-data");
        seeddesk_atomic_file::write(&app_data, "keep application data").unwrap();
        fail(&store, FailurePoint::PointerSync);
        let prepared = install(&store, None, PNG_A).unwrap();
        assert_eq!(prepared.phase, Phase::Prepared);
        assert_eq!(store.describe(id()).unwrap().phase, Phase::Prepared);
        let destination = export(root.path());
        if foreign {
            seeddesk_atomic_file::write(&destination, "foreign file").unwrap();
            assert_err!(store.remove(id(), &prepared.revision), StoreError::Conflict);
            assert_eq!(stdfs::read_to_string(destination).unwrap(), "foreign file");
        } else {
            assert_eq!(
                store.remove(id(), &prepared.revision).unwrap().phase,
                Phase::Removed
            );
            assert!(!destination.exists());
            assert_err!(store.describe(id()), StoreError::NotFound);
        }
        assert_eq!(
            stdfs::read_to_string(app_data).unwrap(),
            "keep application data"
        );
    }
}

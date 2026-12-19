use super::*;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

#[test]
fn replacing_keeps_the_chosen_directory_when_its_path_is_swapped() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("chosen");
    let elsewhere = root.path().join("elsewhere");
    std::fs::create_dir(&directory).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    let path = directory.join("document");
    crate::write(&path, b"old").unwrap();
    crate::write(elsewhere.join("document"), b"private").unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"new").unwrap();
    let moved = root.path().join("moved");
    std::fs::rename(&directory, &moved).unwrap();
    symlink(&elsewhere, &directory).unwrap();

    let receipt = replacement.commit_synced().unwrap();

    assert_eq!(std::fs::read(moved.join("document")).unwrap(), b"new");
    assert_eq!(
        std::fs::read(elsewhere.join("document")).unwrap(),
        b"private"
    );
    assert_eq!(
        receipt.metadata.ino(),
        std::fs::metadata(moved.join("document")).unwrap().ino()
    );
    assert_eq!(std::fs::read_dir(&moved).unwrap().count(), 1);
}

#[test]
fn exact_destinations_traverse_ancestors_without_listing_them() {
    let root = tempfile::tempdir().unwrap();
    let ancestor = root.path().join("search-only");
    let chosen = ancestor.join("chosen");
    std::fs::create_dir_all(&chosen).unwrap();
    struct RestorePermissions<'a>(&'a Path);
    impl Drop for RestorePermissions<'_> {
        fn drop(&mut self) {
            std::fs::set_permissions(self.0, Permissions::from_mode(0o700)).unwrap();
        }
    }
    let _restore = RestorePermissions(&ancestor);
    std::fs::set_permissions(&ancestor, Permissions::from_mode(0o111)).unwrap();

    let path = chosen.join("document");
    let mut opened = PinnedFile::create_new(&path).unwrap();
    opened.validate().unwrap();
    opened.file_mut().write_all(b"first").unwrap();
    opened.file().sync_all().unwrap();
    opened.sync_directory().unwrap();
    PinnedFile::open_exact(&path).unwrap().validate().unwrap();

    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"second").unwrap();
    replacement.commit_synced().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"second");
}

#[test]
fn exact_parent_acquisition_rejects_links_at_any_ancestor() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::create_dir(real.join("nested")).unwrap();
    crate::write(real.join("nested/document"), b"private").unwrap();
    symlink(&real, root.path().join("alias")).unwrap();
    let path = root.path().join("alias/nested/document");
    assert!(PinnedReplacing::create_exact(&path).is_err());
    assert!(PinnedFile::open_exact(&path).is_err());
    assert_eq!(
        std::fs::read(real.join("nested/document")).unwrap(),
        b"private"
    );
}

#[test]
fn a_swapped_private_payload_is_never_published_or_removed_as_ours() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"new").unwrap();
    let stage_directory = root.path().join(replacement.stage.stage_directory_name());
    let payload = stage_directory.join("payload");
    std::fs::rename(&payload, stage_directory.join("moved-payload")).unwrap();
    crate::write(&payload, b"foreign").unwrap();

    assert!(replacement.commit_synced().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    assert_eq!(std::fs::read(&payload).unwrap(), b"foreign");
}

#[test]
fn a_target_changed_while_the_stage_is_synced_is_not_overwritten() {
    use crate::test_support::{with_sync, SyncKind};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"ours").unwrap();
    let external = path.clone();
    let result = with_sync(
        move |kind, _| {
            if kind == SyncKind::File {
                crate::write(&external, b"outside").unwrap();
            }
            Ok(())
        },
        || replacement.commit_synced(),
    );
    assert!(destination_changed(&result.unwrap_err()));
    assert_eq!(std::fs::read(&path).unwrap(), b"outside");
}

#[test]
fn a_receipt_describes_the_held_published_file_after_an_outside_replacement() {
    use crate::test_support::{with_sync, SyncKind};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"ours").unwrap();
    let ours = replacement.file().metadata().unwrap().ino();
    let external = path.clone();
    let mut changed_once = false;
    let receipt = with_sync(
        move |kind, _| {
            if kind == SyncKind::Directory && !changed_once {
                changed_once = true;
                crate::write(&external, b"outside").unwrap();
            }
            Ok(())
        },
        || replacement.commit_synced().unwrap(),
    );
    assert_eq!(receipt.metadata.ino(), ours);
    assert_eq!(receipt.metadata.len(), 4);
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), ours);
    assert_eq!(std::fs::read(&path).unwrap(), b"outside");
}

#[test]
fn nonsticky_shared_folders_use_an_owner_only_staging_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), Permissions::from_mode(0o777)).unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    assert_eq!(
        replacement
            .stage
            .stage_directory()
            .metadata()
            .unwrap()
            .mode()
            & 0o077,
        0
    );
    replacement.write_all(b"new").unwrap();
    replacement.commit_synced().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn changed_ownership_needs_exact_consent_and_never_silently_restores_broader_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"content").unwrap();
    let file = File::open(&path).unwrap();
    let mut wanted = AccessSettings::read(&file).unwrap();
    wanted.group = wanted.group.wrapping_add(1);
    wanted.mode = 0o660;
    let denied = |_: &File, _: u32, _: u32| Err(io::ErrorKind::PermissionDenied.into());
    let error = preserve_access(&file, &wanted, None, denied).unwrap_err();
    let consent = access_change(&error).unwrap().clone();
    assert_eq!(consent.before.group, wanted.group);
    assert_ne!(consent.after.group, wanted.group);
    assert_eq!(consent.after.mode, 0o660);
    preserve_access(&file, &wanted, Some(&consent), denied).unwrap();
    let mut different = consent;
    different.after.mode = 0o600;
    assert!(
        access_change(&preserve_access(&file, &wanted, Some(&different), denied).unwrap_err())
            .is_some()
    );
}

#[test]
fn existing_access_settings_are_preserved_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    let before = AccessSettings::read(&File::open(&path).unwrap()).unwrap();
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"new").unwrap();
    let receipt = replacement.commit_synced().unwrap();
    assert_eq!(receipt.metadata.mode() & 0o7777, 0o640);
    assert_eq!(
        AccessSettings::read(&File::open(&path).unwrap()).unwrap(),
        before
    );
}

#[test]
fn an_exclusive_new_publication_preserves_any_name_that_appeared() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    let mut replacement = PinnedReplacing::create_exact(&path).unwrap();
    replacement.write_all(b"new").unwrap();
    crate::write(&path, b"outside").unwrap();
    assert_eq!(
        replacement.commit_new_synced().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"outside");
}

#[test]
fn in_place_open_never_truncates_and_refuses_a_swapped_entry_before_writing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document");
    crate::write(&path, b"old").unwrap();
    let pinned = PinnedFile::open_exact(&path).unwrap();
    assert_eq!(pinned.file().metadata().unwrap().len(), 3);
    crate::write(&path, b"outside").unwrap();
    assert!(destination_changed(&pinned.validate().unwrap_err()));
    assert_eq!(std::fs::read(&path).unwrap(), b"outside");
}

#[test]
fn in_place_creation_is_exclusive_and_final_links_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("new");
    let mut pinned = PinnedFile::create_new(&path).unwrap();
    pinned.validate().unwrap();
    pinned.file_mut().write_all(b"new").unwrap();
    pinned.file().sync_all().unwrap();
    pinned.sync_directory().unwrap();
    assert_eq!(
        PinnedFile::create_new(&path).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    symlink(&path, root.path().join("link")).unwrap();
    assert!(PinnedFile::open_exact(root.path().join("link")).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

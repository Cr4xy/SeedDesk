use super::*;
use rustix::fs::{renameat_with, RenameFlags};
use std::fs::{self, OpenOptions};
use std::os::unix::ffi::OsStringExt;

fn writable(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}
fn location(parent: &Path, name: &OsStr) -> HeldLocation {
    HeldLocation::new(
        File::open(parent).unwrap(),
        name.to_owned(),
        parent.join(name),
    )
    .unwrap()
}

#[test]
fn context_accepts_only_explicit_safe_settings() {
    let context = Context::new(
        PathBuf::from("/home/test/.local/share"),
        123,
        "2026-10-14T23:00:00".into(),
    )
    .unwrap();
    assert_eq!(context.uid(), 123);
    assert_eq!(context.deletion_date(), "2026-10-14T23:00:00");
    for path in [
        "relative",
        "/",
        "/home/../evil",
        "/home/./test",
        "/home//test",
    ] {
        assert!(Context::new(PathBuf::from(path), 123, "2026-10-14T23:00:00".into()).is_err());
    }
    assert!(Context::new(
        PathBuf::from("/home/test"),
        123,
        "now\nPath=elsewhere".into()
    )
    .is_err());
}

#[test]
fn held_recovery_locations_follow_directory_renames_without_retargeting() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let old = fixture.path().join("old");
    let new = fixture.path().join("new");
    fs::create_dir(&old).unwrap();
    let name = OsString::from_vec(b"raw\xff".to_vec());
    seeddesk_atomic_file::write(old.join(&name), b"held payload").unwrap();
    let held = location(&old, &name);
    fs::rename(&old, &new).unwrap();
    fs::create_dir(&old).unwrap();
    seeddesk_atomic_file::write(old.join(&name), b"replacement").unwrap();
    assert_eq!(held.logical_path(), old.join(&name));
    assert_eq!(
        held.observe().unwrap(),
        LocationObservation::Named(new.join(&name))
    );
    assert!(held
        .verify_parent(&MountTable::read_current().unwrap())
        .is_err());
    assert_eq!(fs::read(new.join(&name)).unwrap(), b"held payload");
    assert_eq!(fs::read(old.join(&name)).unwrap(), b"replacement");
}

#[test]
fn detached_recovery_parent_is_explicit_and_handles_remain_held() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let parent = fixture.path().join("removed");
    fs::create_dir(&parent).unwrap();
    let held = location(&parent, OsStr::new("item"));
    fs::remove_dir(&parent).unwrap();
    assert!(matches!(
        held.observe().unwrap(),
        LocationObservation::Detached { .. }
    ));
    assert_eq!(held.parent().metadata().unwrap().nlink(), 0);
}

#[test]
fn checkpoints_detect_name_substitution_without_moving_either_file() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("source");
    let moved_aside = fixture.path().join("aside");
    seeddesk_atomic_file::write(&path, b"requested").unwrap();
    let mounts = MountTable::read_current().unwrap();
    let entry = CheckedEntry::from_file(writable(&path), &path, &mounts).unwrap();
    let target = location(fixture.path(), OsStr::new("target"));
    let cancel = AtomicBool::new(false);
    let observer = CheckedTransfer::new(&entry, &cancel);
    observer
        .check_with_table(TransferPhase::Ready(&target), &mounts)
        .unwrap();
    fs::rename(&path, &moved_aside).unwrap();
    seeddesk_atomic_file::write(&path, b"substitution").unwrap();
    assert!(matches!(
        observer.check_with_table(TransferPhase::Ready(&target), &mounts),
        Err(Error::Entry(EntryError::IdentityChanged))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"substitution");
    assert_eq!(fs::read(&moved_aside).unwrap(), b"requested");
    assert!(!target.logical_path().exists());
}

#[test]
fn cancellation_after_move_does_not_turn_a_verified_move_into_rollback() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("source");
    seeddesk_atomic_file::write(&path, b"requested").unwrap();
    let mounts = MountTable::read_current().unwrap();
    let entry = CheckedEntry::from_file(writable(&path), &path, &mounts).unwrap();
    let target = location(fixture.path(), OsStr::new("target"));
    let cancel = AtomicBool::new(true);
    let observer = CheckedTransfer::new(&entry, &cancel);
    assert!(matches!(
        observer.check_with_table(TransferPhase::Ready(&target), &mounts),
        Err(Error::Cancelled)
    ));
    cancel.store(false, Ordering::Release);
    observer
        .check_with_table(TransferPhase::Ready(&target), &mounts)
        .unwrap();
    renameat_with(
        entry.parent(),
        entry.basename(),
        target.parent(),
        target.basename(),
        RenameFlags::NOREPLACE,
    )
    .unwrap();
    cancel.store(true, Ordering::Release);
    observer
        .check_with_table(TransferPhase::Moved(&target), &mounts)
        .unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(target.logical_path()).unwrap(), b"requested");
}

#[test]
fn unsupported_destination_is_rejected_before_any_path_open() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let held = location(fixture.path(), OsStr::new("target"));
    let table = MountTable::from_bytes(
        b"1 9 8:1 / / rw - ext4 local rw\n2 1 0:1 / /proc rw - fuse.portal remote rw\n",
    )
    .unwrap();
    let unsupported = HeldLocation::new(
        held.parent().try_clone().unwrap(),
        OsString::from("target"),
        PathBuf::from("/proc/never-open-this/target"),
    )
    .unwrap();
    assert!(matches!(
        unsupported.verify_parent(&table),
        Err(Error::Mount(MountError::Unsupported))
    ));
}

#[test]
fn recovery_pins_observed_payload_separately_from_requested_source() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("source");
    let aside = fixture.path().join("requested-aside");
    seeddesk_atomic_file::write(&path, b"requested").unwrap();
    let mounts = MountTable::read_current().unwrap();
    let entry = CheckedEntry::from_file(writable(&path), &path, &mounts).unwrap();
    let target = location(fixture.path(), OsStr::new("target"));
    let cancel = AtomicBool::new(false);
    let observer = CheckedTransfer::new(&entry, &cancel);
    observer
        .check_with_table(TransferPhase::Ready(&target), &mounts)
        .unwrap();
    // Deterministic replacement in the gap after Ready and before rename.
    fs::rename(&path, &aside).unwrap();
    seeddesk_atomic_file::write(&path, b"unexpected payload").unwrap();
    renameat_with(
        entry.parent(),
        entry.basename(),
        target.parent(),
        target.basename(),
        RenameFlags::NOREPLACE,
    )
    .unwrap();
    assert!(matches!(
        observer.check_with_table(TransferPhase::Moved(&target), &mounts),
        Err(Error::Entry(EntryError::IdentityChanged))
    ));
    let observed = ObservedPayload::at(&target, &mounts).unwrap();
    assert_ne!(observed.identity(), entry.identity());
    observed.verify_at(&target, &mounts).unwrap();
    let observed_identity = observed.identity();
    seeddesk_atomic_file::write(target.logical_path(), b"another replacement").unwrap();
    assert!(matches!(
        observed.verify_at(&target, &mounts),
        Err(Error::PayloadChanged)
    ));
    assert_eq!(
        FileIdentity::read_fd(observed.file()).unwrap(),
        observed_identity
    );
    assert_eq!(
        FileIdentity::read_fd(entry.file()).unwrap(),
        entry.identity()
    );
    assert_eq!(fs::read(&aside).unwrap(), b"requested");
    assert_eq!(
        fs::read(target.logical_path()).unwrap(),
        b"another replacement"
    );
}

use super::*;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{symlink, DirBuilderExt, FileExt, PermissionsExt};
use std::path::PathBuf;

fn stage_path(directory: &Path, stage: &NewFile) -> PathBuf {
    directory.join(stage.stage_directory_name())
}

fn payload(stage: &NewFile) -> Vec<u8> {
    let mut bytes = vec![0; stage.file().metadata().unwrap().len() as usize];
    stage.file().read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

#[test]
fn held_directory_survives_rename() {
    let fixture = tempfile::tempdir().unwrap();
    let chosen = fixture.path().join("chosen");
    let moved = fixture.path().join("moved");
    fs::create_dir(&chosen).unwrap();
    let directory = PublishDirectory::from_file(File::open(&chosen).unwrap()).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"received").unwrap();
    fs::rename(&chosen, &moved).unwrap();
    let receipt = stage.publish("saved").unwrap();
    assert_eq!(fs::read(moved.join("saved")).unwrap(), b"received");
    assert_eq!(receipt.directory, directory.identity());
    assert!(!chosen.exists());
    stage.discard().unwrap();
}

#[test]
fn replacing_original_directory_path_does_not_redirect_publication() {
    let fixture = tempfile::tempdir().unwrap();
    let chosen = fixture.path().join("chosen");
    let moved = fixture.path().join("moved");
    let unrelated = fixture.path().join("unrelated");
    fs::create_dir(&chosen).unwrap();
    fs::create_dir(&unrelated).unwrap();
    let directory = PublishDirectory::open(&chosen).unwrap();
    fs::rename(&chosen, &moved).unwrap();
    symlink(&unrelated, &chosen).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"held destination").unwrap();
    stage.publish("saved").unwrap();
    assert_eq!(fs::read(moved.join("saved")).unwrap(), b"held destination");
    assert!(fs::read_dir(&unrelated).unwrap().next().is_none());
    stage.discard().unwrap();
}

#[test]
fn every_existing_target_type_is_unchanged_and_stage_can_retry() {
    for kind in ["regular", "directory", "symlink", "dangling symlink"] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let target = fixture.path().join("occupied");
        let referent = fixture.path().join("referent");
        crate::write(&referent, b"referent bytes").unwrap();
        match kind {
            "regular" => crate::write(&target, b"original").unwrap(),
            "directory" => {
                fs::create_dir(&target).unwrap();
                crate::write(target.join("child"), b"child bytes").unwrap();
            }
            "symlink" => symlink(&referent, &target).unwrap(),
            "dangling symlink" => symlink("absent", &target).unwrap(),
            _ => unreachable!(),
        }
        let before = fs::symlink_metadata(&target).unwrap();
        let mut stage = directory.stage().unwrap();
        stage.write_all(b"new bytes").unwrap();
        let stage_name = stage_path(fixture.path(), &stage);
        assert_eq!(
            stage.publish("occupied").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists,
            "{kind}"
        );
        assert_eq!(payload(&stage), b"new bytes");
        assert!(stage_name.join(PAYLOAD).is_file());
        assert!(stage.published().is_none());
        let after = fs::symlink_metadata(&target).unwrap();
        assert_eq!(FileIdentity::of(&before), FileIdentity::of(&after));
        match kind {
            "regular" => assert_eq!(fs::read(&target).unwrap(), b"original"),
            "directory" => {
                assert_eq!(fs::read(target.join("child")).unwrap(), b"child bytes")
            }
            "symlink" => assert_eq!(fs::read_link(&target).unwrap(), referent),
            "dangling symlink" => assert_eq!(fs::read_link(&target).unwrap(), Path::new("absent")),
            _ => unreachable!(),
        }
        assert_eq!(fs::read(&referent).unwrap(), b"referent bytes");
        stage.publish("another name").unwrap();
        stage.discard().unwrap();
        assert!(!stage_name.exists());
        assert_eq!(
            fs::read(fixture.path().join("another name")).unwrap(),
            b"new bytes"
        );
    }
}

#[test]
fn reservation_skips_files_directories_and_symlinks_without_adopting_them() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    crate::write(fixture.path().join("file"), b"kept").unwrap();
    fs::create_dir(fixture.path().join("directory")).unwrap();
    symlink("directory", fixture.path().join("symlink")).unwrap();
    let names = ["file", "directory", "symlink", "fresh"].map(OsString::from);
    let mut stage = directory.stage_with_names(names).unwrap();
    assert_eq!(stage.stage_directory_name(), "fresh");
    assert_eq!(fs::read(fixture.path().join("file")).unwrap(), b"kept");
    assert_eq!(
        fs::read_link(fixture.path().join("symlink")).unwrap(),
        Path::new("directory")
    );
    assert_eq!(
        stage.stage_directory().metadata().unwrap().mode() & 0o077,
        0
    );
    assert_eq!(stage.file().metadata().unwrap().mode() & 0o177, 0);
    stage.discard().unwrap();
    assert_eq!(
        directory
            .stage_with_names(["file".into()])
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(fs::read_dir(fixture.path().join("directory"))
        .unwrap()
        .next()
        .is_none());
}

#[test]
fn invalid_target_and_reservation_components_are_refused_without_data_loss() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"kept").unwrap();
    for invalid in [b"".as_slice(), b".", b"..", b"/absolute", b"a/b", b"a\0b"] {
        let name = OsStr::from_bytes(invalid);
        assert_eq!(
            stage.publish(name).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            directory
                .stage_with_names([name.to_owned()])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(payload(&stage), b"kept");
    }
    stage.discard().unwrap();
}

#[test]
fn symlink_or_regular_file_cannot_replace_the_held_payload() {
    for symlink_replacement in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let mut stage = directory.stage().unwrap();
        stage.write_all(b"owned bytes").unwrap();
        let root = stage_path(fixture.path(), &stage);
        fs::rename(root.join(PAYLOAD), root.join("retained")).unwrap();
        let unrelated = fixture.path().join("unrelated");
        crate::write(&unrelated, b"unrelated bytes").unwrap();
        if symlink_replacement {
            symlink(&unrelated, root.join(PAYLOAD)).unwrap();
        } else {
            crate::write(root.join(PAYLOAD), b"replacement bytes").unwrap();
        }
        assert_eq!(
            stage.publish("saved").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            stage.discard().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(payload(&stage), b"owned bytes");
        assert_eq!(fs::read(root.join("retained")).unwrap(), b"owned bytes");
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated bytes");
        assert!(!fixture.path().join("saved").exists());
        assert!(fs::symlink_metadata(root.join(PAYLOAD)).is_ok());
    }
}

#[test]
fn swapped_stage_directory_is_refused_and_never_removed() {
    for symlink_replacement in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let mut stage = directory.stage().unwrap();
        stage.write_all(b"retained bytes").unwrap();
        let original = stage_path(fixture.path(), &stage);
        let retained = fixture.path().join("retained directory");
        fs::rename(&original, &retained).unwrap();
        if symlink_replacement {
            symlink(&retained, &original).unwrap();
        } else {
            fs::DirBuilder::new().mode(0o700).create(&original).unwrap();
            crate::write(original.join("foreign"), b"foreign bytes").unwrap();
        }
        assert_eq!(
            stage.publish("saved").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            stage.discard().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(retained.join(PAYLOAD)).unwrap(), b"retained bytes");
        assert!(fs::symlink_metadata(&original).is_ok());
        if !symlink_replacement {
            assert_eq!(
                fs::read(original.join("foreign")).unwrap(),
                b"foreign bytes"
            );
        }
    }
}

#[test]
fn stage_protection_and_hard_link_changes_are_refused() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"private").unwrap();
    let root = stage_path(fixture.path(), &stage);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(
        stage.publish("saved").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::hard_link(root.join(PAYLOAD), root.join("alias")).unwrap();
    assert_eq!(
        stage.publish("saved").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        stage.discard().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    fs::remove_file(root.join("alias")).unwrap();
    stage.discard().unwrap();
}

#[test]
fn partial_read_and_write_errors_keep_the_bytes_for_the_caller() {
    struct FailingSource(bool);
    impl Read for FailingSource {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("injected source failure"));
            }
            if buffer.is_empty() {
                return Ok(0);
            }
            buffer[0] = b'x';
            self.0 = true;
            Ok(1)
        }
    }
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    assert!(io::copy(&mut FailingSource(false), &mut stage).is_err());
    assert_eq!(payload(&stage), b"x");
    // A real read-only descriptor deterministically makes the next write fail
    // without storage exhaustion, timing, subprocesses or changed inode identity.
    stage.file = File::open(stage_path(fixture.path(), &stage).join(PAYLOAD)).unwrap();
    assert!(stage.write_all(b"tail").is_err());
    assert_eq!(payload(&stage), b"x");
    assert!(stage.published().is_none());
    let receipt = stage.publish("saved partial data").unwrap();
    assert_eq!(receipt.bytes, 1);
    stage.discard().unwrap();
    assert_eq!(
        fs::read(fixture.path().join("saved partial data")).unwrap(),
        b"x"
    );
}

#[test]
fn dropping_a_failed_or_unfinished_stage_keeps_its_data() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    crate::write(fixture.path().join("occupied"), b"original").unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"recovery bytes").unwrap();
    let root = stage_path(fixture.path(), &stage);
    assert!(stage.publish("occupied").is_err());
    drop(stage);
    assert_eq!(fs::read(root.join(PAYLOAD)).unwrap(), b"recovery bytes");
}

#[test]
fn discard_removes_only_owned_entries_and_can_finish_after_cleanup_failure() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"discarded by caller").unwrap();
    let root = stage_path(fixture.path(), &stage);
    crate::write(root.join("foreign"), b"not owned by cleanup").unwrap();
    assert!(stage.discard().is_err());
    assert!(!root.join(PAYLOAD).exists());
    assert_eq!(
        fs::read(root.join("foreign")).unwrap(),
        b"not owned by cleanup"
    );
    assert!(stage.write_all(b"more").is_err());
    fs::remove_file(root.join("foreign")).unwrap();
    stage.discard().unwrap();
    stage.discard().unwrap();
    assert!(!root.exists());
}

#[test]
fn successful_receipt_names_the_final_inode_and_cleanup_cannot_undo_it() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.write_all(b"complete bytes").unwrap();
    let root = stage_path(fixture.path(), &stage);
    let staged_identity = stage.file_identity();
    let receipt = stage.publish("saved").unwrap();
    let final_metadata = fs::metadata(fixture.path().join("saved")).unwrap();
    assert_eq!(receipt.file, staged_identity);
    assert_eq!(receipt.file, FileIdentity::of(&final_metadata));
    assert_eq!(receipt.directory, directory.identity());
    assert_eq!(receipt.target_name, "saved");
    assert_eq!(receipt.bytes, 14);
    assert_eq!(stage.published(), Some(&receipt));
    assert!(!root.join(PAYLOAD).exists());
    assert_eq!(
        stage.write_all(b"late").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(
        stage.publish("again").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    crate::write(root.join("foreign"), b"kept").unwrap();
    assert!(stage.discard().is_err());
    assert_eq!(stage.published(), Some(&receipt));
    fs::remove_file(root.join("foreign")).unwrap();
    stage.discard().unwrap();
    assert_eq!(stage.published(), Some(&receipt));
    assert_eq!(
        fs::read(fixture.path().join("saved")).unwrap(),
        b"complete bytes"
    );
}

#[test]
fn a_held_source_streams_directly_even_after_its_name_is_replaced() {
    let fixture = tempfile::tempdir().unwrap();
    let source_path = fixture.path().join("source");
    crate::write(&source_path, b"held source bytes").unwrap();
    let mut source = File::open(&source_path).unwrap();
    crate::write(&source_path, b"replacement source bytes").unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = directory.stage().unwrap();
    assert_eq!(io::copy(&mut source, &mut stage).unwrap(), 17);
    let receipt = stage.publish("copied").unwrap();
    assert_eq!(receipt.bytes, 17);
    assert_eq!(
        fs::read(fixture.path().join("copied")).unwrap(),
        b"held source bytes"
    );
    stage.discard().unwrap();
}

#[test]
fn directory_authority_rejects_regular_files_symlinks_and_unprotected_shared_directories() {
    let fixture = tempfile::tempdir().unwrap();
    let file_path = fixture.path().join("file");
    crate::write(&file_path, b"bytes").unwrap();
    assert_eq!(
        PublishDirectory::from_file(File::open(&file_path).unwrap())
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotADirectory
    );
    let alias = fixture.path().join("alias");
    symlink(fixture.path(), &alias).unwrap();
    assert!(PublishDirectory::open(&alias).is_err());
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        directory.stage().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o1777)).unwrap();
    let mut stage = directory.stage().unwrap();
    stage.discard().unwrap();
}

#[test]
fn unsupported_no_replace_is_a_refusal_and_other_errors_keep_their_meaning() {
    for error in [
        rustix::io::Errno::NOSYS,
        rustix::io::Errno::INVAL,
        rustix::io::Errno::OPNOTSUPP,
    ] {
        assert_eq!(publication_error(error).kind(), io::ErrorKind::Unsupported);
    }
    assert_eq!(
        publication_error(rustix::io::Errno::EXIST).kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        publication_error(rustix::io::Errno::XDEV).raw_os_error(),
        Some(rustix::io::Errno::XDEV.raw_os_error())
    );
}

// These deterministic name-operation seams check receipt accounting. The
// private namespace follows account trust, not hostile same-UID exclusion.
#[test]
fn discard_keeps_original_custody_when_successful_unlink_does_not_retire_it() {
    for directory_swap in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let mut stage = directory.stage().unwrap();
        stage.write_all(b"original bytes").unwrap();
        let original = stage_path(fixture.path(), &stage);
        let moved = fixture.path().join("moved-original");
        let mut injected = false;
        let result = stage.discard_with(|parent, name, flags| {
            if flags.contains(AtFlags::REMOVEDIR) == directory_swap {
                assert!(!injected);
                injected = true;
                if directory_swap {
                    fs::rename(&original, &moved)?;
                    fs::DirBuilder::new().mode(0o700).create(&original)?;
                } else {
                    fs::rename(original.join(PAYLOAD), &moved)?;
                    crate::write(original.join(PAYLOAD), b"replacement")?;
                }
            }
            rustix::fs::unlinkat(parent, name, flags).map_err(Into::into)
        });
        assert!(injected && result.is_err());
        assert!(stage.directory_present);
        assert_eq!(stage.file_present, !directory_swap);
        assert_eq!(
            FileIdentity::of(&stage.file.metadata().unwrap()),
            stage.file_identity
        );
        assert_eq!(
            FileIdentity::of(&stage.stage_directory.metadata().unwrap()),
            stage.stage_identity
        );
        if directory_swap {
            assert!(stage.stage_directory.metadata().unwrap().nlink() > 0);
            fs::rename(&moved, &original).unwrap();
        } else {
            assert_eq!(stage.file.metadata().unwrap().nlink(), 1);
            assert_eq!(payload(&stage), b"original bytes");
            // An absent leaf is still not evidence of original retirement.
            assert!(stage.discard().is_err());
            assert!(stage.file_present);
            fs::remove_file(&moved).unwrap();
        }
        stage.discard().unwrap();
        assert!(!stage.file_present && !stage.directory_present);
        assert_eq!(stage.file.metadata().unwrap().nlink(), 0);
        assert_eq!(stage.stage_directory.metadata().unwrap().nlink(), 0);
        // Cached completion never grants authority over a later same-name entry.
        fs::create_dir(&original).unwrap();
        crate::write(original.join("foreign"), b"keep").unwrap();
        stage.discard().unwrap();
        assert_eq!(fs::read(original.join("foreign")).unwrap(), b"keep");
    }
}

#[test]
fn initialization_cleanup_retains_original_fds_after_false_named_retirement() {
    for directory_swap in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let original = fixture.path().join("reserved");
        let moved = fixture.path().join("moved-original");
        let mut error = directory
            .stage_with([Ok("reserved".into())], |step, reservation| {
                if step == ReservationStep::PayloadOpened {
                    reservation.file.as_ref().unwrap().write_all(b"keep")?;
                    return Err(io::Error::other("controlled initialization failure"));
                }
                Ok(())
            })
            .unwrap_err();
        let failure = error
            .get_mut()
            .unwrap()
            .downcast_mut::<ReservationFailure>()
            .unwrap();
        let payload_identity = failure.payload_identity().unwrap();
        let stage_identity = failure.stage_identity().unwrap();
        failure.payload().unwrap().set_len(0).unwrap();
        let mut injected = false;
        let result = failure.retained.cleanup_empty_with(|parent, name, flags| {
            if flags.contains(AtFlags::REMOVEDIR) == directory_swap {
                assert!(!injected);
                injected = true;
                if directory_swap {
                    fs::rename(&original, &moved)?;
                    fs::DirBuilder::new().mode(0o700).create(&original)?;
                } else {
                    fs::rename(original.join(PAYLOAD), &moved)?;
                    crate::write(original.join(PAYLOAD), b"")?;
                }
            }
            rustix::fs::unlinkat(parent, name, flags).map_err(Into::into)
        });
        assert!(injected && result.is_err());
        assert_eq!(failure.stage_identity(), Some(stage_identity));
        assert!(!failure.cleaned);
        if directory_swap {
            assert!(failure.payload().is_none());
            assert!(
                failure
                    .stage_directory()
                    .unwrap()
                    .metadata()
                    .unwrap()
                    .nlink()
                    > 0
            );
            fs::rename(&moved, &original).unwrap();
        } else {
            assert_eq!(failure.payload_identity(), Some(payload_identity));
            assert_eq!(failure.payload().unwrap().metadata().unwrap().nlink(), 1);
            assert!(failure.cleanup_empty().is_err());
            fs::remove_file(&moved).unwrap();
        }
        failure.cleanup_empty().unwrap();
        assert!(failure.cleaned);
        assert_eq!(
            failure
                .stage_directory()
                .unwrap()
                .metadata()
                .unwrap()
                .nlink(),
            0
        );
    }
}

#[test]
fn unlinked_nonempty_initialization_payload_is_retained_until_explicitly_empty() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::PayloadOpened {
                reservation
                    .file
                    .as_ref()
                    .unwrap()
                    .write_all(b"retained bytes")?;
                return Err(io::Error::other("controlled initialization failure"));
            }
            Ok(())
        })
        .unwrap_err();
    let failure = error
        .get_mut()
        .unwrap()
        .downcast_mut::<ReservationFailure>()
        .unwrap();
    fs::remove_file(fixture.path().join("reserved").join(PAYLOAD)).unwrap();
    assert_eq!(failure.payload().unwrap().metadata().unwrap().nlink(), 0);
    assert!(failure.cleanup_empty().is_err());
    assert_eq!(failure.payload().unwrap().metadata().unwrap().len(), 14);
    failure.payload().unwrap().set_len(0).unwrap();
    failure.cleanup_empty().unwrap();
    assert!(failure.cleaned);
}

#[test]
fn failed_initialization_removes_proven_empty_reservations() {
    for failure_at in [
        ReservationStep::DirectoryHeld,
        ReservationStep::DirectoryOpened,
        ReservationStep::PayloadOpened,
        ReservationStep::Verified,
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let error = directory
            .stage_with([Ok("reserved".into())], |step, _| {
                if step == failure_at {
                    Err(io::Error::other("injected initialization failure"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "injected initialization failure");
        assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
    }
}

#[test]
fn a_permission_refusal_removes_only_the_exact_empty_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::DirectoryHeld {
                fs::set_permissions(
                    fixture.path().join(&reservation.name),
                    fs::Permissions::from_mode(0o750),
                )?;
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
}

#[test]
fn a_failed_exclusive_payload_open_retains_foreign_bytes_and_recovery_authority() {
    let fixture = tempfile::tempdir().unwrap();
    let chosen = fixture.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let directory = PublishDirectory::open(&chosen).unwrap();
    let error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::DirectoryOpened {
                crate::write(
                    chosen.join(&reservation.name).join(PAYLOAD),
                    b"foreign bytes",
                )?;
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    let retained = error
        .get_ref()
        .unwrap()
        .downcast_ref::<ReservationFailure>()
        .unwrap();
    assert_eq!(retained.stage_directory_name(), "reserved");
    assert_eq!(retained.destination_identity(), directory.identity());
    assert_eq!(
        retained.stage_identity(),
        Some(FileIdentity::of(
            &retained.stage_directory().unwrap().metadata().unwrap()
        ))
    );
    assert!(retained.payload().is_none());
    assert!(retained.payload_identity().is_none());
    let moved = fixture.path().join("moved");
    fs::rename(&chosen, &moved).unwrap();
    assert_eq!(
        FileIdentity::of(&retained.destination().metadata().unwrap()),
        directory.identity()
    );
    assert_eq!(
        fs::read(moved.join("reserved").join(PAYLOAD)).unwrap(),
        b"foreign bytes"
    );
}

#[test]
fn failed_reservation_cleanup_retries_from_held_directory_and_caches_success() {
    let fixture = tempfile::tempdir().unwrap();
    let chosen = fixture.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let directory = PublishDirectory::open(&chosen).unwrap();
    let mut error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::PayloadOpened {
                crate::write(chosen.join(&reservation.name).join("foreign"), b"keep")?;
                return Err(io::Error::other("injected failure after payload creation"));
            }
            Ok(())
        })
        .unwrap_err();
    let retained = error
        .get_mut()
        .unwrap()
        .downcast_mut::<ReservationFailure>()
        .unwrap();
    assert!(
        retained.payload().is_none(),
        "only the verified empty payload was removed"
    );
    assert!(retained.cleanup_empty().is_err());
    assert_eq!(fs::read(chosen.join("reserved/foreign")).unwrap(), b"keep");
    let moved = fixture.path().join("moved");
    fs::rename(&chosen, &moved).unwrap();
    fs::remove_file(moved.join("reserved/foreign")).unwrap();
    retained.cleanup_empty().unwrap();
    assert!(!moved.join("reserved").exists());
    assert_eq!(
        retained.cause.to_string(),
        "injected failure after payload creation"
    );
    // Reusing the old name after successful cleanup does not grant authority.
    fs::create_dir(moved.join("reserved")).unwrap();
    crate::write(moved.join("reserved/foreign"), b"replacement").unwrap();
    retained.cleanup_empty().unwrap();
    assert_eq!(
        fs::read(moved.join("reserved/foreign")).unwrap(),
        b"replacement"
    );
}

#[test]
fn failed_reservation_verification_never_deletes_nonempty_payload_bytes() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::PayloadOpened {
                let mut file = reservation.file.as_ref().unwrap();
                file.write_all(b"retained bytes")?;
            }
            Ok(())
        })
        .unwrap_err();
    let retained = error
        .get_mut()
        .unwrap()
        .downcast_mut::<ReservationFailure>()
        .unwrap();
    assert!(retained.cleanup_empty().is_err());
    let file = retained.payload().unwrap();
    assert_eq!(
        retained.payload_identity(),
        Some(FileIdentity::of(&file.metadata().unwrap()))
    );
    let mut bytes = [0u8; 14];
    file.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"retained bytes");
    assert_eq!(
        fs::read(fixture.path().join("reserved").join(PAYLOAD)).unwrap(),
        b"retained bytes"
    );
}

#[test]
fn a_swapped_empty_reservation_is_retained_instead_of_removing_its_replacement() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::DirectoryHeld {
                fs::rename(
                    fixture.path().join(&reservation.name),
                    fixture.path().join("held"),
                )?;
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(fixture.path().join(&reservation.name))?;
                return Err(io::Error::other("injected failure after replacement"));
            }
            Ok(())
        })
        .unwrap_err();
    let retained = error
        .get_mut()
        .unwrap()
        .downcast_mut::<ReservationFailure>()
        .unwrap();
    assert!(retained.cleanup_empty().is_err());
    assert_eq!(
        retained.stage_identity(),
        Some(FileIdentity::of(
            &fs::metadata(fixture.path().join("held")).unwrap()
        ))
    );
    assert!(fixture.path().join("held").is_dir());
    assert!(fixture.path().join("reserved").is_dir());
    assert_ne!(
        retained.stage_identity(),
        Some(FileIdentity::of(
            &fs::metadata(fixture.path().join("reserved")).unwrap()
        ))
    );
}

#[test]
fn failed_directory_capture_reports_unknown_identity_and_never_removes_an_unverified_entry() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut error = directory
        .stage_with([Ok("reserved".into())], |step, reservation| {
            if step == ReservationStep::Created {
                fs::remove_dir(fixture.path().join(&reservation.name))?;
                crate::write(fixture.path().join(&reservation.name), b"unverified bytes")?;
            }
            Ok(())
        })
        .unwrap_err();
    let retained = error
        .get_mut()
        .unwrap()
        .downcast_mut::<ReservationFailure>()
        .unwrap();
    assert!(retained.cleanup_empty().is_err());
    assert!(retained.stage_identity().is_none());
    assert!(retained.stage_directory().is_none());
    assert_eq!(retained.stage_directory_name(), "reserved");
    assert_eq!(
        fs::read(fixture.path().join("reserved")).unwrap(),
        b"unverified bytes"
    );
}

#[test]
fn nonce_names_use_all_entropy_and_entropy_failure_creates_no_reservation() {
    let mut bytes = io::Cursor::new([0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
    assert_eq!(
        random_stage_name(&mut bytes).unwrap(),
        ".seeddesk-new.000102030405060708090a0b0c0d0e0f"
    );
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut short = io::Cursor::new([0u8; 15]);
    assert_eq!(
        directory
            .stage_with([random_stage_name(&mut short)], |_, _| Ok(()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
}

fn external_payload(parent: &Path) -> (File, File) {
    let private = parent.join("provider-stage");
    fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
    crate::write(private.join(PAYLOAD), b"closed received data").unwrap();
    (
        File::open(&private).unwrap(),
        File::open(private.join(PAYLOAD)).unwrap(),
    )
}

#[test]
fn held_external_publication_moves_the_same_inode_after_both_directories_move() {
    let fixture = tempfile::tempdir().unwrap();
    let chosen = fixture.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let destination = PublishDirectory::open(&chosen).unwrap();
    let (source_directory, file) = external_payload(fixture.path());
    let identity = FileIdentity::of(&file.metadata().unwrap());
    fs::rename(
        fixture.path().join("provider-stage"),
        fixture.path().join("held-stage"),
    )
    .unwrap();
    fs::rename(&chosen, fixture.path().join("held-destination")).unwrap();
    fs::create_dir(&chosen).unwrap();
    let receipt = destination
        .publish_held(&source_directory, PAYLOAD, &file, "saved")
        .unwrap();
    assert_eq!(receipt.file, identity);
    assert_eq!(receipt.directory, destination.identity());
    assert_eq!(receipt.bytes, 20);
    assert_eq!(receipt.target_name, "saved");
    let saved = fixture.path().join("held-destination/saved");
    assert_eq!(FileIdentity::of(&fs::metadata(&saved).unwrap()), identity);
    assert_eq!(fs::read(saved).unwrap(), b"closed received data");
    assert!(!fixture.path().join("held-stage/payload").exists());
    assert!(fs::read_dir(chosen).unwrap().next().is_none());
}

#[test]
fn held_external_publication_refuses_every_existing_destination_without_losing_source() {
    for kind in ["regular", "directory", "symlink", "dangling symlink"] {
        let fixture = tempfile::tempdir().unwrap();
        let destination = PublishDirectory::open(fixture.path()).unwrap();
        let (source_directory, file) = external_payload(fixture.path());
        let target = fixture.path().join("occupied");
        match kind {
            "regular" => crate::write(&target, b"original").unwrap(),
            "directory" => fs::create_dir(&target).unwrap(),
            "symlink" => symlink("provider-stage/payload", &target).unwrap(),
            "dangling symlink" => symlink("missing", &target).unwrap(),
            _ => unreachable!(),
        }
        let before = FileIdentity::of(&fs::symlink_metadata(&target).unwrap());
        assert_eq!(
            destination
                .publish_held(&source_directory, PAYLOAD, &file, "occupied")
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists,
            "{kind}"
        );
        assert_eq!(
            FileIdentity::of(&fs::symlink_metadata(&target).unwrap()),
            before
        );
        assert_eq!(
            fs::read(fixture.path().join("provider-stage/payload")).unwrap(),
            b"closed received data"
        );
        destination
            .publish_held(&source_directory, PAYLOAD, &file, "retry")
            .unwrap();
        assert_eq!(
            fs::read(fixture.path().join("retry")).unwrap(),
            b"closed received data"
        );
    }
}

#[test]
fn held_external_publication_refuses_a_replaced_source_name() {
    let fixture = tempfile::tempdir().unwrap();
    let destination = PublishDirectory::open(fixture.path()).unwrap();
    let (source_directory, file) = external_payload(fixture.path());
    let source = fixture.path().join("provider-stage/payload");
    fs::rename(&source, fixture.path().join("provider-stage/held")).unwrap();
    crate::write(&source, b"replacement").unwrap();
    assert_eq!(
        destination
            .publish_held(&source_directory, PAYLOAD, &file, "saved")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read(source).unwrap(), b"replacement");
    assert_eq!(
        fs::read(fixture.path().join("provider-stage/held")).unwrap(),
        b"closed received data"
    );
    assert!(!fixture.path().join("saved").exists());
}

#[test]
fn held_external_publication_refuses_nonprivate_stages_and_noncomponent_names() {
    let fixture = tempfile::tempdir().unwrap();
    let destination = PublishDirectory::open(fixture.path()).unwrap();
    let (source_directory, file) = external_payload(fixture.path());
    for name in ["", ".", "..", "../elsewhere", "a/b"] {
        assert_eq!(
            destination
                .publish_held(&source_directory, name, &file, "saved")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            destination
                .publish_held(&source_directory, PAYLOAD, &file, name)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    fs::set_permissions(
        fixture.path().join("provider-stage"),
        fs::Permissions::from_mode(0o750),
    )
    .unwrap();
    assert_eq!(
        destination
            .publish_held(&source_directory, PAYLOAD, &file, "saved")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        fs::read(fixture.path().join("provider-stage/payload")).unwrap(),
        b"closed received data"
    );
}

/// Stage as on a drive whose mount shows every new directory with `mode`, the
/// way a FAT or exFAT stick mounted with the usual `dmask=0022` shows 0755.
fn stage_shown_with(
    directory: &PublishDirectory,
    parent: &Path,
    replacement: bool,
    permissions: Permissions,
    mode: u32,
) -> io::Result<NewFile> {
    directory.stage_with_policy(
        [Ok("reserved".into())],
        |step, reservation| {
            if step == ReservationStep::Created {
                fs::set_permissions(
                    parent.join(&reservation.name),
                    fs::Permissions::from_mode(mode),
                )?;
            }
            Ok(())
        },
        replacement,
        Some(permissions),
    )
}

#[test]
fn a_directory_on_this_test_filesystem_keeps_its_permissions() {
    let fixture = tempfile::tempdir().unwrap();
    assert_eq!(
        Permissions::of(fs::File::open(fixture.path()).unwrap()).unwrap(),
        Permissions::Kept
    );
}

#[test]
fn only_a_mount_that_decides_permissions_relaxes_owner_only_to_no_other_writer() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("made");
    fs::create_dir(&directory).unwrap();
    let observe = |mode: u32| {
        fs::set_permissions(&directory, fs::Permissions::from_mode(mode)).unwrap();
        fs::metadata(&directory).unwrap()
    };
    for (mode, kept, set_by_mount) in [
        (0o700, Some(true), Some(true)),
        (0o500, Some(true), Some(true)),
        (0o755, Some(false), Some(true)),
        (0o711, Some(false), Some(true)),
        (0o775, Some(false), None),
        (0o777, Some(false), None),
        (0o1755, Some(false), Some(false)),
        (0o2755, Some(false), Some(false)),
    ] {
        let metadata = observe(mode);
        let answer = |permissions: Permissions| match permissions.private(&metadata) {
            Ok(private) => Some(private),
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert!(error.to_string().contains("every account"), "{error}");
                None
            }
        };
        assert_eq!(answer(Permissions::Kept), kept, "{mode:o} kept");
        assert_eq!(
            answer(Permissions::SetByMount),
            set_by_mount,
            "{mode:o} set by mount"
        );
    }
    let file = fixture.path().join("file");
    crate::write(&file, b"").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let file = fs::metadata(&file).unwrap();
    assert!(!Permissions::Kept.private(&file).unwrap());
    assert!(!Permissions::SetByMount.private(&file).unwrap());
}

#[test]
fn a_stage_shown_with_the_mounts_permissions_publishes_new_and_replacing_files() {
    for replacement in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        crate::write(fixture.path().join("saved"), b"old bytes").unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let mut stage = stage_shown_with(
            &directory,
            fixture.path(),
            replacement,
            Permissions::SetByMount,
            0o755,
        )
        .unwrap();
        stage.write_all(b"saved on the stick").unwrap();
        let target = if replacement { "saved" } else { "new" };
        let receipt = if replacement {
            stage.publish_replacing(OsStr::new(target)).unwrap()
        } else {
            stage.publish(target).unwrap()
        };
        assert_eq!(receipt.bytes, 18);
        assert_eq!(
            fs::read(fixture.path().join(target)).unwrap(),
            b"saved on the stick"
        );
        stage.discard().unwrap();
        let mut left: Vec<_> = fs::read_dir(fixture.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        let expected: &[&str] = if replacement {
            &["saved"]
        } else {
            &["new", "saved"]
        };
        assert_eq!(left, expected);
    }
}

#[test]
fn the_same_shown_permissions_are_refused_where_the_filesystem_keeps_them() {
    for replacement in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let error = stage_shown_with(
            &directory,
            fixture.path(),
            replacement,
            Permissions::Kept,
            0o755,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            error.to_string(),
            "the private stage's identity or protection changed"
        );
        assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
    }
}

#[test]
fn a_mount_letting_every_account_write_is_refused_in_plain_words_without_a_leftover() {
    for mode in [0o775, 0o777] {
        let fixture = tempfile::tempdir().unwrap();
        let directory = PublishDirectory::open(fixture.path()).unwrap();
        let error = stage_shown_with(
            &directory,
            fixture.path(),
            true,
            Permissions::SetByMount,
            mode,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            error.to_string(),
            "this drive lets every account on this computer change its files, \
             so nothing is written here where another account could swap it"
        );
        assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
    }
}

#[test]
fn a_stage_taken_as_written_by_nobody_else_refuses_publication_once_others_may_write() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = PublishDirectory::open(fixture.path()).unwrap();
    let mut stage = stage_shown_with(
        &directory,
        fixture.path(),
        false,
        Permissions::SetByMount,
        0o755,
    )
    .unwrap();
    stage.write_all(b"kept").unwrap();
    let root = stage_path(fixture.path(), &stage);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(
        stage.publish("saved").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read(root.join(PAYLOAD)).unwrap(), b"kept");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    stage.publish("saved").unwrap();
    stage.discard().unwrap();
    assert_eq!(fs::read(fixture.path().join("saved")).unwrap(), b"kept");
}

//! Injected native backends exercise the actual staging/copy/publication path.
use super::*;
use crate::gvfs::{local_pull as pull, staging};
use std::{
    cell::{Cell, RefCell},
    ffi::CStr,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

fn root(directory: &tempfile::TempDir) -> staging::Root {
    // Disk facts are injected separately; do not depend on whether the sealed
    // test runner's own temporary storage is backed by disk or RAM.
    staging::test_root(File::open(directory.path()).unwrap())
}
fn write_new(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}
fn native_path(path: &CStr) -> &Path {
    Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()))
}
fn native_error() -> Failure {
    Failure {
        kind: FailureKind::Permission,
        message: "Source or destination access denied.".into(),
        native: Some(NativeFailure {
            domain: "g-io-error-quark".into(),
            code: 14,
        }),
    }
}
fn start_import() -> (Shared, Import, Arc<runtime::Sink>, tempfile::TempDir) {
    let service = shared();
    let mount = mounted(&service);
    let directory = tempfile::tempdir().unwrap();
    let import = start_import_at(
        &service,
        &mount,
        "store/object",
        &directory,
        directory.path().join("import.bin"),
    );
    let sink = Arc::clone(service.lock().unwrap().sinks.get(&import.handle).unwrap());
    (service, import, sink, directory)
}
fn progress(service: &Shared, import: &Import, sink: &File, bytes: u64, total: Option<u64>) {
    assert_eq!(sink.metadata().unwrap().len(), bytes);
    inject(
        service,
        Event::Progress {
            handle: import.handle.clone(),
            bytes,
            total,
        },
    );
}
fn finish(service: &Shared, import: &Import, outcome: pull::Outcome) {
    inject(
        service,
        pulled(
            &import.handle,
            outcome.bytes,
            outcome.total,
            outcome.failure,
        ),
    );
}

#[test]
fn native_pull_uses_an_absent_private_leaf_and_publishes_only_the_original_sink() {
    let (service, import, sink, _destination) = start_import();
    let scratch = tempfile::tempdir().unwrap();
    let root = root(&scratch);
    let payload = vec![42; pull::COPY_BUFFER * 2 + 31];
    let original = sink.file.metadata().unwrap().ino();
    let retained = import.partial.with_extension("retained");
    let outcome = pull::pull(
        &root,
        &sink.file,
        Some(payload.len() as u64),
        |path| {
            assert_eq!(pull::COPY_FLAGS, 0);
            let path = native_path(path);
            assert!(path.starts_with(format!("/proc/{}/fd", std::process::id())));
            assert_eq!(path.file_name().unwrap(), "object");
            assert!(
                !path.exists(),
                "MTP must not enter its delete-existing branch"
            );
            fs::rename(&import.partial, &retained).unwrap();
            write_new(&import.partial, b"replacement");
            write_new(path, &payload); // models MTP/gphoto no-overwrite whole-object pull
            assert_eq!(sink.file.metadata().unwrap().len(), 0);
            assert_eq!(service.lock().unwrap().imports[&import.handle].bytes, 0);
            pull::NativeOutcome {
                total: Some(payload.len() as u64),
                failure: None,
            }
        },
        || false,
        |bytes, total| progress(&service, &import, &sink.file, bytes, total),
    );
    assert!(outcome.failure.is_none());
    assert_eq!(outcome.bytes, payload.len() as u64);
    finish(&service, &import, outcome);
    assert_eq!(fs::metadata(&import.destination).unwrap().ino(), original);
    assert_eq!(fs::read(&import.destination).unwrap(), payload);
    assert_eq!(fs::read(&import.partial).unwrap(), b"replacement");
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn staged_progress_never_becomes_retained_bytes_before_or_during_cancelled_copy() {
    for cancel_during_copy in [false, true] {
        let (service, import, sink, _directory) = start_import();
        let scratch = tempfile::tempdir().unwrap();
        let root = root(&scratch);
        let cancelled = Cell::new(false);
        let payload = vec![19; pull::COPY_BUFFER * 2];
        let outcome = pull::pull(
            &root,
            &sink.file,
            Some(payload.len() as u64),
            |path| {
                write_new(native_path(path), &payload);
                assert_eq!(
                    native::stage_progress_for_test(payload.len() as i64, payload.len() as i64),
                    Some(payload.len() as u64)
                );
                assert_eq!(service.lock().unwrap().imports[&import.handle].bytes, 0);
                assert_eq!(sink.file.metadata().unwrap().len(), 0);
                if !cancel_during_copy {
                    cancelled.set(true);
                }
                pull::NativeOutcome {
                    total: Some(payload.len() as u64),
                    failure: None,
                }
            },
            || cancelled.get(),
            |bytes, total| {
                progress(&service, &import, &sink.file, bytes, total);
                cancelled.set(true);
            },
        );
        let copied = if cancel_during_copy {
            pull::COPY_BUFFER as u64
        } else {
            0
        };
        assert_eq!(outcome.bytes, copied);
        assert_eq!(
            outcome.failure.as_ref().unwrap().kind,
            FailureKind::Cancelled
        );
        finish(&service, &import, outcome);
        assert_eq!(
            service.lock().unwrap().imports[&import.handle].bytes,
            copied
        );
        assert_eq!(fs::metadata(&import.partial).unwrap().len(), copied);
        assert!(!import.destination.exists());
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }
}

#[test]
fn native_errors_survive_failed_salvage_and_salvage_never_chases_stage_growth() {
    for readonly in [false, true] {
        let scratch = tempfile::tempdir().unwrap();
        let root = root(&scratch);
        let local = tempfile::NamedTempFile::new().unwrap();
        let sink = if readonly {
            File::open(local.path()).unwrap()
        } else {
            local.reopen().unwrap()
        };
        let outcome = pull::pull(
            &root,
            &sink,
            Some(20),
            |path| {
                write_new(native_path(path), b"partial");
                native::stage_progress_for_test(20, 20);
                pull::NativeOutcome {
                    total: Some(20),
                    failure: Some(native_error()),
                }
            },
            || false,
            |_, _| {},
        );
        assert_eq!(outcome.failure, Some(native_error()));
        assert_eq!(outcome.bytes, if readonly { 0 } else { 7 });
        assert_eq!(sink.metadata().unwrap().len(), outcome.bytes);
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = root(&scratch);
    let sink = tempfile::tempfile().unwrap();
    let staged = RefCell::new(PathBuf::new());
    let payload = vec![5; pull::COPY_BUFFER * 2];
    let outcome = pull::pull(
        &root,
        &sink,
        None,
        |path| {
            *staged.borrow_mut() = native_path(path).to_owned();
            write_new(&staged.borrow(), &payload);
            pull::NativeOutcome {
                total: None,
                failure: None,
            }
        },
        || false,
        |bytes, _| {
            if bytes == pull::COPY_BUFFER as u64 {
                OpenOptions::new()
                    .append(true)
                    .open(&*staged.borrow())
                    .unwrap()
                    .write_all(b"later bytes")
                    .unwrap();
            }
        },
    );
    assert_eq!(outcome.bytes, payload.len() as u64);
    assert_eq!(sink.metadata().unwrap().len(), payload.len() as u64);
    assert_eq!(outcome.failure.unwrap().kind, FailureKind::Io);
}

#[test]
fn staging_rejects_existing_leaves_types_links_and_oversize_before_sink_writes() {
    for kind in ["symlink", "directory", "fifo", "hardlink", "oversize"] {
        let scratch = tempfile::tempdir().unwrap();
        let root = root(&scratch);
        let sink = tempfile::tempfile().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let outcome = pull::pull(
            &root,
            &sink,
            Some(1),
            |path| {
                let path = native_path(path);
                match kind {
                    "symlink" => std::os::unix::fs::symlink(outside.path(), path).unwrap(),
                    "directory" => fs::create_dir(path).unwrap(),
                    "fifo" => {
                        // SAFETY: path is this live private stage leaf.
                        assert_eq!(
                            unsafe {
                                libc::mkfifo(
                                    std::ffi::CString::new(path.as_os_str().as_bytes())
                                        .unwrap()
                                        .as_ptr(),
                                    0o600,
                                )
                            },
                            0
                        );
                    }
                    "hardlink" => fs::hard_link(outside.path(), path).unwrap(),
                    _ => write_new(path, b"too large"),
                }
                pull::NativeOutcome {
                    total: Some(1),
                    failure: None,
                }
            },
            || false,
            |_, _| panic!("invalid stage must never advance progress"),
        );
        assert!(outcome.failure.is_some());
        assert_eq!(outcome.bytes, 0);
        assert_eq!(sink.metadata().unwrap().len(), 0);
        assert_eq!(fs::metadata(outside.path()).unwrap().len(), 0);
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = root(&scratch);
    let mut stage = root.stage().unwrap();
    let destination = stage.destination().unwrap();
    write_new(native_path(&destination), b"ours");
    let retained_path = fs::canonicalize(native_path(&destination)).unwrap();
    assert!(
        stage.destination().is_err(),
        "existing stage is never overwritten"
    );
    let sink = tempfile::tempfile().unwrap();
    let original = stage.open(&sink).unwrap();
    let saved = native_path(&destination).with_file_name("held");
    fs::rename(native_path(&destination), &saved).unwrap();
    write_new(native_path(&destination), b"replacement");
    drop(stage);
    assert_eq!(fs::read(&retained_path).unwrap(), b"replacement");
    assert_eq!(original.metadata().unwrap().len(), 4);
}

#[test]
fn staging_root_requires_owned_private_writable_disk_and_keeps_local_errno() {
    for kind in [61267, 1481003842, 2435016766, 4076150800, 801189825] {
        assert!(staging::disk_type(kind, false).is_ok());
        assert_eq!(
            staging::disk_type(kind, true).unwrap_err().kind,
            FailureKind::Unsupported
        );
    }
    for kind in [
        16914836, 2240043254, 1702057286, 26985, 4283649346, 4266872130, 2035054128,
    ] {
        assert_eq!(
            staging::disk_type(kind, false).unwrap_err().kind,
            FailureKind::Unsupported
        );
    }
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(directory.path()).unwrap();
    assert!(staging::private_directory(&file).is_ok());
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        staging::private_directory(&file).unwrap_err().kind,
        FailureKind::Permission
    );
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let failed = staging::SupervisorRoot::create_in(File::open(directory.path()).unwrap(), |_| {
        staging::disk_type(16914836, false)
    });
    assert!(matches!(
        failed,
        Err(Failure {
            kind: FailureKind::Unsupported,
            ..
        })
    ));
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    let failed = staging::SupervisorRoot::test_open_failure(File::open(directory.path()).unwrap());
    let Err(error) = failed else {
        panic!("injected root open must fail");
    };
    assert_eq!(error.native.unwrap().code, libc::EMFILE);
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        0,
        "mkdir before failed open must be retired"
    );
    let denied = staging::local_error(std::io::Error::from_raw_os_error(libc::EACCES));
    assert_eq!(denied.kind, FailureKind::Permission);
    assert_eq!(
        denied.native.unwrap(),
        NativeFailure {
            domain: "posix-errno".into(),
            code: libc::EACCES
        }
    );
    let (service, import, sink, _directory) = start_import();
    finish(
        &service,
        &import,
        pull::Outcome {
            bytes: 0,
            total: None,
            failure: Some(staging::local_error(std::io::Error::from_raw_os_error(
                libc::EACCES,
            ))),
        },
    );
    assert_eq!(service.lock().unwrap().readiness, Readiness::Ready);
    assert!(matches!(
        service.lock().unwrap().discovery,
        Completeness::Complete
    ));
    assert_eq!(sink.file.metadata().unwrap().len(), 0);
    assert_eq!(service.lock().unwrap().imports[&import.handle].bytes, 0);
    assert!(!import.destination.exists());
}

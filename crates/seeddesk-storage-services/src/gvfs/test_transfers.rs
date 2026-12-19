//! Native pull and held local output tests share the injected host above.
use super::*;

#[test]
fn import_uses_directory_capability_and_keeps_partial_on_cancel() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("imported.bin");
    assert_eq!(
        dispatch_failure(
            &s,
            Request::Import {
                object: object(&h, "store/file.bin"),
                destination: destination.clone()
            },
            None
        ),
        FailureKind::Permission
    );
    let import = start_import_at(&s, &h, "store/file.bin", &dir, destination);
    assert_eq!(
        dispatch_failure(&s, Request::Unmount { mount: h }, None),
        FailureKind::Busy
    );
    let reply = requests::dispatch(
        &s,
        Request::CancelImport {
            import: import.handle.clone(),
        },
        None,
    );
    assert!(matches!(
        reply.import.unwrap().state,
        ImportState::Cancelling
    ));
    s.lock()
        .unwrap()
        .event(pulled(&import.handle, 0, Some(9), None));
    assert!(matches!(
        s.lock().unwrap().snapshot().imports[0].state,
        ImportState::Cancelled
    ));
    assert!(import.partial.exists());
    assert!(!import.destination.exists());
}

#[test]
fn native_success_still_requires_local_size_durability_and_no_overwrite() {
    use std::io::Write;
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("imported.bin");
    let import = start_import_at(&s, &h, "file", &dir, destination.clone());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&import.partial)
        .unwrap()
        .write_all(b"object")
        .unwrap();
    s.lock()
        .unwrap()
        .event(pulled(&import.handle, 6, Some(9), None));
    assert!(matches!(
        s.lock().unwrap().snapshot().imports[0].state,
        ImportState::Failed { .. }
    ));
    assert!(!destination.exists());
    assert!(import.partial.exists());
    let service = s.lock().unwrap();
    let sink = service.sinks.get(&import.handle).unwrap();
    runtime::finish_sink(&import, sink, 6, Some(6)).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"object");
    assert!(!import.partial.exists());
}

#[test]
fn directory_fd_is_authority_and_existing_destination_is_preserved() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let import = start_import_at(
        &s,
        &h,
        "file",
        &dir,
        PathBuf::from("/unshared/app-private/destination.bin"),
    );
    write_sink(&s, &import.handle, b"native-data");
    inject(&s, pulled(&import.handle, 11, Some(11), None));
    let completed = s.lock().unwrap().snapshot().imports[0].clone();
    assert!(completed.published);
    assert!(matches!(completed.state, ImportState::Complete));
    assert_eq!(
        std::fs::read(dir.path().join("destination.bin")).unwrap(),
        b"native-data"
    );
    let import = start_import_at(&s, &h, "file", &dir, dir.path().join("destination.bin"));
    write_sink(&s, &import.handle, b"changed");
    inject(&s, pulled(&import.handle, 7, Some(7), None));
    assert!(
        !s.lock()
            .unwrap()
            .snapshot()
            .imports
            .iter()
            .find(|i| i.handle == import.handle)
            .unwrap()
            .published
    );
    assert_eq!(
        std::fs::read(dir.path().join("destination.bin")).unwrap(),
        b"native-data"
    );
    assert!(import.partial.exists());
}

#[test]
fn completion_effects_release_the_model_and_busy_imports_fence_disconnect() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let import = start_import_at(&s, &h, "file", &dir, dir.path().join("file"));
    write_sink(&s, &import.handle, b"data");
    let effects = s
        .lock()
        .unwrap()
        .event(pulled(&import.handle, 4, Some(4), None));
    assert!(matches!(
        s.lock().unwrap().snapshot().imports[0].state,
        ImportState::Finishing
    ));
    assert_eq!(
        dispatch_failure(
            &s,
            Request::CancelImport {
                import: import.handle.clone()
            },
            None
        ),
        FailureKind::Busy
    );
    assert_eq!(
        dispatch_failure(&s, Request::Unmount { mount: h }, None),
        FailureKind::Busy
    );
    for effect in effects {
        if let Effect::Finish {
            handle,
            import,
            sink,
        } = effect
        {
            let host = Arc::clone(&s.lock().unwrap().host);
            let failure = host
                .finish_import(&import, &sink, import.bytes, import.total)
                .err();
            inject(
                &s,
                Event::ImportFinished {
                    handle,
                    failure,
                    published: sink.published.load(std::sync::atomic::Ordering::Acquire),
                },
            );
        } else {
            panic!("unexpected effect");
        }
    }
    assert!(matches!(
        s.lock().unwrap().snapshot().imports[0].state,
        ImportState::Complete
    ));
    let invalid = std::fs::File::open("/dev/null").unwrap().into();
    assert_eq!(
        dispatch_failure(&s, Request::Snapshot, Some(invalid)),
        FailureKind::Unsupported
    );
}

#[test]
fn terminal_import_history_evicts_without_releasing_active_ownership() {
    let s = shared();
    let mount = mounted(&s);
    let mut model = s.lock().unwrap();
    let mut handles = Vec::new();
    for n in 0..MAX_IMPORTS {
        let handle = model.identity();
        handles.push(handle.clone());
        model.imports.insert(
            handle.clone(),
            Import {
                handle,
                source: object(&mount, "file"),
                destination: "/local/old".into(),
                partial: "/local/partial".into(),
                bytes: 0,
                total: None,
                state: if n < 4 {
                    ImportState::Running
                } else {
                    ImportState::Complete
                },
                published: n >= 4,
            },
        );
    }
    drop(model);
    let dir = tempfile::tempdir().unwrap();
    let request = Request::Import {
        object: object(&mount, "file"),
        destination: dir.path().join("next"),
    };
    assert_eq!(
        dispatch_failure(
            &s,
            request.clone(),
            Some(std::fs::File::open(dir.path()).unwrap().into())
        ),
        FailureKind::Limit
    );
    assert_eq!(s.lock().unwrap().imports.len(), MAX_IMPORTS);
    s.lock()
        .unwrap()
        .imports
        .get_mut(&handles[0])
        .unwrap()
        .state = ImportState::Complete;
    let next = requests::dispatch(
        &s,
        request,
        Some(std::fs::File::open(dir.path()).unwrap().into()),
    )
    .import
    .unwrap();
    let model = s.lock().unwrap();
    assert_eq!(model.imports.len(), MAX_IMPORTS);
    assert!(!model.imports.contains_key(&handles[0]));
    assert!(model.imports.contains_key(&next.handle));
    for h in handles.iter().take(4).skip(1) {
        assert!(model.imports.contains_key(h));
    }
}

#[test]
fn publication_keeps_replaced_partial_and_finishes_after_native_loss() {
    let s = shared();
    let mount = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("held");
    let import = start_import_at(&s, &mount, "file", &dir, destination.clone());
    let sink = Arc::clone(s.lock().unwrap().sinks.get(&import.handle).unwrap());
    write_sink(&s, &import.handle, b"held-output");
    std::fs::rename(&import.partial, dir.path().join("renamed-partial")).unwrap();
    seeddesk_atomic_file::write(&import.partial, b"replacement").unwrap();
    let effects = s
        .lock()
        .unwrap()
        .event(pulled(&import.handle, 11, Some(11), None));
    inject(
        &s,
        Event::Failed(Failure::new(
            FailureKind::Disconnected,
            "native owner ended",
        )),
    );
    assert!(matches!(
        s.lock().unwrap().snapshot().imports[0].state,
        ImportState::Finishing
    ));
    assert_eq!(effects.len(), 1);
    runtime::finish_sink(&import, &sink, 11, Some(11)).unwrap();
    inject(
        &s,
        Event::ImportFinished {
            handle: import.handle,
            published: true,
            failure: None,
        },
    );
    let receipt = s.lock().unwrap().snapshot().imports[0].clone();
    assert!(receipt.published && matches!(receipt.state, ImportState::Complete));
    assert_eq!(std::fs::read(destination).unwrap(), b"held-output");
    assert_eq!(std::fs::read(import.partial).unwrap(), b"replacement");
}

/// What FAT and exFAT answer a hard link: they have none.
fn no_hard_links(_: &runtime::Sink) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::EPERM))
}

#[test]
fn without_hard_links_the_held_partial_takes_its_name_by_a_no_replace_rename() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("photo.jpg");
    let import = start_import_at(&s, &h, "file", &dir, destination.clone());
    write_sink(&s, &import.handle, b"from the camera");
    let sink = Arc::clone(s.lock().unwrap().sinks.get(&import.handle).unwrap());
    runtime::finish_sink_with(&import, &sink, 15, Some(15), no_hard_links).unwrap();
    assert!(sink.published.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(std::fs::read(&destination).unwrap(), b"from the camera");
    assert!(!import.partial.exists());
}

#[test]
fn without_hard_links_an_existing_destination_is_kept_with_the_partial() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("photo.jpg");
    let import = start_import_at(&s, &h, "file", &dir, destination.clone());
    write_sink(&s, &import.handle, b"new");
    seeddesk_atomic_file::write(&destination, b"already here").unwrap();
    let sink = Arc::clone(s.lock().unwrap().sinks.get(&import.handle).unwrap());
    let failure = runtime::finish_sink_with(&import, &sink, 3, Some(3), no_hard_links).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Io);
    assert!(!sink.published.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(std::fs::read(&destination).unwrap(), b"already here");
    assert_eq!(std::fs::read(&import.partial).unwrap(), b"new");
}

#[test]
fn without_hard_links_a_replaced_partial_name_is_never_published() {
    let s = shared();
    let h = mounted(&s);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("photo.jpg");
    let import = start_import_at(&s, &h, "file", &dir, destination.clone());
    write_sink(&s, &import.handle, b"held-output");
    std::fs::rename(&import.partial, dir.path().join("renamed-partial")).unwrap();
    seeddesk_atomic_file::write(&import.partial, b"replacement").unwrap();
    let sink = Arc::clone(s.lock().unwrap().sinks.get(&import.handle).unwrap());
    let failure =
        runtime::finish_sink_with(&import, &sink, 11, Some(11), no_hard_links).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Io);
    assert!(
        failure.message.contains("renamed or replaced"),
        "{}",
        failure.message
    );
    assert!(!destination.exists());
    assert_eq!(std::fs::read(&import.partial).unwrap(), b"replacement");
    assert_eq!(
        std::fs::read(dir.path().join("renamed-partial")).unwrap(),
        b"held-output"
    );
}

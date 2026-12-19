use super::*;
use crate::trash::{ErrorCode, LocationObservation};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{symlink, DirBuilderExt};

fn anchored(file: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    // descriptor-path: in-process the tests reach their own held fixtures through it
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
fn write_new(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}
struct Fixture {
    _root: tempfile::TempDir,
    source: PathBuf,
    context: Context,
    store: Store,
}
impl Fixture {
    fn new(name: &OsStr) -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join(name);
        write_new(&source, b"original").unwrap();
        let context = Context::new(
            root.path().join("data"),
            rustix::process::geteuid().as_raw(),
            "2026-10-15T10:00:00".into(),
        )
        .unwrap();
        let store = Store::home(&context);
        Self {
            _root: root,
            source,
            context,
            store,
        }
    }
    fn pin(&self) -> Source {
        let parent = File::open(self.source.parent().unwrap()).unwrap();
        let file: File = openat(
            &parent,
            self.source.file_name().unwrap(),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
        .into();
        let identity = FileIdentity::read_fd(&file).unwrap();
        Source::new(
            HeldLocation::new(
                parent,
                self.source.file_name().unwrap().to_owned(),
                self.source.clone(),
            )
            .unwrap(),
            file,
            identity,
        )
        .unwrap()
    }
    fn run(&self, observer: &mut dyn TransferObserver, hooks: &mut dyn Hooks) -> Outcome {
        put_with_hooks(
            self.pin(),
            &self.context,
            std::slice::from_ref(&self.store),
            &mut native_dirs,
            observer,
            Admission::Native,
            hooks,
        )
    }
}
fn native_dirs(path: &Path, parent: Option<&File>, create: bool) -> Result<Option<File>, Error> {
    let physical = parent
        .map(|p| anchored(p).join(path.file_name().unwrap()))
        .unwrap_or_else(|| path.to_owned());
    if create {
        if parent.is_none() {
            fs::create_dir_all(path.parent().unwrap())
                .map_err(|e| Error::io(Operation::OpenParent, e))?;
        }
        match fs::DirBuilder::new().mode(0o700).create(&physical) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(Error::io(Operation::OpenParent, e)),
        }
    }
    match rustix::fs::open(
        &physical,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => Ok(Some(file.into())),
        Err(e) if e == rustix::io::Errno::NOENT => Ok(None),
        Err(e) => Err(Error::io(Operation::OpenParent, e)),
    }
}
#[derive(Default)]
struct Observer {
    ready_error: bool,
    moved_error: bool,
    phases: Vec<&'static str>,
}
impl TransferObserver for Observer {
    fn check(&mut self, phase: TransferPhase<'_>) -> Result<(), Error> {
        match phase {
            TransferPhase::Ready(_) => {
                self.phases.push("ready");
                if self.ready_error {
                    return Err(Error::PayloadChanged);
                }
            }
            TransferPhase::Moved(_) => {
                self.phases.push("moved");
                if self.moved_error {
                    return Err(Error::PayloadChanged);
                }
            }
            TransferPhase::Restoring(_) => self.phases.push("restoring"),
            TransferPhase::Restored => self.phases.push("restored"),
        }
        Ok(())
    }
}
struct Hook<F>(F);
impl<F: FnMut(Checkpoint, &HeldLocation, &HeldLocation) -> Result<(), Error>> Hooks for Hook<F> {
    fn check(
        &mut self,
        point: Checkpoint,
        source: &HeldLocation,
        payload: &HeldLocation,
    ) -> Result<(), Error> {
        self.0(point, source, payload)
    }
}
fn observed(receipt: &Receipt) -> &ObservedPayload {
    let PayloadEvidence::Observed(value) = &receipt.payload_evidence else {
        panic!("no actual payload")
    };
    value
}
fn named(location: &HeldLocation) -> PathBuf {
    let LocationObservation::Named(path) = location.observe_with(Admission::Native).unwrap() else {
        panic!("detached")
    };
    path
}

#[test]
fn raw_names_and_metadata_round_trip_through_the_shared_writer() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::from_bytes(b"raw-\xff %\n"));
    let mut observer = Observer::default();
    let Outcome::Moved { receipt, warnings } = fixture.run(&mut observer, &mut NoHooks) else {
        panic!("did not move")
    };
    assert!(warnings.is_empty());
    assert!(!fixture.source.exists());
    assert_eq!(fs::read(named(&receipt.payload)).unwrap(), b"original");
    assert_eq!(
        fs::read(named(&receipt.metadata)).unwrap(),
        receipt.metadata_bytes
    );
    let info = metadata::parse(&receipt.metadata_bytes).unwrap();
    assert_eq!(info.path, fixture.source);
    assert_eq!(info.deletion_date, b"2026-10-15T10:00:00");
    assert_eq!(observed(&receipt).identity(), receipt.source_identity);
    assert_eq!(observer.phases, ["ready", "moved"]);
}

#[test]
fn native_directories_links_and_hardlinks_keep_their_admission() {
    seeddesk_test_seal::seal_test!();
    for kind in ["directory", "link", "hardlink"] {
        let fixture = Fixture::new(OsStr::new(kind));
        if kind == "directory" {
            fs::remove_file(&fixture.source).unwrap();
            fs::create_dir(&fixture.source).unwrap();
            write_new(fixture.source.join("child"), b"child").unwrap();
        }
        if kind == "link" {
            fs::remove_file(&fixture.source).unwrap();
            symlink("missing-target", &fixture.source).unwrap();
        }
        if kind == "hardlink" {
            fs::hard_link(&fixture.source, fixture.source.with_extension("alias")).unwrap();
        }
        let Outcome::Moved { receipt, .. } = fixture.run(&mut Observer::default(), &mut NoHooks)
        else {
            panic!("native kind refused: {kind}")
        };
        let path = named(&receipt.payload);
        match kind {
            "directory" => assert_eq!(fs::read(path.join("child")).unwrap(), b"child"),
            "link" => assert_eq!(fs::read_link(path).unwrap(), Path::new("missing-target")),
            _ => assert_eq!(fs::metadata(path).unwrap().nlink(), 2),
        }
    }
}

#[test]
fn metadata_and_permission_failures_never_rename_or_fall_back() {
    seeddesk_test_seal::seal_test!();
    for (point, errno) in [
        (Checkpoint::Reserve, libc::EACCES),
        (Checkpoint::Write, libc::ENOSPC),
        (Checkpoint::SyncMetadata, libc::EIO),
        (Checkpoint::BeforeRename, libc::EXDEV),
        (Checkpoint::BeforeRename, libc::EOPNOTSUPP),
    ] {
        let fixture = Fixture::new(OsStr::new("source"));
        let mut hook = Hook(move |at: Checkpoint, _: &HeldLocation, _: &HeldLocation| {
            if at == point {
                Err(Error::io(
                    Operation::WriteMetadata,
                    io::Error::from_raw_os_error(errno),
                ))
            } else {
                Ok(())
            }
        });
        let outcome = fixture.run(&mut Observer::default(), &mut hook);
        assert!(matches!(outcome, Outcome::NotMoved { .. }), "{outcome:?}");
        assert!(!outcome.renamed());
        assert_eq!(fs::read(&fixture.source).unwrap(), b"original");
        if fixture.store.root.join("files").exists() {
            assert_eq!(
                fs::read_dir(fixture.store.root.join("files"))
                    .unwrap()
                    .count(),
                0
            );
        }
    }
}

#[test]
fn timestamp_preserving_source_replacement_is_refused_before_rename() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let source = fixture.pin();
    let saved = fixture.source.with_extension("saved");
    let replacement = fixture.source.with_extension("replacement");
    write_new(&replacement, b"original").unwrap();
    let old = fs::metadata(&fixture.source).unwrap();
    File::open(&replacement)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old.modified().unwrap()))
        .unwrap();
    fs::rename(&fixture.source, &saved).unwrap();
    fs::rename(&replacement, &fixture.source).unwrap();
    let outcome = put_from(
        source,
        &fixture.context,
        std::slice::from_ref(&fixture.store),
        &mut native_dirs,
        &mut Observer::default(),
        Admission::Native,
    );
    assert!(matches!(outcome, Outcome::NotMoved { .. }));
    assert!(fixture.source.exists());
    assert!(saved.exists());
}

#[test]
fn a_source_replaced_in_the_linux_rename_gap_restores_the_observed_inode() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let saved = fixture.source.with_extension("saved");
    let mut hook = Hook(|point, source: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::BeforeRename {
            fs::rename(named(source), &saved).unwrap();
            write_new(named(source), b"replacement").unwrap();
        }
        Ok(())
    });
    let Outcome::Restored { receipt, error, .. } = fixture.run(&mut Observer::default(), &mut hook)
    else {
        panic!("expected checked restoration")
    };
    assert_eq!(error.code(), ErrorCode::PayloadChanged);
    assert_ne!(observed(&receipt).identity(), receipt.source_identity);
    assert_eq!(fs::read(&fixture.source).unwrap(), b"replacement");
    assert_eq!(fs::read(saved).unwrap(), b"original");
    observed(&receipt)
        .verify_at_with(
            &receipt.source,
            &MountTable::read_current().unwrap(),
            Admission::Native,
        )
        .unwrap();
}

#[test]
fn restoration_collision_retains_payload_and_metadata_with_actual_identity() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let mut hook = Hook(|point, source: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::AfterRename {
            write_new(named(source), b"collision").unwrap();
        }
        Ok(())
    });
    let Outcome::RecoveryRequired { receipt, .. } = fixture.run(
        &mut Observer {
            moved_error: true,
            ..Observer::default()
        },
        &mut hook,
    ) else {
        panic!("lost committed recovery")
    };
    assert_eq!(fs::read(named(&receipt.source)).unwrap(), b"collision");
    assert_eq!(fs::read(named(&receipt.payload)).unwrap(), b"original");
    assert_eq!(
        fs::read(named(&receipt.metadata)).unwrap(),
        receipt.metadata_bytes
    );
    assert_eq!(observed(&receipt).identity(), receipt.source_identity);
}

#[test]
fn replacement_after_observation_never_restores_the_new_payload_by_mistake() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let saved = fixture.source.with_extension("actual");
    let mut hook = Hook(|point, _: &HeldLocation, payload: &HeldLocation| {
        if point == Checkpoint::AfterRename {
            fs::rename(named(payload), &saved).unwrap();
            write_new(named(payload), b"foreign").unwrap();
        }
        Ok(())
    });
    let Outcome::RecoveryRequired { receipt, .. } =
        fixture.run(&mut Observer::default(), &mut hook)
    else {
        panic!("expected retained pin")
    };
    assert!(!fixture.source.exists());
    assert_eq!(fs::read(saved).unwrap(), b"original");
    assert_eq!(fs::read(named(&receipt.payload)).unwrap(), b"foreign");
    assert!(named(&receipt.metadata).exists());
    assert_eq!(observed(&receipt).identity(), receipt.source_identity);
}

#[test]
fn destination_parent_rename_keeps_the_reachable_recovery_path() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let renamed = fixture.context.data_home().join("renamed-Trash");
    let mut hook = Hook(|point, source: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::AfterRename {
            fs::rename(&fixture.store.root, &renamed).unwrap();
            write_new(named(source), b"collision").unwrap();
        }
        Ok(())
    });
    let Outcome::RecoveryRequired { receipt, .. } =
        fixture.run(&mut Observer::default(), &mut hook)
    else {
        panic!("expected recovery after renamed parent")
    };
    assert_eq!(named(&receipt.payload), renamed.join("files/source"));
    assert_eq!(
        named(&receipt.metadata),
        renamed.join("info/source.trashinfo")
    );
    assert_eq!(fs::read(named(&receipt.payload)).unwrap(), b"original");
}

#[test]
fn post_publication_flush_failure_is_a_moved_warning() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let mut hook = Hook(|point: Checkpoint, _: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::SyncDirectories {
            Err(Error::io(
                Operation::SyncDirectories,
                io::Error::from_raw_os_error(libc::EIO),
            ))
        } else {
            Ok(())
        }
    });
    let Outcome::Moved { receipt, warnings } = fixture.run(&mut Observer::default(), &mut hook)
    else {
        panic!("flush failure lost move")
    };
    assert_eq!(warnings.len(), 1);
    assert!(!fixture.source.exists());
    assert!(named(&receipt.payload).exists());
    assert!(named(&receipt.metadata).exists());
}

#[test]
fn occupied_payload_names_are_never_replaced() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    native_dirs(&fixture.store.root, None, true).unwrap();
    native_dirs(&fixture.store.root.join("files"), None, true).unwrap();
    write_new(fixture.store.root.join("files/source"), b"occupied").unwrap();
    let Outcome::Moved { receipt, .. } = fixture.run(&mut Observer::default(), &mut NoHooks) else {
        panic!("no second reservation")
    };
    assert_eq!(receipt.payload.basename(), "source.1");
    assert_eq!(
        fs::read(fixture.store.root.join("files/source")).unwrap(),
        b"occupied"
    );
    assert!(!fixture.store.root.join("info/source.trashinfo").exists());
}

#[test]
fn public_checked_put_moves_once_and_refuses_multiple_links() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let mounts = MountTable::read_current().unwrap();
    let entry = CheckedEntry::from_file(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.source)
            .unwrap(),
        &fixture.source,
        &mounts,
    )
    .unwrap();
    let outcome = crate::trash::put_checked(
        &entry,
        &fixture.context,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(matches!(outcome, Outcome::Moved { .. }), "{outcome:?}");
    let next = fixture.source.with_extension("next");
    write_new(&next, b"next").unwrap();
    fs::hard_link(&next, next.with_extension("alias")).unwrap();
    assert!(CheckedEntry::from_file(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&next)
            .unwrap(),
        &next,
        &MountTable::read_current().unwrap()
    )
    .is_err());
}

#[test]
fn public_checked_put_cancellation_before_commit_does_no_rename() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let entry = CheckedEntry::from_file(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.source)
            .unwrap(),
        &fixture.source,
        &MountTable::read_current().unwrap(),
    )
    .unwrap();
    let outcome = crate::trash::put_checked(
        &entry,
        &fixture.context,
        &std::sync::atomic::AtomicBool::new(true),
    );
    assert!(matches!(
        outcome,
        Outcome::NotMoved {
            error: Error::Cancelled
        }
    ));
    assert!(fixture.source.exists());
}

#[test]
fn cancellation_after_the_rename_settles_the_actual_move() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let entry = CheckedEntry::from_file(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.source)
            .unwrap(),
        &fixture.source,
        &MountTable::read_current().unwrap(),
    )
    .unwrap();
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let mut observer = crate::trash::CheckedTransfer::new(&entry, &cancelled);
    let mut hook = Hook(|point: Checkpoint, _: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::AfterRename {
            cancelled.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(())
    });
    let outcome = put_with_hooks(
        Source::checked(&entry).unwrap(),
        &fixture.context,
        std::slice::from_ref(&fixture.store),
        &mut CheckedDirectories,
        &mut observer,
        Admission::Checked,
        &mut hook,
    );
    assert!(matches!(outcome, Outcome::Moved { .. }), "{outcome:?}");
    assert!(!fixture.source.exists());
}

#[test]
fn replaced_or_deleted_destination_parent_after_ready_is_reported_truthfully() {
    seeddesk_test_seal::seal_test!();
    for deleted in [false, true] {
        let fixture = Fixture::new(OsStr::new("source"));
        let mut observer = Observer::default();
        // The hook is at the final Ready boundary after source/store proofs.
        // The held destination protects I/O from the new logical directory.
        let mut hook = Hook(
            |point: Checkpoint, _: &HeldLocation, payload: &HeldLocation| {
                if point == Checkpoint::BeforeRename {
                    let path = payload.logical_path().parent().unwrap();
                    if deleted {
                        fs::remove_dir(path).unwrap();
                    } else {
                        fs::rename(path, path.with_extension("old")).unwrap();
                        fs::create_dir(path).unwrap();
                    }
                }
                Ok(())
            },
        );
        let outcome = fixture.run(&mut observer, &mut hook);
        if deleted {
            // rename into an unlinked directory is a kernel refusal.
            assert!(matches!(outcome, Outcome::NotMoved { .. }), "{outcome:?}");
        } else {
            // A move to the held old directory is observed then restored.
            assert!(matches!(outcome, Outcome::Restored { .. }), "{outcome:?}");
        }
        assert_eq!(fs::read(&fixture.source).unwrap(), b"original");
    }
}

#[test]
fn a_replacement_in_the_restore_gap_retains_every_recovery_handle() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let saved = fixture.source.with_extension("saved-payload");
    let mut hook = Hook(
        |point: Checkpoint, _: &HeldLocation, payload: &HeldLocation| {
            if point == Checkpoint::BeforeRestore {
                fs::rename(named(payload), &saved).unwrap();
                write_new(named(payload), b"foreign").unwrap();
            }
            Ok(())
        },
    );
    let Outcome::RecoveryRequired { receipt, .. } = fixture.run(
        &mut Observer {
            moved_error: true,
            ..Observer::default()
        },
        &mut hook,
    ) else {
        panic!("restore gap was reported as safe")
    };
    assert_eq!(fs::read(&fixture.source).unwrap(), b"foreign");
    assert_eq!(fs::read(saved).unwrap(), b"original");
    assert!(named(&receipt.metadata).exists());
    assert_eq!(observed(&receipt).identity(), receipt.source_identity);
}

#[test]
fn renamed_source_parent_restoration_reports_its_actual_raw_location() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(OsStr::new("source"));
    let parent = fixture.source.parent().unwrap().join("parent");
    fs::create_dir(&parent).unwrap();
    let new_source = parent.join("source");
    fs::rename(&fixture.source, &new_source).unwrap();
    fixture.source = new_source;
    let renamed = parent.with_extension("renamed");
    let mut hook = Hook(|point: Checkpoint, _: &HeldLocation, _: &HeldLocation| {
        if point == Checkpoint::BeforeRename {
            fs::rename(&parent, &renamed).unwrap();
            fs::create_dir(&parent).unwrap();
            write_new(parent.join("source"), b"foreign").unwrap();
        }
        Ok(())
    });
    let Outcome::Restored { receipt, .. } = fixture.run(&mut Observer::default(), &mut hook) else {
        panic!("missing renamed-parent receipt")
    };
    assert_eq!(named(&receipt.source), renamed.join("source"));
    assert_eq!(fs::read(named(&receipt.source)).unwrap(), b"original");
    assert_eq!(fs::read(parent.join("source")).unwrap(), b"foreign");
}

#[test]
fn an_unlinked_source_pin_is_never_replayed_from_another_name() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let source = fixture.pin();
    fs::remove_file(&fixture.source).unwrap();
    let outcome = put_from(
        source,
        &fixture.context,
        std::slice::from_ref(&fixture.store),
        &mut native_dirs,
        &mut Observer::default(),
        Admission::Native,
    );
    assert!(matches!(outcome, Outcome::NotMoved { .. }));
    assert!(!fixture.source.exists());
}

#[test]
fn source_construction_requires_the_pinned_dentry_and_its_real_parent() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let source = fixture.pin();
    let wrong = fixture.source.with_extension("wrong");
    write_new(&wrong, b"wrong").unwrap();
    assert!(Source::new(
        HeldLocation::new(
            source.location.parent().try_clone().unwrap(),
            wrong.file_name().unwrap().to_owned(),
            wrong.clone()
        )
        .unwrap(),
        source.file.try_clone().unwrap(),
        source.identity
    )
    .is_err());
    let wrong_parent = fixture.source.parent().unwrap().join("wrong-parent");
    fs::create_dir(&wrong_parent).unwrap();
    assert!(Source::new(
        HeldLocation::new(
            File::open(wrong_parent).unwrap(),
            source.location.basename().to_owned(),
            fixture.source.clone()
        )
        .unwrap(),
        source.file,
        source.identity
    )
    .is_err());
}

#[test]
fn shared_store_read_only_open_creates_nothing_and_preserves_missing_classification() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let mut read_only = |path: &Path, parent: Option<&File>, create: bool| {
        assert!(!create, "read-only opening requested creation");
        native_dirs(path, parent, false)
    };
    let error = open_store(
        &fixture.store,
        &fixture.context,
        &mut read_only,
        Admission::Native,
        false,
    )
    .unwrap_err();
    assert_eq!(error.errno(), Some(libc::ENOENT));
    assert!(!fixture.context.data_home().exists());
    let opened = open_store(
        &fixture.store,
        &fixture.context,
        &mut native_dirs,
        Admission::Native,
        true,
    )
    .unwrap();
    assert_eq!(opened.store(), &fixture.store);
    // O_PATH handles support the safety metadata checks but would fail fsync;
    // success proves that the read-only seam does not require directory sync.
    let mut path_only = |path: &Path, parent: Option<&File>, create: bool| {
        assert!(!create);
        let path = parent
            .map(|parent| anchored(parent).join(path.file_name().unwrap()))
            .unwrap_or_else(|| path.to_owned());
        let file: File = rustix::fs::open(
            &path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| Error::io(Operation::OpenParent, e))?
        .into();
        Ok(Some(file))
    };
    let existing = open_store(
        &fixture.store,
        &fixture.context,
        &mut path_only,
        Admission::Native,
        false,
    )
    .unwrap();
    assert_eq!(
        FileIdentity::read_fd(existing.root()).unwrap(),
        FileIdentity::read_fd(opened.root()).unwrap()
    );
    verify_store(&existing, &mut path_only, Admission::Native).unwrap();
    let (_root, files, info) = existing.into_parts();
    assert!(files.metadata().unwrap().is_dir());
    assert!(info.metadata().unwrap().is_dir());
}

#[test]
fn store_ownership_is_checked_before_creating_children_and_symlink_roots_are_refused() {
    seeddesk_test_seal::seal_test!();
    use std::os::unix::fs::PermissionsExt;
    for unsafe_mode in [false, true] {
        let fixture = Fixture::new(OsStr::new("source"));
        fs::create_dir_all(fixture.context.data_home()).unwrap();
        if unsafe_mode {
            fs::create_dir(&fixture.store.root).unwrap();
            fs::set_permissions(&fixture.store.root, fs::Permissions::from_mode(0o777)).unwrap();
        } else {
            let target = fixture.context.data_home().join("other");
            fs::create_dir(&target).unwrap();
            symlink(target, &fixture.store.root).unwrap();
        }
        let refused = open_store(
            &fixture.store,
            &fixture.context,
            &mut native_dirs,
            Admission::Native,
            true,
        );
        assert!(refused.is_err());
        if unsafe_mode {
            assert!(matches!(refused, Err(Error::PrivateDirectoryPermissions)));
        }
        assert!(!fixture.store.root.join("files").exists());
        assert!(!fixture.store.root.join("info").exists());
    }
}

#[test]
fn shared_volume_layout_requires_sticky_bit_even_for_read_only_opening() {
    seeddesk_test_seal::seal_test!();
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(OsStr::new("source"));
    let base = fixture.source.parent().unwrap().to_owned();
    let shared = base.join(".Trash");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    let store = Store {
        root: shared.join(fixture.context.uid().to_string()),
        base,
        home: false,
    };
    assert!(matches!(
        open_store(
            &store,
            &fixture.context,
            &mut native_dirs,
            Admission::Native,
            false
        ),
        Err(Error::UnsafeLocation)
    ));
    assert!(!store.root.exists());
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
    open_store(
        &store,
        &fixture.context,
        &mut native_dirs,
        Admission::Native,
        true,
    )
    .unwrap();
    open_store(
        &store,
        &fixture.context,
        &mut native_dirs,
        Admission::Native,
        false,
    )
    .unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        open_store(
            &store,
            &fixture.context,
            &mut native_dirs,
            Admission::Native,
            false
        ),
        Err(Error::UnsafeLocation)
    ));
}

#[test]
fn store_revalidation_reuses_ownership_and_mode_checks() {
    seeddesk_test_seal::seal_test!();
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(OsStr::new("source"));
    let opened = open_store(
        &fixture.store,
        &fixture.context,
        &mut native_dirs,
        Admission::Native,
        true,
    )
    .unwrap();
    fs::set_permissions(
        fixture.store.root.join("info"),
        fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    assert!(matches!(
        verify_store(&opened, &mut native_dirs, Admission::Native),
        Err(Error::PrivateDirectoryPermissions)
    ));
}

struct PartialMetadata {
    errno: Option<i32>,
    wrote: Vec<u8>,
    calls: usize,
    cleanup_seen: bool,
    replace_on_cleanup: bool,
    saved: PathBuf,
}
impl PartialMetadata {
    fn new(errno: Option<i32>, saved: PathBuf) -> Self {
        Self {
            errno,
            wrote: Vec::new(),
            calls: 0,
            cleanup_seen: false,
            replace_on_cleanup: false,
            saved,
        }
    }
    fn note_path(payload: &HeldLocation) -> PathBuf {
        payload
            .logical_path()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("info")
            .join(metadata::note_name(payload.basename()))
    }
}
impl Hooks for PartialMetadata {
    fn write(&mut self, note: &mut File, bytes: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        if let (true, Some(errno)) = (self.calls > 1, self.errno) {
            return Err(io::Error::from_raw_os_error(errno));
        }
        let written = note.write(&bytes[..bytes.len().min(7)])?;
        self.wrote.extend_from_slice(&bytes[..written]);
        Ok(written)
    }
    fn check(
        &mut self,
        point: Checkpoint,
        _source: &HeldLocation,
        payload: &HeldLocation,
    ) -> Result<(), Error> {
        if point == Checkpoint::Cleanup {
            self.cleanup_seen = true;
            let note = Self::note_path(payload);
            assert_eq!(fs::read(&note).unwrap(), self.wrote);
            assert!(!self.wrote.is_empty());
            if self.replace_on_cleanup {
                fs::rename(&note, &self.saved).unwrap();
                write_new(&note, b"foreign metadata").unwrap();
            }
        }
        Ok(())
    }
}

#[test]
fn partial_metadata_writes_complete_before_ready_and_publish_exact_bytes() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let mut hook = PartialMetadata::new(None, fixture.source.with_extension("unused"));
    let mut observer = Observer::default();
    let Outcome::Moved { receipt, .. } = fixture.run(&mut observer, &mut hook) else {
        panic!("short writes did not complete")
    };
    assert!(hook.calls > 1);
    assert!(!hook.cleanup_seen);
    assert_eq!(hook.wrote, receipt.metadata_bytes);
    assert_eq!(
        fs::read(named(&receipt.metadata)).unwrap(),
        receipt.metadata_bytes
    );
    assert_eq!(observer.phases, ["ready", "moved"]);
}

#[test]
fn partial_metadata_then_injected_enospc_or_eio_cleans_only_its_reservation_without_fallback() {
    seeddesk_test_seal::seal_test!();
    for errno in [libc::ENOSPC, libc::EIO] {
        let fixture = Fixture::new(OsStr::new("source"));
        open_store(
            &fixture.store,
            &fixture.context,
            &mut native_dirs,
            Admission::Native,
            true,
        )
        .unwrap();
        let occupied = fixture.store.root.join("info/source.trashinfo");
        write_new(&occupied, b"preexisting metadata").unwrap();
        let alternate = Store {
            root: fixture.context.data_home().join("alternate/Trash"),
            base: fixture.context.data_home().join("alternate"),
            home: true,
        };
        let mut hook = PartialMetadata::new(Some(errno), fixture.source.with_extension("unused"));
        let mut observer = Observer::default();
        let original = fixture.pin();
        let identity = original.identity();
        let outcome = put_with_hooks(
            original,
            &fixture.context,
            &[fixture.store.clone(), alternate.clone()],
            &mut native_dirs,
            &mut observer,
            Admission::Native,
            &mut hook,
        );
        let Outcome::NotMoved { error } = outcome else {
            panic!("partial write performed a rename")
        };
        assert_eq!(error.errno(), Some(errno));
        assert!(hook.cleanup_seen);
        assert_eq!(hook.calls, 2);
        assert_eq!(hook.wrote.len(), 7);
        assert!(observer.phases.is_empty());
        assert_eq!(fixture.pin().identity(), identity);
        assert_eq!(fs::read(&fixture.source).unwrap(), b"original");
        assert_eq!(fs::read(occupied).unwrap(), b"preexisting metadata");
        assert!(!fixture.store.root.join("info/source.1.trashinfo").exists());
        assert_eq!(
            fs::read_dir(fixture.store.root.join("files"))
                .unwrap()
                .count(),
            0
        );
        assert!(
            !alternate.root.exists(),
            "a failed write must not replay the source at another store"
        );
    }
}

#[test]
fn partial_metadata_failure_retains_a_replaced_note_instead_of_unlinking_its_foreign_inode() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new(OsStr::new("source"));
    let saved = fixture.source.with_extension("partial-note");
    let mut hook = PartialMetadata::new(Some(libc::ENOSPC), saved.clone());
    hook.replace_on_cleanup = true;
    let mut observer = Observer::default();
    let identity = fixture.pin().identity();
    let Outcome::NotMoved { error } = fixture.run(&mut observer, &mut hook) else {
        panic!("partial note performed a rename")
    };
    assert_eq!(error.code(), ErrorCode::PayloadChanged);
    assert!(hook.cleanup_seen);
    assert_eq!(fs::read(saved).unwrap(), hook.wrote);
    assert_eq!(
        fs::read(fixture.store.root.join("info/source.trashinfo")).unwrap(),
        b"foreign metadata"
    );
    assert_eq!(fixture.pin().identity(), identity);
    assert_eq!(fs::read(&fixture.source).unwrap(), b"original");
    assert!(observer.phases.is_empty());
    assert_eq!(
        fs::read_dir(fixture.store.root.join("files"))
            .unwrap()
            .count(),
        0
    );
}

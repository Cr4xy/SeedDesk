use super::*;

fn prepare(
    executable: &Path,
    storage: &Path,
    publication: &Path,
    expected_epoch: u64,
    epoch: u64,
    exports: &[RuntimeExport],
) -> Result<PreparedExports> {
    // This fixture process is readable. Production uses the owned worker's
    // process entry instead of the credential-protected broker's descriptors.
    let image = File::open(executable)?;
    // descriptor-path: in-process the export's link to it is opened by this
    // test process, which holds the image.
    let access = PathBuf::from(format!("/proc/self/fd/{}", image.as_raw_fd()));
    PreparedExports::prepare(
        ExportExecutable { image, access },
        storage,
        publication,
        expected_epoch,
        epoch,
        exports,
    )
}

#[track_caller]
fn write_executable(path: &Path, bytes: &[u8]) {
    seeddesk_atomic_file::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap();
}

#[track_caller]
fn executable(root: &Path) -> PathBuf {
    let path = root.join("program");
    write_executable(&path, b"fixture executable");
    path
}

fn exports(text: &[u8]) -> Vec<RuntimeExport> {
    vec![
        RuntimeExport {
            path: "worker".into(),
            contents: ExportContents::Executable,
        },
        RuntimeExport {
            path: "portal".into(),
            contents: ExportContents::Link {
                target: "worker".into(),
            },
        },
        RuntimeExport {
            path: "services/portal.service".into(),
            contents: ExportContents::File { bytes: text.into() },
        },
        RuntimeExport {
            path: "launches/portal".into(),
            contents: ExportContents::Launch(ExportLaunch {
                executable: "worker".into(),
                arguments: vec![String::from_utf8(text.into()).unwrap()],
                forward_arguments: false,
            }),
        },
    ]
}

struct Fixture {
    root: tempfile::TempDir,
    executable: PathBuf,
    publication: PathBuf,
}

impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let executable = executable(root.path());
        let publication = root.path().join("active");
        Self {
            root,
            executable,
            publication,
        }
    }

    fn prepare_entries(
        &self,
        expected: u64,
        epoch: u64,
        entries: &[RuntimeExport],
    ) -> Result<PreparedExports> {
        prepare(
            &self.executable,
            self.root.path(),
            &self.publication,
            expected,
            epoch,
            entries,
        )
    }

    #[track_caller]
    fn stage(&self, expected: u64, epoch: u64, text: &[u8]) -> PreparedExports {
        self.prepare_entries(expected, epoch, &exports(text))
            .unwrap()
    }

    #[track_caller]
    fn commit(&self, expected: u64, epoch: u64, text: &[u8]) -> ActiveExports {
        self.stage(expected, epoch, text).commit(expected).unwrap()
    }

    #[track_caller]
    fn read(&self, rel: &str) -> Vec<u8> {
        fs::read(self.publication.join(rel)).unwrap()
    }

    #[track_caller]
    fn link_target(&self) -> PathBuf {
        fs::read_link(&self.publication).unwrap()
    }
}

#[test]
fn acceptance_follows_owner_acceptance_and_retirement() {
    let (mut owner, observer) = acceptance_pair().unwrap();
    let mut observer = AcceptanceObserver::from_descriptor(observer.into_descriptor()).unwrap();
    assert_eq!(observer.state().unwrap(), AcceptanceState::Prepared);
    owner.accept().unwrap();
    owner.accept().unwrap();
    assert_eq!(observer.state().unwrap(), AcceptanceState::Active);
    assert_eq!(observer.state().unwrap(), AcceptanceState::Active);
    drop(owner);
    assert_eq!(observer.state().unwrap(), AcceptanceState::Retired);
}

#[test]
fn discarded_or_already_retired_acceptance_never_becomes_active() {
    let (owner, mut observer) = acceptance_pair().unwrap();
    drop(owner);
    assert_eq!(observer.state().unwrap(), AcceptanceState::Retired);
    let (mut owner, mut observer) = acceptance_pair().unwrap();
    owner.accept().unwrap();
    drop(owner);
    assert_eq!(observer.state().unwrap(), AcceptanceState::Retired);
}

#[test]
fn retirement_ends_the_channel_even_when_a_descriptor_copy_survives() {
    let (mut owner, mut observer) = acceptance_pair().unwrap();
    let copy = owner.socket.try_clone().unwrap();
    owner.accept().unwrap();
    assert_eq!(observer.state().unwrap(), AcceptanceState::Active);
    drop(owner);
    assert_eq!(observer.state().unwrap(), AcceptanceState::Retired);
    drop(copy);
}

#[test]
fn a_retired_catalogs_opened_program_really_executes_with_its_recipe() {
    use std::process::Stdio;

    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("program");
    let copied = crate::executable_copy::command(&executable, Some(1024 * 1024))
        .stdin(Stdio::from(File::open("/usr/bin/printf").unwrap()))
        .output()
        .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o500)).unwrap();
    let publication = root.path().join("active");
    let entries = vec![
        RuntimeExport {
            path: "worker".into(),
            contents: ExportContents::Executable,
        },
        RuntimeExport {
            path: "launch".into(),
            contents: ExportContents::Launch(ExportLaunch {
                executable: "worker".into(),
                arguments: vec!["%s".into(), "retained recipe".into()],
                forward_arguments: false,
            }),
        },
    ];
    let active = prepare(&executable, root.path(), &publication, 0, 1, &entries)
        .unwrap()
        .commit(0)
        .unwrap();
    let opened = open_launch(&publication, "launch").unwrap();
    drop(active);
    fs::remove_file(executable).unwrap();
    let output = opened.launch().prepare().unwrap().output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"retained recipe");
}

#[test]
fn the_session_launcher_copy_keeps_installed_link_counts_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let source = executable(root.path());
    let wanted = fs::metadata(&source).unwrap();
    let launcher = ExportLauncher::prepare(File::open(&source).unwrap(), root.path()).unwrap();
    let held_path = launcher.executable();
    assert_eq!(fs::metadata(&source).unwrap().nlink(), 1);
    fs::remove_file(source).unwrap();
    let held = fs::metadata(&held_path).unwrap();
    assert_ne!((held.dev(), held.ino()), (wanted.dev(), wanted.ino()));
    assert_eq!(fs::read(&held_path).unwrap(), b"fixture executable");
    drop(launcher);
    assert!(!held_path.exists());
}

#[test]
fn preparation_and_abandonment_leave_active_discovery_unchanged() {
    let f = Fixture::new();
    let active = f.commit(0, 1, b"old");
    let before = f.link_target();
    let staged = f.stage(1, 2, b"candidate");
    let candidate = staged.directory().to_path_buf();
    assert_eq!(f.link_target(), before);
    assert_eq!(f.read("services/portal.service"), b"old");
    drop(staged);
    assert!(!candidate.exists());
    assert_eq!(f.link_target(), active.lease().directory());
}

#[test]
fn acceptance_switches_the_whole_catalog_and_consumers_retain_the_old_one() {
    let f = Fixture::new();
    let old = f.commit(0, 1, b"old");
    let consumer = old.lease();
    let old_directory = consumer.directory().to_path_buf();
    let next = f.stage(1, 2, b"next").commit(old.epoch()).unwrap();
    drop(old);
    fs::remove_file(&f.executable).unwrap();
    assert_eq!(f.read("services/portal.service"), b"next");
    assert_eq!(f.read("portal"), b"fixture executable");
    assert_eq!(
        fs::read(consumer.directory().join("services/portal.service")).unwrap(),
        b"old"
    );
    assert_eq!(
        fs::read(consumer.directory().join("portal")).unwrap(),
        b"fixture executable"
    );
    drop(consumer);
    assert!(!old_directory.exists());
    assert_eq!(f.link_target(), next.lease().directory());
}

#[test]
fn stale_preparation_and_failed_rename_preserve_the_selected_catalog() {
    let f = Fixture::new();
    let active = f.commit(0, 1, b"old");
    let stale = f.stage(0, 2, b"stale");
    assert!(stale.commit(active.epoch()).is_err());
    assert_eq!(f.read("services/portal.service"), b"old");
    let refused = f.root.path().join("occupied");
    fs::create_dir(&refused).unwrap();
    let candidate = prepare(
        &f.executable,
        f.root.path(),
        &refused,
        1,
        2,
        &exports(b"candidate"),
    )
    .unwrap();
    let staged_directory = candidate.directory().to_path_buf();
    assert!(candidate.commit(active.epoch()).is_err());
    assert!(!staged_directory.exists());
    assert_eq!(f.link_target(), active.lease().directory());
}

#[test]
fn invalid_catalogs_are_refused_before_any_materialization() {
    let f = Fixture::new();
    for path in [
        "",
        "/absolute",
        "../outside",
        "directory/../outside",
        "a/b/c/d/e",
        "nul\0name",
    ] {
        let entries = [RuntimeExport {
            path: path.into(),
            contents: ExportContents::Executable,
        }];
        assert!(f.prepare_entries(0, 1, &entries).is_err(), "{path:?}");
    }
    let mut duplicate = exports(b"bytes");
    duplicate.push(duplicate[0].clone());
    assert!(validate_exports(&duplicate).is_err());
    let overlap = vec![
        RuntimeExport {
            path: "directory".into(),
            contents: ExportContents::Link {
                target: "/outside".into(),
            },
        },
        RuntimeExport {
            path: "directory/file".into(),
            contents: ExportContents::File { bytes: vec![] },
        },
    ];
    assert!(validate_exports(&overlap).is_err());
    let excessive = vec![RuntimeExport {
        path: "large".into(),
        contents: ExportContents::File {
            bytes: vec![0; MAX_EXPORT_FILE_BYTES + 1],
        },
    }];
    assert!(validate_exports(&excessive).is_err());
    assert!(!f.publication.exists());
    assert_eq!(fs::read_dir(f.root.path()).unwrap().count(), 1);
}

#[test]
fn writable_storage_is_separate_from_the_installed_executable_directory() {
    let root = tempfile::tempdir().unwrap();
    let installed = root.path().join("installed");
    let storage = root.path().join("catalogs");
    fs::create_dir(&installed).unwrap();
    fs::create_dir(&storage).unwrap();
    let executable = executable(&installed);
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o500)).unwrap();
    let publication = root.path().join("active");
    let active = prepare(
        &executable,
        &storage,
        &publication,
        0,
        1,
        &exports(b"active"),
    )
    .unwrap()
    .commit(0)
    .unwrap();
    assert_eq!(active.lease().directory().parent(), Some(storage.as_path()));
    assert_eq!(fs::read_dir(&installed).unwrap().count(), 1);
    let retained = fs::metadata(publication.join("worker")).unwrap();
    let source = fs::metadata(&executable).unwrap();
    assert_eq!(
        (retained.dev(), retained.ino()),
        (source.dev(), source.ino())
    );
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn admitted_launch_retains_exact_code_after_catalog_and_source_removal() {
    let f = Fixture::new();
    let active = f.commit(0, 1, b"old");
    let old_directory = active.lease().directory().to_path_buf();
    let mut opened = open_launch(&f.publication, "launches/portal").unwrap();
    let original = fs::metadata(&f.executable).unwrap();
    let held = opened.executable.metadata().unwrap();
    assert_eq!((held.dev(), held.ino()), (original.dev(), original.ino()));
    let next = f.commit(1, 2, b"new");
    drop(active);
    fs::remove_file(&f.executable).unwrap();
    assert!(!old_directory.exists());
    let mut code = Vec::new();
    opened.executable.read_to_end(&mut code).unwrap();
    assert_eq!(code, b"fixture executable");
    assert_eq!(opened.arguments, ["old"]);
    assert_eq!(
        open_launch(&f.publication, "launches/portal")
            .unwrap()
            .arguments,
        ["new"]
    );
    drop(next);
}

#[test]
fn retirement_between_recipe_and_executable_open_retries_one_whole_catalog() {
    let f = Fixture::new();
    let mut old = Some(f.commit(0, 1, b"old"));
    write_executable(&f.executable, b"next executable");
    let mut prepared = Some(f.stage(1, 2, b"new"));
    let mut next = None;
    let mut observations = 0;
    let mut opened = open_launch_with(&f.publication, "launches/portal", || {
        observations += 1;
        if let Some(prepared) = prepared.take() {
            next = Some(prepared.commit(1).unwrap());
            drop(old.take());
        }
    })
    .unwrap();
    assert_eq!(observations, 2);
    assert_eq!(opened.arguments, ["new"]);
    let mut code = Vec::new();
    opened.executable.read_to_end(&mut code).unwrap();
    assert_eq!(code, b"next executable");
    assert_eq!(f.link_target(), next.unwrap().lease().directory());
}

#[test]
fn a_launch_recipe_must_select_an_executable_in_the_same_catalog() {
    let mut entries = exports(b"active");
    let ExportContents::Launch(launch) = &mut entries.last_mut().unwrap().contents else {
        unreachable!();
    };
    launch.executable = "missing".into();
    assert!(validate_exports(&entries).is_err());
    let ExportContents::Launch(launch) = &mut entries.last_mut().unwrap().contents else {
        unreachable!();
    };
    launch.executable = "worker".into();
    launch.arguments.push("invalid\0argument".into());
    assert!(validate_exports(&entries).is_err());
}

#[test]
fn replacement_retries_even_when_the_previous_catalog_is_still_leased() {
    let f = Fixture::new();
    let old = PreparedExports::prepare(
        ExportExecutable {
            image: File::open(&f.executable).unwrap(),
            access: f.executable.clone(),
        },
        f.root.path(),
        &f.publication,
        0,
        1,
        &exports(b"old"),
    )
    .unwrap()
    .commit(0)
    .unwrap();
    let mut prepared = Some(f.stage(1, 2, b"new"));
    let mut next = None;
    let mut observations = 0;
    let opened = open_launch_with(&f.publication, "launches/portal", || {
        observations += 1;
        if let Some(prepared) = prepared.take() {
            next = Some(prepared.commit(1).unwrap());
            // Model reuse of the old worker's process entry after acceptance.
            // The new catalog still holds the original exact executable.
            write_executable(&f.executable, b"another executable");
        }
    })
    .unwrap();
    assert!(old.lease().directory().exists());
    assert_eq!(observations, 2);
    assert_eq!(opened.arguments, ["new"]);
    drop((old, next));
}

#[test]
fn a_reused_executable_entry_cannot_replace_the_recorded_inode() {
    let f = Fixture::new();
    let source = ExportExecutable {
        image: File::open(&f.executable).unwrap(),
        access: f.executable.clone(),
    };
    let _active = PreparedExports::prepare(
        source,
        f.root.path(),
        &f.publication,
        0,
        1,
        &exports(b"old"),
    )
    .unwrap()
    .commit(0)
    .unwrap();
    write_executable(&f.executable, b"another executable");
    assert!(open_launch(&f.publication, "launches/portal")
        .err()
        .unwrap()
        .to_string()
        .contains("executable identity changed"));
}

#[test]
fn forwarding_is_opt_in_and_legacy_recipe_bytes_stay_unchanged() {
    let legacy = r#"{"executable":"worker","arguments":["fixed"]}"#;
    let decoded: ExportLaunch = serde_json::from_str(legacy).unwrap();
    assert!(!decoded.forward_arguments);
    assert_eq!(serde_json::to_string(&decoded).unwrap(), legacy);
    let f = Fixture::new();
    let active = f.commit(0, 1, b"fixed");
    assert!(
        open_launch_with_arguments(&f.publication, "launches/portal", &["injected".into()])
            .is_err()
    );
    assert_eq!(
        open_launch_with_arguments(&f.publication, "launches/portal", &[])
            .unwrap()
            .arguments,
        ["fixed"]
    );
    drop(active);
}

#[test]
fn forwarding_preserves_literal_argv_and_held_image_across_retirement() {
    let root = tempfile::tempdir().unwrap();
    let publication = root.path().join("active");
    let entries = vec![
        RuntimeExport {
            path: "worker".into(),
            contents: ExportContents::Executable,
        },
        RuntimeExport {
            path: "launch".into(),
            contents: ExportContents::Launch(ExportLaunch {
                executable: "worker".into(),
                arguments: vec!["%s|".into()],
                forward_arguments: true,
            }),
        },
    ];
    let active = prepare(
        Path::new("/usr/bin/printf"),
        root.path(),
        &publication,
        0,
        1,
        &entries,
    )
    .unwrap()
    .commit(0)
    .unwrap();
    let forwarded = vec![
        "one argument".into(),
        "π".into(),
        "$(literal)".into(),
        "".into(),
    ];
    let opened = open_launch_with_arguments(&publication, "launch", &forwarded).unwrap();
    assert_eq!(&opened.arguments[1..], &forwarded);
    drop(active);
    let output = opened.launch().prepare().unwrap().output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, "one argument|π|$(literal)||".as_bytes());
}

#[test]
fn forwarded_and_fixed_arguments_share_count_and_byte_bounds() {
    let f = Fixture::new();
    let mut entries = exports(b"fixed");
    let ExportContents::Launch(launch) = &mut entries.last_mut().unwrap().contents else {
        unreachable!()
    };
    launch.forward_arguments = true;
    let active = f
        .prepare_entries(0, 1, &entries)
        .unwrap()
        .commit(0)
        .unwrap();
    for (args, expected_ok) in [
        (vec![String::new(); MAX_LAUNCH_ARGUMENTS - 1], true),
        (vec![String::new(); MAX_LAUNCH_ARGUMENTS], false),
        (vec!["x".repeat(MAX_EXPORT_FILE_BYTES - 5)], true),
        (vec!["x".repeat(MAX_EXPORT_FILE_BYTES - 4)], false),
        (vec!["bad\0arg".into()], false),
    ] {
        assert_eq!(
            open_launch_with_arguments(&f.publication, "launches/portal", &args).is_ok(),
            expected_ok
        );
    }
    // Oversized caller input is refused before looking up the publication.
    assert!(open_launch_with_arguments(
        Path::new("/absent"),
        "launch",
        &vec![String::new(); MAX_LAUNCH_ARGUMENTS + 1]
    )
    .err()
    .unwrap()
    .to_string()
    .contains("too many"));
    drop(active);
}

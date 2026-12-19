use super::*;
use crate::desktop_protocol::MAX_BUILD_IDENTITY_BYTES;

pub(super) fn test_manifest(
    build_id: &str,
    applications: Vec<ApplicationSpec>,
) -> GenerationManifest {
    GenerationManifest {
        contract_key: seeddesk_desktop_contract::current(),
        repository_application_launcher: None,
        service_relay_launcher_artifacts: Vec::new(),
        recovery_arguments: None,
        api_version: DESKTOP_API_VERSION,
        state_schema: DESKTOP_STATE_SCHEMA,
        build_id: build_id.to_owned(),
        policy: DesktopPolicy::default(),
        input_interest: InputInterest::default(),
        repository_application_environment: BTreeMap::new(),
        applications,
    }
}

pub(super) fn bundled_app_spec(id: &str, artifact: &str) -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: id.to_owned(),
        source: ApplicationSource::Bundled {
            artifact: artifact.to_owned(),
        },
        arguments: Vec::new(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: BTreeMap::new(),
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}

pub(super) fn system_app_spec(id: &str) -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: id.to_owned(),
        source: ApplicationSource::System {
            executable: "/usr/bin/true".to_owned(),
        },
        arguments: Vec::new(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: BTreeMap::new(),
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}

pub(super) fn active_system_app(spec: ApplicationSpec) -> ActiveApplication {
    let executable = match &spec.source {
        ApplicationSource::System { executable } => PathBuf::from(executable),
        ApplicationSource::Bundled { artifact } => PathBuf::from(artifact),
    };
    ActiveApplication {
        launcher_executable: None,
        launcher_registry_directory: None,
        cooperation_host_launcher: None,
        spec,
        executable,
        registry_directory: None,
        build_id: None,
        app_sandbox: None,
    }
}

pub(super) fn test_launch_surroundings(runtime_directory: &Path) -> LaunchSurroundings<'_> {
    LaunchSurroundings {
        background_work_available: true,
        gpu_environment: &[],
        runtime_directory,
        wayland_display: Path::new("wayland-9"),
        session_control_notify: Path::new("/run/seeddesk/session-control"),
        idle_inhibitor_socket: Path::new("/run/seeddesk/idle-inhibit"),
        application_network_accounting: Path::new("/run/seeddesk/application-network-v1.json"),
        process_io_accounting: Path::new("/run/seeddesk/process-io-v1.json"),
        x_display: None,
        x_input_method: false,
        input_method_environment: &[],
        activation_token: None,
    }
}

#[track_caller]
pub(super) fn write_mode(path: &Path, bytes: impl AsRef<[u8]>, mode: u32) {
    seeddesk_atomic_file::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[track_caller]
fn file_identity(path: &Path) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

#[track_caller]
fn dir_count(path: &Path) -> usize {
    fs::read_dir(path).unwrap().count()
}

#[track_caller]
fn write_fixture_artifacts(directory: &Path, names: &[&str]) {
    for artifact in names {
        write_mode(
            &directory.join(artifact),
            format!("fixture {artifact}\n"),
            0o500,
        );
    }
}

#[test]
fn rejected_generation_discards_its_unactivated_application_directory() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("candidate-applications");
    fs::create_dir(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("artifact"), b"candidate").unwrap();

    drop(UnactivatedApplicationRegistry::new(ApplicationRegistry {
        applications: BTreeMap::new(),
        directory: directory.clone(),
        user_layer: RegistryUserLayer::default(),
    }));

    assert!(!directory.exists());
}

#[test]
fn failed_registry_preparation_removes_its_partial_directory() {
    let source = tempfile::tempdir().unwrap();
    let active = tempfile::tempdir().unwrap();
    let artifact = source.path().join("bad-build");
    fs::copy("/usr/bin/true", &artifact).unwrap();
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o500)).unwrap();
    let manifest = test_manifest(
        "expected-build",
        vec![ApplicationSpec {
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            ..bundled_app_spec("bad-build", "bad-build")
        }],
    );

    assert!(prepare_application_registry(
        &manifest,
        &empty_repository_catalog("expected-build"),
        source.path(),
        BundledApplicationOrigin::IndependentSource,
        active.path(),
        &test_session(),
        None,
    )
    .is_err());
    assert_eq!(dir_count(active.path()), 0);
}

#[test]
fn one_bundled_helper_backs_several_closed_application_entries() {
    let source = tempfile::tempdir().unwrap();
    let active = tempfile::tempdir().unwrap();
    write_fixture_artifacts(
        source.path(),
        &[REPOSITORY_CATALOG_ARTIFACT, "shared-helper"],
    );
    let helper = |id: &str, operation: &str| ApplicationSpec {
        arguments: vec![ApplicationValue::Literal {
            text: operation.to_owned(),
        }],
        ..bundled_app_spec(id, "shared-helper")
    };
    let manifest = test_manifest(
        "new-app-build",
        vec![helper("record", "record"), helper("trim", "trim")],
    );

    let registry = prepare_application_registry_with_probe(
        ApplicationRegistryPreparation {
            manifest: &manifest,
            repository_catalog: &empty_repository_catalog("new-app-build"),
            source_directory: source.path(),
            bundled_origin: BundledApplicationOrigin::IndependentSource,
            active_directory: active.path(),
            session: &test_session(),
            deadline: None,
            bundled_build_ids: None,
        },
        direct_registry_test_build_id,
    )
    .unwrap();

    assert_eq!(
        registry.applications["record"].executable,
        registry.applications["trim"].executable
    );
    assert_eq!(
        registry.applications["record"].build_id.as_deref(),
        Some("new-app-build")
    );
    assert_eq!(
        registry.applications["trim"].build_id,
        registry.applications["record"].build_id
    );
    assert_eq!(dir_count(&registry.directory), 1);
}

#[test]
fn service_principal_wrapper_rebinds_candidate_images_without_changing_retained_launch() {
    let source = tempfile::tempdir().unwrap();
    let active = tempfile::tempdir().unwrap();
    write_fixture_artifacts(
        source.path(),
        &[REPOSITORY_CATALOG_ARTIFACT, "native", "trusted-holder"],
    );
    let mut native = bundled_app_spec("native", "native");
    native.launcher = Some(crate::desktop_protocol::ApplicationLauncher {
        source: ApplicationSource::Bundled {
            artifact: "trusted-holder".into(),
        },
        arguments: vec!["--".into()],
    });
    let manifest = GenerationManifest {
        service_relay_launcher_artifacts: vec!["trusted-holder".into()],
        ..test_manifest(
            "new-app-build",
            vec![native, bundled_app_spec("trusted-holder", "trusted-holder")],
        )
    };
    let catalog = empty_repository_catalog("new-app-build");
    let session = test_session();
    let prepare = || {
        prepare_application_registry_with_probe(
            ApplicationRegistryPreparation {
                manifest: &manifest,
                repository_catalog: &catalog,
                source_directory: source.path(),
                bundled_origin: BundledApplicationOrigin::IndependentSource,
                active_directory: active.path(),
                session: &session,
                deadline: None,
                bundled_build_ids: None,
            },
            direct_registry_test_build_id,
        )
        .unwrap()
    };
    let original = prepare();
    let retained =
        active_application_executable_identity(&original.applications["native"]).unwrap();
    let candidate = prepare();
    assert_eq!(
        candidate.applications["native"]
            .launcher_executable
            .as_ref(),
        Some(&candidate.applications["trusted-holder"].executable)
    );
    assert_ne!(
        candidate.applications["native"].launcher_executable,
        original.applications["native"].launcher_executable
    );
    let replacement =
        active_application_executable_identity(&candidate.applications["native"]).unwrap();
    assert_ne!(retained.launcher, replacement.launcher);
    assert_ne!(
        retained.application_image.metadata().unwrap().ino(),
        replacement.application_image.metadata().unwrap().ino()
    );
    fs::remove_dir_all(&original.directory).unwrap();
    assert!(retained.launcher_image.metadata().unwrap().is_file());
    assert!(retained.application_image.metadata().unwrap().is_file());
}

fn unidentified_registry_build_id_probe(
    path: &Path,
    _label: &str,
    _session: &ApplicationSession,
    _deadline: Option<&OperationDeadline>,
) -> Result<String> {
    assert!(path.is_file());
    Ok(crate::build_identity::UNIDENTIFIED_BUILD_ID.to_owned())
}

#[test]
fn generation_snapshot_build_id_probes_stay_out_of_the_commit_transaction() {
    let root = tempfile::tempdir().unwrap();
    let snapshot_directory = root.path().join("snapshot");
    let snapshot_applications = snapshot_directory.join("applications");
    let active = root.path().join("active");
    fs::create_dir_all(&snapshot_applications).unwrap();
    fs::create_dir(&active).unwrap();
    write_fixture_artifacts(
        &snapshot_applications,
        &[REPOSITORY_CATALOG_ARTIFACT, "shared-helper"],
    );
    let mut snapshot = CandidateSnapshot {
        candidate_id: "a".repeat(64),
        desktop: snapshot_directory.join("seeddesk-desktop"),
        renderer_executable: snapshot_directory.join("seeddesk-renderer"),
        directory: snapshot_directory,
        applications: snapshot_applications,
        renderer_build_id: None,
        application_build_ids: BTreeMap::new(),
        active_comparison: None,
    };
    let session = test_session();
    let deadline = OperationDeadline::after(Duration::from_secs(5), "snapshot identity test");
    snapshot.application_build_ids = probe_generation_snapshot_application_build_ids_with_probe(
        &snapshot,
        &active,
        &session,
        &deadline,
        direct_registry_test_build_id,
    )
    .unwrap();
    assert_eq!(dir_count(&active), 0);
    // The catalog program is read, never asked: one reserving no slot has no
    // identity, while every application artifact is held to the probe.
    assert_eq!(
        snapshot.application_build_ids.keys().collect::<Vec<_>>(),
        ["shared-helper"]
    );

    // An artifact that was never stamped answers with the placeholder, and
    // nothing unidentified enters a registry: the snapshot is refused before
    // any registry transaction starts.
    let unidentified = probe_generation_snapshot_application_build_ids_with_probe(
        &snapshot,
        &active,
        &session,
        &deadline,
        unidentified_registry_build_id_probe,
    )
    .unwrap_err();
    assert!(
        format!("{unidentified:#}").contains("answers as an unidentified build"),
        "{unidentified:#}"
    );
    assert!(
        format!("{unidentified:#}").contains("\"shared-helper\""),
        "{unidentified:#}"
    );
    // A catalog program whose slot was never stamped is refused as well,
    // from its slot alone.
    let catalog = snapshot.applications.join(REPOSITORY_CATALOG_ARTIFACT);
    write_mode(
        &catalog,
        crate::build_identity::stamped_executable_image(
            crate::build_identity::UNIDENTIFIED_BUILD_ID,
        ),
        0o500,
    );
    let unstamped_catalog = probe_generation_snapshot_application_build_ids_with_probe(
        &snapshot,
        &active,
        &session,
        &deadline,
        direct_registry_test_build_id,
    )
    .unwrap_err();
    assert!(
        format!("{unstamped_catalog:#}").contains("unidentified build section"),
        "{unstamped_catalog:#}"
    );
    write_mode(
        &catalog,
        format!("fixture {REPOSITORY_CATALOG_ARTIFACT}\n"),
        0o500,
    );
    assert_eq!(dir_count(&active), 0);

    let manifest = test_manifest(
        "new-app-build",
        vec![bundled_app_spec("shared-helper", "shared-helper")],
    );
    let source = file_identity(&snapshot.applications.join("shared-helper"));
    let prepare_reusable = |ids: &BTreeMap<String, String>| {
        prepare_application_registry_with_probe(
            ApplicationRegistryPreparation {
                manifest: &manifest,
                repository_catalog: &empty_repository_catalog("new-app-build"),
                source_directory: &snapshot.applications,
                bundled_origin: BundledApplicationOrigin::ReusableSnapshot,
                active_directory: &active,
                session: &session,
                deadline: Some(&deadline),
                bundled_build_ids: Some(ids),
            },
            unexpected_registry_build_id_probe,
        )
    };
    let mut incomplete_build_ids = snapshot.application_build_ids.clone();
    incomplete_build_ids.remove("shared-helper");
    assert!(prepare_reusable(&incomplete_build_ids).is_err());
    assert_eq!(dir_count(&active), 0);

    let registry = prepare_reusable(&snapshot.application_build_ids).unwrap();
    let installed = &registry.applications["shared-helper"];
    assert_eq!(file_identity(&installed.executable), source);
    assert_eq!(installed.build_id.as_deref(), Some("new-app-build"));
}

#[test]
fn direct_app_update_reuses_unchanged_entries_and_replaces_adds_and_removes_atomically() {
    let root = tempfile::tempdir().unwrap();
    let current_directory = root.path().join("current-registry");
    fs::create_dir(&current_directory).unwrap();
    let static_spec = ApplicationSpec {
        working_directory: ApplicationWorkingDirectory::ProjectRoot,
        ..bundled_app_spec("static-tool", "static-tool")
    };
    let mut static_alias_spec = static_spec.clone();
    static_alias_spec.id = "static-tool-alias".to_owned();
    static_alias_spec.arguments = vec![ApplicationValue::Literal {
        text: "another-closed-operation".to_owned(),
    }];
    let manifest = test_manifest(
        "desktop-build",
        vec![static_spec.clone(), static_alias_spec.clone()],
    );
    let old_catalog = RepositoryCatalog {
        schema: crate::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: "old-app-build".to_owned(),
        applications: vec![
            repository_app("changed-app", "Changed App"),
            repository_app("unchanged-app", "Unchanged App"),
            repository_app("removed-app", "Removed App"),
            repository_app("standing-only", "Standing Only"),
        ],
    };
    let mut current_applications = BTreeMap::new();
    for spec in [static_spec, static_alias_spec].into_iter().chain(
        crate::desktop_protocol::repository_application_specs(
            &old_catalog,
            &manifest.repository_application_environment,
            manifest.repository_application_launcher.as_ref(),
        ),
    ) {
        let ApplicationSource::Bundled { artifact } = &spec.source else {
            unreachable!();
        };
        let executable = current_directory.join(artifact);
        write_mode(&executable, format!("active {artifact}\n"), 0o755);
        current_applications.insert(
            spec.id.clone(),
            ActiveApplication {
                executable,
                registry_directory: Some(current_directory.clone()),
                build_id: Some("old-app-build".to_owned()),
                ..active_system_app(spec)
            },
        );
    }
    let current = ApplicationRegistry {
        applications: current_applications,
        directory: current_directory.clone(),
        user_layer: RegistryUserLayer::default(),
    };
    let new_catalog = RepositoryCatalog {
        schema: crate::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: "new-app-build".to_owned(),
        applications: vec![
            repository_app("changed-app", "Changed App New"),
            repository_app("added-app", "Added App"),
        ],
    };
    let replacements_directory = root.path().join("replacements");
    fs::create_dir(&replacements_directory).unwrap();
    let replacements = ["changed-app", "added-app"]
        .into_iter()
        .map(|identifier| {
            let path = replacements_directory.join(format!("app-{identifier}"));
            write_mode(&path, format!("replacement {identifier}\n"), 0o755);
            (identifier.to_owned(), path)
        })
        .collect::<BTreeMap<_, _>>();
    let merged_catalog = merge_repository_catalog_changes(
        &old_catalog,
        &new_catalog,
        &replacements,
        &BTreeSet::from(["removed-app".to_owned()]),
    )
    .unwrap();
    let mut unrelated_catalog = new_catalog.clone();
    unrelated_catalog
        .applications
        .push(repository_app("unrelated-incoming", "Unrelated Incoming"));
    assert!(merge_repository_catalog_changes(
        &old_catalog,
        &unrelated_catalog,
        &replacements,
        &BTreeSet::from(["removed-app".to_owned()]),
    )
    .is_err());
    assert_eq!(merged_catalog.build_id, "new-app-build");
    assert_eq!(
        merged_catalog
            .applications
            .iter()
            .find(|application| application.id == "changed-app")
            .map(|application| application.title.as_str()),
        Some("Changed App New")
    );
    assert!(merged_catalog
        .applications
        .iter()
        .any(|application| application.id == "standing-only"));

    let session = test_session();
    let registry = prepare_application_registry_update_with_probe(
        ApplicationRegistryUpdate {
            manifest: &manifest,
            repository_catalog: &merged_catalog,
            replacements: &replacements,
            replacement_build_ids: None,
            replacement_expected_build_ids: None,
            replacement_origin: BundledApplicationOrigin::IndependentSource,
            current: &current,
            active_directory: root.path(),
            session: &session,
            deadline: None,
        },
        direct_registry_test_build_id,
    )
    .unwrap();

    assert_eq!(
        registry
            .applications
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        [
            "added-app",
            "changed-app",
            "standing-only",
            "static-tool",
            "static-tool-alias",
            "unchanged-app",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert!(!registry.applications.contains_key("removed-app"));
    for identifier in [
        "standing-only",
        "static-tool",
        "static-tool-alias",
        "unchanged-app",
    ] {
        assert_eq!(
            file_identity(&current.applications[identifier].executable),
            file_identity(&registry.applications[identifier].executable)
        );
        assert_eq!(
            registry.applications[identifier].build_id.as_deref(),
            Some("old-app-build")
        );
    }
    for identifier in ["changed-app", "added-app"] {
        assert_ne!(
            file_identity(&replacements[identifier]),
            file_identity(&registry.applications[identifier].executable)
        );
        assert_eq!(
            fs::read(&registry.applications[identifier].executable).unwrap(),
            fs::read(&replacements[identifier]).unwrap()
        );
        assert_eq!(
            registry.applications[identifier].build_id.as_deref(),
            Some("new-app-build")
        );
    }
    assert!(current.applications.contains_key("removed-app"));
    assert!(!registry.applications.contains_key("unrelated-incoming"));
    assert_ne!(registry.directory, current.directory);

    let snapshot_deadline =
        OperationDeadline::after(Duration::from_secs(5), "direct application snapshot test");
    let snapshot = snapshot_bundled_applications_with_probe(
        root.path(),
        &replacements,
        "new-app-build",
        &session,
        &snapshot_deadline,
        direct_registry_test_build_id,
    )
    .unwrap();
    let snapshot_inodes = snapshot
        .applications
        .iter()
        .map(|(identifier, path)| (identifier.clone(), file_identity(path)))
        .collect::<BTreeMap<_, _>>();
    let linked_registry = prepare_application_registry_update_with_probe(
        ApplicationRegistryUpdate {
            manifest: &manifest,
            repository_catalog: &merged_catalog,
            replacements: &snapshot.applications,
            replacement_build_ids: Some(&snapshot.build_ids),
            replacement_expected_build_ids: None,
            replacement_origin: BundledApplicationOrigin::ReusableSnapshot,
            current: &current,
            active_directory: root.path(),
            session: &session,
            deadline: Some(&snapshot_deadline),
        },
        unexpected_registry_build_id_probe,
    )
    .unwrap();
    for identifier in ["changed-app", "added-app"] {
        assert_ne!(
            file_identity(&replacements[identifier]),
            snapshot_inodes[identifier]
        );
        assert_eq!(
            file_identity(&linked_registry.applications[identifier].executable),
            snapshot_inodes[identifier]
        );
    }
    drop(snapshot);
    for identifier in ["changed-app", "added-app"] {
        assert_eq!(
            fs::read(&linked_registry.applications[identifier].executable).unwrap(),
            fs::read(&replacements[identifier]).unwrap(),
            "the committed hard link outlives its off-loop snapshot"
        );
    }
}

#[track_caller]
fn replacement_registry_fixture(
    directory: &Path,
    specs: &[ApplicationSpec],
) -> ApplicationRegistry {
    fs::create_dir_all(directory).unwrap();
    let mut applications = BTreeMap::new();
    for spec in specs {
        let executable = match &spec.source {
            ApplicationSource::Bundled { artifact } => {
                let executable = directory.join(artifact);
                if !executable.exists() {
                    write_mode(&executable, format!("active {artifact}\n"), 0o755);
                }
                executable
            }
            ApplicationSource::System { executable } => PathBuf::from(executable),
        };
        let is_bundled = matches!(&spec.source, ApplicationSource::Bundled { .. });
        applications.insert(
            spec.id.clone(),
            ActiveApplication {
                executable,
                registry_directory: is_bundled.then(|| directory.to_path_buf()),
                build_id: is_bundled.then(|| "fixture-build".to_owned()),
                ..active_system_app(spec.clone())
            },
        );
    }
    ApplicationRegistry {
        applications,
        directory: directory.to_path_buf(),
        user_layer: RegistryUserLayer::default(),
    }
}

fn bundled_application(id: &str, artifact: &str) -> ApplicationSpec {
    ApplicationSpec {
        arguments: vec![ApplicationValue::Literal {
            text: format!("{id}-operation"),
        }],
        working_directory: ApplicationWorkingDirectory::ProjectRoot,
        ..bundled_app_spec(id, artifact)
    }
}

#[track_caller]
fn replacement_executable(directory: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(directory).unwrap();
    let path = directory.join(name);
    write_mode(&path, format!("replacement {name}\n"), 0o755);
    path
}

struct ReplacementFixture {
    root: tempfile::TempDir,
    current: ApplicationRegistry,
    incoming: PathBuf,
    candidates: PathBuf,
}

impl ReplacementFixture {
    #[track_caller]
    fn new(specs: &[ApplicationSpec]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let current = replacement_registry_fixture(&root.path().join("active"), specs);
        let incoming = root.path().join("incoming");
        let candidates = root.path().join("candidates");
        fs::create_dir(&candidates).unwrap();
        Self {
            root,
            current,
            incoming,
            candidates,
        }
    }

    #[track_caller]
    fn stage(&self, name: &str) -> PathBuf {
        replacement_executable(&self.incoming, name)
    }

    fn replace(
        &self,
        replacements: &BTreeMap<String, PathBuf>,
        expected_build_id: &str,
        probe: ApplicationBuildIdProbe,
    ) -> Result<ApplicationRegistry> {
        self.replace_in(&self.candidates, replacements, expected_build_id, probe)
    }

    fn replace_in(
        &self,
        active_directory: &Path,
        replacements: &BTreeMap<String, PathBuf>,
        expected_build_id: &str,
        probe: ApplicationBuildIdProbe,
    ) -> Result<ApplicationRegistry> {
        prepare_bundled_executable_replacement_with_probe(
            BundledExecutableReplacement {
                replacements,
                replacement_build_ids: None,
                replacement_origin: BundledApplicationOrigin::IndependentSource,
                expected_build_id,
                current: &self.current,
                active_directory,
                session: &test_session(),
                deadline: None,
            },
            probe,
        )
    }
}

fn replacement_test_build_id(
    path: &Path,
    _label: &str,
    _session: &ApplicationSession,
    _deadline: Option<&OperationDeadline>,
) -> Result<String> {
    assert!(path.is_file());
    Ok("requested-build".to_owned())
}

/// Verifies replacement only swaps executable bytes: unnamed entries keep their exact inodes
/// (preventing silent re-staging), and named entries retain their identity and closed launch
/// recipe.
#[test]
fn replacing_bundled_executables_preserves_every_other_entry_exactly() {
    let fixture = ReplacementFixture::new(&[
        bundled_application("standing-tool", "standing-tool"),
        bundled_application("untouched-tool", "untouched-tool"),
        system_app_spec("system-tool"),
    ]);
    let replacements =
        BTreeMap::from([("standing-tool".to_owned(), fixture.stage("standing-tool"))]);

    let registry = fixture
        .replace_in(
            fixture.root.path(),
            &replacements,
            "requested-build",
            replacement_test_build_id,
        )
        .unwrap();

    assert_eq!(
        registry.applications.keys().collect::<Vec<_>>(),
        fixture.current.applications.keys().collect::<Vec<_>>()
    );
    for identifier in fixture.current.applications.keys() {
        assert_eq!(
            registry.applications[identifier].spec, fixture.current.applications[identifier].spec,
            "{identifier} kept its immutable launch specification"
        );
    }
    assert_eq!(
        registry.applications["system-tool"].executable,
        Path::new("/usr/bin/true")
    );
    assert!(registry.applications["system-tool"]
        .registry_directory
        .is_none());
    assert_eq!(registry.applications["system-tool"].build_id, None);
    assert_eq!(
        file_identity(&fixture.current.applications["untouched-tool"].executable),
        file_identity(&registry.applications["untouched-tool"].executable)
    );
    assert_eq!(
        registry.applications["untouched-tool"].build_id.as_deref(),
        Some("fixture-build")
    );
    let replaced = &registry.applications["standing-tool"].executable;
    assert_eq!(
        fs::read(replaced).unwrap(),
        fs::read(&replacements["standing-tool"]).unwrap()
    );
    assert_ne!(
        file_identity(&replacements["standing-tool"]),
        file_identity(replaced),
        "a replacement keeps its own private active inode"
    );
    assert_ne!(registry.directory, fixture.current.directory);
    assert_eq!(
        registry.applications["standing-tool"].registry_directory,
        Some(registry.directory.clone())
    );
    assert_eq!(
        registry.applications["standing-tool"].build_id.as_deref(),
        Some("requested-build")
    );

    let snapshot_deadline =
        OperationDeadline::after(Duration::from_secs(5), "bundled executable snapshot test");
    let snapshot = snapshot_bundled_applications_with_probe(
        fixture.root.path(),
        &replacements,
        "requested-build",
        &test_session(),
        &snapshot_deadline,
        replacement_test_build_id,
    )
    .unwrap();
    let snapshot_identity = file_identity(&snapshot.applications["standing-tool"]);
    let linked_registry = prepare_bundled_executable_replacement_with_probe(
        BundledExecutableReplacement {
            replacements: &snapshot.applications,
            replacement_build_ids: Some(&snapshot.build_ids),
            replacement_origin: BundledApplicationOrigin::ReusableSnapshot,
            expected_build_id: "requested-build",
            current: &fixture.current,
            active_directory: fixture.root.path(),
            session: &test_session(),
            deadline: Some(&snapshot_deadline),
        },
        unexpected_registry_build_id_probe,
    )
    .unwrap();
    assert_eq!(
        snapshot_identity,
        file_identity(&linked_registry.applications["standing-tool"].executable),
        "the short commit transaction hard-links the off-loop verified inode"
    );
    drop(snapshot);
    assert!(linked_registry.applications["standing-tool"]
        .executable
        .is_file());
}

/// Ensures the active registry is authoritative: unknown identifiers and system executables (bytes
/// the broker does not own and must not overwrite) are rejected.
#[test]
fn a_replacement_request_reaches_only_standing_bundled_applications() {
    let fixture = ReplacementFixture::new(&[
        bundled_application("standing-tool", "standing-tool"),
        system_app_spec("system-tool"),
    ]);
    let incoming = fixture.stage("standing-tool");

    for identifier in ["absent-tool", "system-tool"] {
        let replacements = BTreeMap::from([(identifier.to_owned(), incoming.clone())]);
        assert!(
            fixture
                .replace(&replacements, "requested-build", replacement_test_build_id)
                .is_err(),
            "{identifier} must not be replaceable"
        );
    }
    assert_eq!(
        dir_count(&fixture.candidates),
        0,
        "a refused request creates no candidate registry directory"
    );
}

/// Verifies the build-ID probe runs on the exact launch path and a mismatch rolls back the entire
/// transaction (removing candidate dir, keeping active bytes).
#[test]
fn a_mismatched_replacement_build_rolls_the_whole_transaction_back() {
    fn foreign_build_id(
        _path: &Path,
        _label: &str,
        _session: &ApplicationSession,
        _deadline: Option<&OperationDeadline>,
    ) -> Result<String> {
        Ok("another-build".to_owned())
    }

    let fixture = ReplacementFixture::new(&[bundled_application("standing-tool", "standing-tool")]);
    let replacements =
        BTreeMap::from([("standing-tool".to_owned(), fixture.stage("standing-tool"))]);

    let error = fixture
        .replace(&replacements, "requested-build", foreign_build_id)
        .unwrap_err();

    assert!(
        format!("{error:#}").contains("requested-build"),
        "the rejection names the build the caller asked for: {error:#}"
    );
    assert_eq!(dir_count(&fixture.candidates), 0);
    assert_eq!(
        fs::read(&fixture.current.applications["standing-tool"].executable).unwrap(),
        b"active standing-tool\n"
    );
}

/// Aliases sharing an artifact must be replaced atomically with one file: partial replacement or
/// differing files are rejected, while naming all aliases with one file stages the bytes once.
#[test]
fn bundled_artifact_aliases_are_replaced_as_one_program() {
    let fixture = ReplacementFixture::new(&[
        bundled_application("record", "shared-helper"),
        bundled_application("trim", "shared-helper"),
        bundled_application("standing-tool", "standing-tool"),
    ]);
    let helper = fixture.stage("shared-helper");
    let other_helper = fixture.stage("other-helper");

    let partial = BTreeMap::from([("record".to_owned(), helper.clone())]);
    let partial_error = fixture
        .replace(&partial, "requested-build", replacement_test_build_id)
        .unwrap_err();
    assert!(
        format!("{partial_error:#}").contains("trim"),
        "the rejection names the entry left behind: {partial_error:#}"
    );

    let contradictory = BTreeMap::from([
        ("record".to_owned(), helper.clone()),
        ("trim".to_owned(), other_helper),
    ]);
    assert!(fixture
        .replace(&contradictory, "requested-build", replacement_test_build_id)
        .is_err());
    assert_eq!(dir_count(&fixture.candidates), 0);

    let complete = BTreeMap::from([
        ("record".to_owned(), helper.clone()),
        ("trim".to_owned(), helper),
    ]);
    let registry = fixture
        .replace(&complete, "requested-build", replacement_test_build_id)
        .unwrap();

    assert_eq!(
        registry.applications["record"].executable,
        registry.applications["trim"].executable
    );
    assert_ne!(
        registry.applications["record"].spec.arguments,
        registry.applications["trim"].spec.arguments,
        "sharing an artifact leaves each launch recipe its own"
    );
    assert_eq!(
        dir_count(&registry.directory),
        2,
        "one file per artifact, not per application entry"
    );
}

#[test]
fn a_replacement_request_is_bounded_and_well_formed_before_anything_is_staged() {
    let fixture = ReplacementFixture::new(&[bundled_application("standing-tool", "standing-tool")]);
    let staged = fixture.stage("standing-tool");
    let oversized = (0..=MAX_APPLICATIONS)
        .map(|index| (format!("app-{index}"), staged.clone()))
        .collect::<BTreeMap<_, _>>();

    for (case, replacements, build_id) in [
        ("empty request", BTreeMap::new(), "requested-build"),
        (
            "unsafe build identity",
            BTreeMap::from([("standing-tool".to_owned(), staged.clone())]),
            "unsafe build/identity",
        ),
        (
            "relative artifact path",
            BTreeMap::from([(
                "standing-tool".to_owned(),
                PathBuf::from("relative/standing-tool"),
            )]),
            "requested-build",
        ),
        ("oversized request", oversized, "requested-build"),
        (
            "missing staged executable",
            BTreeMap::from([("standing-tool".to_owned(), fixture.incoming.join("absent"))]),
            "requested-build",
        ),
    ] {
        assert!(
            fixture
                .replace(&replacements, build_id, replacement_test_build_id)
                .is_err(),
            "{case} should be rejected before staging"
        );
    }
    assert_eq!(dir_count(&fixture.candidates), 0);
}

/// Guards `MAX_BUILD_IDENTITY_BYTES`: length bounds are easily dropped in re-spelled checks, and
/// the broker must enforce the full protocol form itself rather than trusting the sender.
#[test]
fn a_replacement_build_identity_is_bounded_exactly_as_the_protocol_bounds_it() {
    fn longest_build_id() -> String {
        "b".repeat(MAX_BUILD_IDENTITY_BYTES)
    }

    fn longest_build_id_probe(
        path: &Path,
        _label: &str,
        _session: &ApplicationSession,
        _deadline: Option<&OperationDeadline>,
    ) -> Result<String> {
        assert!(
            fs::read(path).unwrap().starts_with(b"replacement "),
            "the probe reads the staged replacement, not the standing executable"
        );
        Ok(longest_build_id())
    }

    fn unreachable_build_id_probe(
        _path: &Path,
        _label: &str,
        _session: &ApplicationSession,
        _deadline: Option<&OperationDeadline>,
    ) -> Result<String> {
        panic!("a malformed request is refused before any executable is probed");
    }

    assert_eq!(
        MAX_BUILD_IDENTITY_BYTES, 128,
        "the broker, the controller, and this protocol name one bound"
    );
    let fixture = ReplacementFixture::new(&[bundled_application("standing-tool", "standing-tool")]);
    let replacements =
        BTreeMap::from([("standing-tool".to_owned(), fixture.stage("standing-tool"))]);

    let error = fixture
        .replace(
            &replacements,
            &"b".repeat(MAX_BUILD_IDENTITY_BYTES + 1),
            unreachable_build_id_probe,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("build identity"),
        "the rejection names what was malformed: {error:#}"
    );
    assert_eq!(
        dir_count(&fixture.candidates),
        0,
        "an oversized identity stages nothing"
    );

    let registry = fixture
        .replace(&replacements, &longest_build_id(), longest_build_id_probe)
        .unwrap();
    assert_eq!(
        fs::read(&registry.applications["standing-tool"].executable).unwrap(),
        fs::read(&replacements["standing-tool"]).unwrap(),
        "an identity at the bound is a request the broker honours"
    );
    assert_eq!(dir_count(&fixture.candidates), 1);
}

/// Ensures a probed binary's self-reported build ID is validated against protocol bounds before
/// comparison, rejecting unrepresentable answers.
#[test]
fn a_probed_build_identity_is_bounded_exactly_as_the_protocol_bounds_it() {
    let longest = "c".repeat(MAX_BUILD_IDENTITY_BYTES);
    assert_eq!(
        probed_build_identity("standing-tool", format!("{longest}\n").as_bytes()).unwrap(),
        longest,
        "an answer at the bound is the identity it states"
    );
    let overlong = "c".repeat(MAX_BUILD_IDENTITY_BYTES + 1);
    let error =
        probed_build_identity("standing-tool", format!("{overlong}\n").as_bytes()).unwrap_err();
    assert!(
        format!("{error:#}").contains("standing-tool"),
        "the rejection names the application that answered: {error:#}"
    );
    assert!(probed_build_identity("standing-tool", b"unsafe build/identity").is_err());
    assert!(probed_build_identity("standing-tool", b"   \n").is_err());
}

/// Verifies replacement never mutates a running app's directory and retired directories outlive
/// retirement while a child holds a lease so running processes keep their original bytes.
#[test]
fn a_replacement_leaves_a_running_launch_its_own_executable_and_lease() {
    let fixture = ReplacementFixture::new(&[bundled_application("standing-tool", "standing-tool")]);
    let running = fixture.current.applications["standing-tool"].clone();
    let before = file_identity(&running.executable);
    let replacements =
        BTreeMap::from([("standing-tool".to_owned(), fixture.stage("standing-tool"))]);

    let registry = fixture
        .replace_in(
            fixture.root.path(),
            &replacements,
            "requested-build",
            replacement_test_build_id,
        )
        .unwrap();

    assert_eq!(before, file_identity(&running.executable));
    assert_eq!(
        fs::read(&running.executable).unwrap(),
        b"active standing-tool\n"
    );
    assert_ne!(
        registry.applications["standing-tool"].executable,
        running.executable
    );

    let mut retired = vec![fixture.current.directory.clone()];
    let leased = BTreeSet::from([running.registry_directory.clone().unwrap()]);
    cleanup_retired_application_directories(&mut retired, &registry.directory, &leased);
    assert!(running.executable.is_file());
    cleanup_retired_application_directories(&mut retired, &registry.directory, &BTreeSet::new());
    assert!(!fixture.current.directory.exists());
    assert!(registry.applications["standing-tool"].executable.is_file());
}

#[test]
fn a_root_owned_snapshot_inode_is_reused_by_the_active_registry() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("snapshot-mutator");
    let target = root.path().join("active-mutator");
    write_mode(&source, b"immutable snapshot bytes", 0o500);
    let source_before = file_identity(&source);
    let deadline = OperationDeadline::after(Duration::from_secs(60), "test operation");

    copy_active_application(
        &source,
        &target,
        BundledApplicationOrigin::ReusableSnapshot,
        Some(&deadline),
    )
    .unwrap();

    let active = fs::symlink_metadata(&target).unwrap();
    assert_eq!((active.dev(), active.ino()), source_before);
    assert_eq!(active.permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::read(&target).unwrap(), b"immutable snapshot bytes");
}

#[test]
fn an_independent_registry_clone_keeps_its_inode_and_bytes_after_source_rewrite() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    seeddesk_atomic_file::write(&source, b"before rewrite").unwrap();
    let invoked = std::cell::Cell::new(false);
    copy_active_application_with_cloner(
        &source,
        &target,
        BundledApplicationOrigin::IndependentSource,
        None,
        |input, target, _| {
            invoked.set(true);
            // Model FICLONE's independent-inode contract deterministically,
            // including on a fixture filesystem without clone support.
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)?;
            Ok(std::io::copy(&mut input.try_clone()?, &mut output)?)
        },
        |_| Ok(u64::MAX),
    )
    .unwrap();
    assert!(invoked.get());
    assert_ne!(
        fs::metadata(&source).unwrap().ino(),
        fs::metadata(&target).unwrap().ino()
    );
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o755
    );
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&source)
        .unwrap()
        .write_all(b"after rewrite")
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"before rewrite");
}

#[test]
fn each_clone_refusal_uses_the_same_exclusive_bounded_registry_copier() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    seeddesk_atomic_file::write(&source, b"bounded fallback bytes").unwrap();
    for errno in [
        libc::EOPNOTSUPP,
        libc::EXDEV,
        libc::EINVAL,
        libc::EPERM,
        libc::EIO,
    ] {
        let target = root.path().join(errno.to_string());
        copy_active_application_with_cloner(
            &source,
            &target,
            BundledApplicationOrigin::IndependentSource,
            None,
            |_, _, _| Err(std::io::Error::from_raw_os_error(errno).into()),
            |_| Ok(u64::MAX),
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"bounded fallback bytes");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    let existing = root.path().join("existing");
    seeddesk_atomic_file::write(&existing, b"kept existing bytes").unwrap();
    assert!(copy_active_application_with_cloner(
        &source,
        &existing,
        BundledApplicationOrigin::IndependentSource,
        None,
        |_, _, _| Err(std::io::Error::from_raw_os_error(libc::EEXIST).into()),
        |_| Ok(u64::MAX),
    )
    .is_err());
    assert_eq!(fs::read(&existing).unwrap(), b"kept existing bytes");
}

#[test]
fn a_failed_byte_copy_is_marked_as_no_room_only_when_the_folder_lacks_room() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let source_bytes = b"program bytes the folder cannot hold";
    seeddesk_atomic_file::write(&source, source_bytes).unwrap();
    // The byte copy refuses an existing target, so it fails here whatever
    // room the fixture filesystem has.
    let target = root.path().join("existing");
    seeddesk_atomic_file::write(&target, b"kept").unwrap();
    let copy = |free: u64| {
        copy_active_application_with_cloner(
            &source,
            &target,
            BundledApplicationOrigin::IndependentSource,
            None,
            |_, _, _| Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP).into()),
            |folder| {
                assert_eq!(folder, root.path());
                Ok(free)
            },
        )
        .unwrap_err()
    };
    let full = copy(source_bytes.len() as u64 - 1);
    assert_eq!(
        full.downcast_ref::<NoRoomForActiveCopy>()
            .map(|marker| marker.needed_bytes),
        Some(source_bytes.len() as u64)
    );
    let roomy = copy(source_bytes.len() as u64);
    assert!(roomy.downcast_ref::<NoRoomForActiveCopy>().is_none());
    assert_eq!(fs::read(&target).unwrap(), b"kept");
}

#[test]
fn a_start_ends_for_room_only_on_a_full_disk_quota_or_the_copy_marker() {
    let initial = tempfile::tempdir().unwrap();
    for (name, length) in [("one", 1024 * 1024), ("two", 1)] {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(initial.path().join(name))
            .unwrap();
        file.set_len(length).unwrap();
    }
    fs::create_dir(initial.path().join("folder")).unwrap();
    let full = |error: anyhow::Error| {
        start_error_for_room(error.context("start the broker"), initial.path())
    };
    for error in [
        anyhow::Error::from(io::Error::from_raw_os_error(libc::ENOSPC)).context("copy"),
        anyhow::Error::from(io::Error::from_raw_os_error(libc::EDQUOT)).context("copy"),
        anyhow::anyhow!("dd failed").context(NoRoomForActiveCopy { needed_bytes: 9 }),
    ] {
        let ended = full(error).context("the broker ended");
        assert!(start_failed_for_room(&ended), "{ended:#}");
        assert_eq!(ended.downcast_ref::<NoRoomToStart>().unwrap().needed_mib, 2);
        assert!(format!("{ended:#}").contains(
            "The disk that holds your home folder is full: SeedDesk needs about 2 MiB free to start."
        ));
    }
    for error in [
        anyhow::Error::from(io::Error::from_raw_os_error(libc::EACCES)).context("copy"),
        anyhow::anyhow!("an unrelated failure"),
    ] {
        assert!(!start_failed_for_room(
            &full(error).context("the broker ended")
        ));
    }
}

#[test]
fn a_clone_that_exceeds_the_artifact_limit_is_still_refused() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    seeddesk_atomic_file::write(&source, b"small source").unwrap();
    let error = copy_active_application_with_cloner(
        &source,
        &target,
        BundledApplicationOrigin::IndependentSource,
        None,
        |_, target, _| {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)?;
            file.set_len(MAX_GENERATION_ARTIFACT_BYTES + 1)?;
            Ok(MAX_GENERATION_ARTIFACT_BYTES + 1)
        },
        |_| Ok(u64::MAX),
    )
    .unwrap_err();
    assert!(error.to_string().contains("grew beyond"));
}

#[test]
fn a_user_staged_application_gets_a_private_active_inode() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("staged-mutator");
    let target = root.path().join("active-mutator");
    write_mode(&source, b"staged bytes", 0o500);
    let source_before = file_identity(&source);

    copy_active_application(
        &source,
        &target,
        BundledApplicationOrigin::IndependentSource,
        None,
    )
    .unwrap();

    let active = fs::symlink_metadata(&target).unwrap();
    assert_ne!(
        (active.dev(), active.ino()),
        source_before,
        "same-filesystem staging still needs a private active inode"
    );
    assert_eq!(active.permissions().mode() & 0o777, 0o755);
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    seeddesk_atomic_file::write(&source, b"mutated staged bytes").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"staged bytes");
}

#[test]
fn application_values_expand_only_declared_host_paths() {
    let expanded = expand_application_value(
        &ApplicationValue::SessionHome {
            prefix: "before:".to_owned(),
            suffix: ":after".to_owned(),
        },
        Path::new("/home/person"),
        Path::new("/workspace"),
        &BTreeMap::new(),
    );
    assert_eq!(expanded, OsString::from("before:/home/person:after"));
}

#[test]
fn a_registry_identity_reads_the_held_build_section_without_executing_the_image() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("stamped");
    // This minimal ELF has no program headers or entry point: execution
    // cannot answer an identity, but the authoritative section can.
    write_mode(
        &executable,
        crate::build_identity::stamped_executable_image("fixture-build"),
        0o755,
    );
    assert_eq!(
        executable_build_id(&executable, "fixture", &test_session(), None).unwrap(),
        "fixture-build"
    );
    let catalog = directory.path().join(REPOSITORY_CATALOG_ARTIFACT);
    write_mode(
        &catalog,
        crate::build_identity::stamped_executable_image("another-build"),
        0o755,
    );
    let active = tempfile::tempdir().unwrap();
    let manifest = test_manifest(
        "another-build",
        vec![bundled_application("fixture", "stamped")],
    );
    let error = prepare_application_registry(
        &manifest,
        &empty_repository_catalog("another-build"),
        directory.path(),
        BundledApplicationOrigin::IndependentSource,
        active.path(),
        &test_session(),
        None,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("fixture-build"), "{error:#}");
    assert!(format!("{error:#}").contains("another-build"), "{error:#}");
    assert_eq!(dir_count(active.path()), 0);
    let alias = directory.path().join("alias");
    std::os::unix::fs::symlink(&executable, &alias).unwrap();
    assert!(executable_build_id(&alias, "alias", &test_session(), None).is_err());
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(executable_build_id(&executable, "fixture", &test_session(), None).is_err());
}

#[test]
fn an_invalid_or_unidentified_build_section_cannot_fall_back_to_an_executable_probe() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("stamped");
    for identity in [
        crate::build_identity::UNIDENTIFIED_BUILD_ID,
        "unsafe/identity",
    ] {
        write_mode(
            &executable,
            crate::build_identity::stamped_executable_image(identity),
            0o755,
        );
        let error = executable_build_id(&executable, "fixture", &test_session(), None).unwrap_err();
        assert!(format!("{error:#}").contains("unidentified"), "{error:#}");
    }
    let mut malformed = crate::build_identity::stamped_executable_image("fixture-build");
    let marker = b"SEEDDESK_BUILD_ID_SLOT_V1";
    let offset = malformed
        .windows(marker.len())
        .position(|bytes| bytes == marker)
        .unwrap();
    malformed[offset] = b'x';
    write_mode(&executable, &malformed, 0o755);
    let error = executable_build_id(&executable, "fixture", &test_session(), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("does not begin with the marker"),
        "{error:#}"
    );

    // Add a second complete slot to the minimal ELF's final section.
    // Conflicting stamps are an error, never a reason to run a fallback.
    let mut conflicting = crate::build_identity::stamped_executable_image("fixture-build");
    let table = usize::try_from(u64::from_le_bytes(
        conflicting[0x28..0x30].try_into().unwrap(),
    ))
    .unwrap();
    let slot_bytes = crate::build_identity::BUILD_ID_SLOT_BYTES;
    let mut second = conflicting[offset..offset + slot_bytes].to_vec();
    let field = &mut second[crate::build_identity::BUILD_ID_SLOT_MARKER_BYTES..];
    field.fill(0);
    field[..12].copy_from_slice(b"second-build");
    drop(conflicting.splice(table..table, second));
    let table = table + slot_bytes;
    conflicting[0x28..0x30].copy_from_slice(&u64::try_from(table).unwrap().to_le_bytes());
    let size = table + 2 * 64 + 0x20;
    conflicting[size..size + 8]
        .copy_from_slice(&u64::try_from(2 * slot_bytes).unwrap().to_le_bytes());
    write_mode(&executable, &conflicting, 0o755);
    let error = executable_build_id(&executable, "fixture", &test_session(), None).unwrap_err();
    assert!(format!("{error:#}").contains("slots disagree"), "{error:#}");
}

#[test]
fn an_executable_without_a_build_section_is_refused_without_being_run() {
    let directory = tempfile::tempdir().unwrap();
    let ran = directory.path().join("ran");
    let script = directory.path().join("script");
    seeddesk_test_seal::descriptors::write_executable(
        &script,
        format!(
            "#!/bin/sh\n: > '{}'\nprintf 'protocol-build\\n'\n",
            ran.display()
        )
        .as_bytes(),
    )
    .unwrap();
    // A well-formed ELF image whose sections name no slot, and one with no
    // section headers at all: neither can say which build it is.
    let mut unslotted = crate::build_identity::stamped_executable_image("fixture-build");
    let name = crate::build_identity::BUILD_ID_SLOT_SECTION.as_bytes();
    let at = unslotted
        .windows(name.len())
        .position(|bytes| bytes == name)
        .unwrap();
    unslotted[at + 1] = b'X';
    let mut headerless = crate::build_identity::stamped_executable_image("fixture-build");
    headerless[0x28..0x30].fill(0);
    let unslotted_path = directory.path().join("unslotted");
    let headerless_path = directory.path().join("headerless");
    for (path, image) in [(&unslotted_path, unslotted), (&headerless_path, headerless)] {
        seeddesk_test_seal::descriptors::write_executable(path, &image).unwrap();
    }
    for executable in [&script, &unslotted_path, &headerless_path] {
        let error = executable_build_id(executable, "payload", &test_session(), None).unwrap_err();
        assert!(
            format!("{error:#}").contains("reserves no build identity slot"),
            "{error:#}"
        );
    }
    assert!(
        !ran.exists(),
        "the slotless script was run to ask its build"
    );
}

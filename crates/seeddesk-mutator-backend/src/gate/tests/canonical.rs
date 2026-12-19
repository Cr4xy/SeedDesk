use super::*;

#[track_caller]
fn retain_full_canonical_outputs(
    common_git_directory: &Path,
    release: &Path,
    head: &str,
) -> seeddesk_core::canonical_build::CanonicalBuildProof {
    write_test_release_outputs_at(release);
    retain_canonical_build(common_git_directory, release, head, &GateScope::Full).unwrap()
}

#[track_caller]
fn write_catalog_executable(path: &Path, catalog: &RepositoryCatalog) {
    write_file_with_mode(
        path,
        seeddesk_core::canonical_build::repository_catalog_executable_bytes(catalog).unwrap(),
        0o700,
    );
}

#[track_caller]
fn assert_composed_example_app_bundle(
    workspace: &ChatWorkspace,
    artifacts: &ProtectedArtifactDirectory,
    head: &str,
) {
    assert_composed_runtime_identity(workspace, artifacts, head);
    assert!(vm_controller::artifact_names(&artifacts.pinned_path())
        .unwrap()
        .contains(&"seeddesk-app-example-app".to_owned()));
    // This assertion reads the generated catalog through its executable
    // and inherited descriptor. It checks composition, not query latency.
    let composed =
        read_baseline_repository_catalog_with_timeout(artifacts, TEST_LOADED_PROCESS_DEADLINE)
            .unwrap();
    assert_eq!(composed.build_id, head);
    assert_eq!(
        composed
            .applications
            .iter()
            .map(|application| application.id.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["example-app", "existing-app"])
    );
}

#[test]
fn broker_start_recovers_an_untouched_chat_after_the_proof_appears() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 80).unwrap();
    assert!(!workspace.build_proof_path.exists());
    let head = git_head(&repository);
    drop(retain_full_canonical_outputs(
        &workspace.common_git_directory,
        &temporary.path().join("late-accepted-release"),
        &head,
    ));

    let broker = ChatBuildBroker::start(&workspace, 80).unwrap();
    let state = broker.build_state();
    assert_eq!(
        state.attestation.as_ref(),
        Some(&BuildReceipt::gated(&head, GateScope::Full))
    );
    assert!(state.protected_artifacts.is_some());
}

#[test]
fn broker_start_never_imports_a_canonical_proof_into_a_dirty_chat() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 81).unwrap();
    let head = git_head(&repository);
    drop(retain_full_canonical_outputs(
        &workspace.common_git_directory,
        &temporary.path().join("dirty-chat-accepted-release"),
        &head,
    ));
    seeddesk_atomic_file::write(workspace.path.join("uncommitted"), "private edit\n").unwrap();

    let broker = ChatBuildBroker::start(&workspace, 81).unwrap();
    assert_no_broker_acceptance(&broker, &workspace);
}

/// Runtimes stored by `run-fast` or restarts lack gate acceptance, so a new chat at that commit
/// must still require its own gate.
#[test]
fn a_new_chat_never_inherits_a_build_no_gate_accepted() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 83).unwrap();
    let head = git_head(&repository);
    let release = temporary.path().join("ungated-canonical-release");
    write_test_release_outputs_at(&release);
    drop(
        seeddesk_core::canonical_build::retain_ungated_canonical_build(
            &workspace.common_git_directory,
            &release,
            &head,
        )
        .unwrap(),
    );

    let broker = ChatBuildBroker::start(&workspace, 83).unwrap();
    assert_no_broker_acceptance(&broker, &workspace);
    assert!(
        restore_vm_baseline(&workspace).unwrap().is_none(),
        "a chat with no inherited proof copies no VM baseline either"
    );

    // The same commit, once a gate has accepted it, is inherited as it always
    // was: the refusal is about what the entry says, not about these bytes.
    drop(
        retain_canonical_build(
            &workspace.common_git_directory,
            &release,
            &head,
            &GateScope::Full,
        )
        .unwrap(),
    );
    let accepted = ChatWorkspace::create(&repository, 84).unwrap();
    let broker = ChatBuildBroker::start(&accepted, 84).unwrap();
    assert_eq!(
        broker.build_state().attestation.as_ref(),
        Some(&BuildReceipt::gated(&head, GateScope::Full))
    );
}

#[test]
fn canonical_inheritance_links_immutable_artifacts_into_both_chat_stores() {
    let (temporary, repository) = test_repository();
    let head = git_head(&repository);
    let release = temporary.path().join("linked-canonical-release");
    shared_seeddesk_state_directory(&repository.join(".git")).unwrap();
    let retained = retain_full_canonical_outputs(&repository.join(".git"), &release, &head);
    let retained_desktop = retained
        .artifact_paths()
        .unwrap()
        .into_iter()
        .find(|(name, _)| name == "seeddesk-desktop")
        .unwrap()
        .1;
    let retained_metadata = fs::symlink_metadata(&retained_desktop).unwrap();

    let workspace = ChatWorkspace::create(&repository, 82).unwrap();
    let (_, inherited) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the chat inherits canonical acceptance");
    let (_, baseline) = restore_vm_baseline(&workspace)
        .unwrap()
        .expect("the chat keeps an independent VM baseline");
    let inherited_desktop = inherited.pinned_path().join("seeddesk-desktop");
    let baseline_desktop = baseline.pinned_path().join("seeddesk-desktop");
    for path in [&inherited_desktop, &baseline_desktop] {
        let metadata = fs::symlink_metadata(path).unwrap();
        assert_eq!(metadata.dev(), retained_metadata.dev());
        assert_eq!(metadata.ino(), retained_metadata.ino());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o500);
    }
    assert!(
        fs::symlink_metadata(&baseline_desktop).unwrap().nlink() >= 3,
        "the canonical proof, inherited proof, and VM baseline share immutable bytes"
    );

    drop(retained);
    seeddesk_core::canonical_build::prune_canonical_builds(
        &repository.join(".git"),
        &"f".repeat(40),
    )
    .unwrap();
    assert!(seeddesk_core::canonical_build::CanonicalBuildProof::open(
        &repository.join(".git"),
        &head
    )
    .unwrap()
    .is_none());
    assert_eq!(fs::read(&inherited_desktop).unwrap(), b"desktop");
    assert_eq!(fs::read(&baseline_desktop).unwrap(), b"desktop");
}

#[test]
fn mutable_build_outputs_are_not_inherited_without_a_retained_proof() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 78).unwrap();
    let head = git_head(&repository);
    let release = repository.join("target/release");
    write_test_release_outputs_at(&release);
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let integration = shared.join(MERGE_MANAGER_INTEGRATION_WORKTREE);
    fs::create_dir_all(integration.parent().unwrap()).unwrap();
    run_git(
        &repository,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            integration.to_str().unwrap(),
            &head,
        ],
    );
    write_test_release_outputs_at(&integration.join("target/release"));
    assert!(
        inherit_canonical_build(&workspace).unwrap().is_none(),
        "mutable output at the exact commit is not retained acceptance evidence"
    );
    assert!(
        !workspace.build_proof_path.exists(),
        "missing retained acceptance must leave the chat unattested"
    );
}

/// Fixture: canonical baseline retains `existing-app`; new chat adds `example-app` and installs a
/// fake `make TARGET` running `checks` and writing payloads/catalog into `catalog_directory`.
fn chat_adding_an_app_over_a_canonical_baseline(
    temporary: &TempDir,
    repository: &Path,
    chat_id: u64,
    target: &str,
    catalog_directory: &str,
    checks: &str,
) -> (ChatWorkspace, String) {
    let script = r#"#!/bin/sh
set -eu
CHECKS
head=$(/usr/bin/git rev-parse HEAD)
mkdir -p target/release CATALOG_DIRECTORY
cat >target/release/seeddesk-app-example-app <<EOF # atomic-write: exempt read after the fixture gate exits
#!/bin/sh
test \"\$#\" -eq 1
test \"\$1\" = --seeddesk-build-id
printf '%s\\n' '$head'
EOF
chmod 0500 target/release/seeddesk-app-example-app
printf '%s\n' "{\"applications\":[{\"artifact\":\"app-example-app\",\"background\":false,\"command_argv\":false,\"description\":\"Changed in this chat\",\"height\":480,\"icon_png\":\"\",\"id\":\"example-app\",\"keywords\":[],\"noninteractive\":false,\"open_path\":false,\"title\":\"Example App\",\"width\":640,\"xwayland\":false}],\"build_id\":\"$head\",\"schema\":CATALOG_SCHEMA}" >CATALOG_DIRECTORY/catalog.json # atomic-write: exempt read after the fixture gate exits
echo direct-app-gate
"#
    .replace("CATALOG_DIRECTORY", catalog_directory)
    .replace("CHECKS", checks);
    // The catalog this stand-in writes has to be one the Mutator would really
    // accept, so its schema is the repository's own rather than a number that
    // stops being current the next time the document's shape changes.
    install_fake_gate_script(
        repository,
        "fake-app-build.sh",
        &script,
        &format!("{target}:\n\t./fake-app-build.sh\n"),
        "add fixture app gate",
    );
    let base_head = crate::test_git::git_head(repository);
    let base_head = base_head.as_str();
    let release = temporary.path().join("canonical-release");
    write_test_release_outputs_at(&release);
    fs::rename(
        release.join("seeddesk-app-future"),
        release.join("seeddesk-app-existing-app"),
    )
    .unwrap();
    for entry in fs::read_dir(&release).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name != "seeddesk-app-catalog" && name != "Xwayland" && name != "sdscheduler" {
            seeddesk_atomic_file::write(
                entry.path(),
                stamped_runtime_fixture(base_head, name.to_str().unwrap()),
            )
            .unwrap();
        }
    }
    let base_catalog = serde_json::to_string(&RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: base_head.to_owned(),
        applications: vec![lab_fixture_application(
            "existing-app",
            "Existing App",
            None,
        )],
    })
    .unwrap();
    write_file_with_mode(
        &release.join("seeddesk-app-catalog"),
        format!(
            "#!/bin/sh\nset -eu\ntest \"$#\" -eq 1\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' '{base_head}' ;;\n  --seeddesk-app-catalog) printf '%s\\n' '{base_catalog}' ;;\n  *) exit 2 ;;\nesac\n"
        ),
        0o700,
    );
    shared_seeddesk_state_directory(&repository.join(".git")).unwrap();
    drop(
        seeddesk_core::canonical_build::retain_canonical_build(
            &repository.join(".git"),
            &release,
            base_head,
            &GateScope::Full,
        )
        .unwrap(),
    );

    let workspace = ChatWorkspace::create(repository, chat_id).unwrap();
    assert!(workspace.build_proof_path.exists());
    assert!(workspace.vm_baseline_path.exists());
    let head = commit_repo_file(
        &workspace.path,
        "apps/example-app/seeddesk-app.toml",
        "fixture app manifest\n",
        "add example app",
    );
    (workspace, head)
}

fn stamped_runtime_fixture(head: &str, name: &str) -> Vec<u8> {
    let mut image = seeddesk_core::build_identity::stamped_executable_image(head);
    // Code/data outside the slots must remain byte-for-byte identical.
    image.extend_from_slice(name.as_bytes());
    image
}

fn assert_composed_runtime_identity(
    workspace: &ChatWorkspace,
    artifacts: &ProtectedArtifactDirectory,
    head: &str,
) {
    let (receipt, baseline) = restore_vm_baseline(workspace).unwrap().unwrap();
    for entry in fs::read_dir(baseline.pinned_path()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == BUILD_PROOF_RECEIPT_NAME || name == "seeddesk-app-catalog" {
            continue;
        }
        let retained = artifacts.pinned_path().join(&name);
        if name == "Xwayland" || name == "sdscheduler" {
            assert_eq!(
                fs::metadata(&retained).unwrap().ino(),
                entry.metadata().unwrap().ino(),
                "an executable without a build stamp still shares its immutable inode"
            );
            continue;
        }
        let name = name.to_str().unwrap();
        assert_eq!(
            fs::read(&retained).unwrap(),
            stamped_runtime_fixture(head, name)
        );
        assert_eq!(
            fs::read(entry.path()).unwrap(),
            stamped_runtime_fixture(&receipt.runtime_head_oid, name),
            "composition must never change the copied canonical baseline"
        );
        assert_ne!(
            fs::metadata(&retained).unwrap().ino(),
            entry.metadata().unwrap().ino()
        );
    }
}

#[test]
fn a_new_chat_composes_accepted_app_changes_over_its_canonical_vm_baseline() {
    let (temporary, repository) = test_repository();
    let (workspace, head) = chat_adding_an_app_over_a_canonical_baseline(
        &temporary,
        &repository,
        176,
        "check",
        "target/seeddesk-app-preview-catalog/seeddesk-app-catalog",
        "",
    );

    let broker = ChatBuildBroker::start(&workspace, 176).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    assert_broker_success(raw_status, &stdout, &stderr);
    let state = broker.build_state();
    let receipt = state.attestation.as_ref().unwrap();
    let artifacts = state.protected_artifacts.as_ref().unwrap();
    assert_eq!(receipt.head_oid, head);
    assert!(receipt.gate_scope().is_some_and(GateScope::is_apps));
    assert!(accepted_proof_is_bootable(receipt, artifacts));
    assert_composed_example_app_bundle(&workspace, artifacts, &head);
    drop(state);
    drop(broker);

    let (restored_receipt, restored) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the accepted composed VM bundle survives a Mutator restart");
    assert_eq!(restored_receipt.head_oid, head);
    assert!(accepted_proof_is_bootable(&restored_receipt, &restored));
    assert_composed_runtime_identity(&workspace, &restored, &head);
    assert!(workspace.vm_baseline_path.exists());
}

/// App-only `make vm-build` builds only the changed app over the canonical baseline with restamped
/// stable executables, no fault twins, no acceptance receipt, and an untouched preview catalog.
#[test]
fn a_vm_build_of_an_app_change_composes_over_the_baseline_and_accepts_nothing() {
    let (temporary, repository) = test_repository();
    let (workspace, head) = chat_adding_an_app_over_a_canonical_baseline(
        &temporary,
        &repository,
        177,
        "vm-build",
        "target/seeddesk-app-lab-catalog/seeddesk-app-catalog",
        r#"test "${SEEDDESK_VM_BUILD_HAND_OVER:-}" = "apps example-app" || { echo "asked for ${SEEDDESK_VM_BUILD_HAND_OVER:-nothing}" >&2; exit 9; }
test -n "${SEEDDESK_COMPONENT_STORE:-}" || { echo "no runtime component store" >&2; exit 9; }
test -z "${SEEDDESK_PROOF_STORE:-}" || { echo "shown the proof store" >&2; exit 9; }"#,
    );
    assert_eq!(
        vm_lab_composition(&workspace, &workspace.inspect().unwrap()),
        PreviewScope::registry(["example-app".to_owned()]).unwrap()
    );

    let broker = ChatBuildBroker::start(&workspace, 177).unwrap();
    let (raw_status, stdout, stderr) = run_broker_request(
        &broker,
        AuthenticatedBuildRequest::plain(BuildRequestKind::VmLab { fault_twins: false }),
    );
    assert_broker_success(raw_status, &stdout, &stderr);
    let state = broker.build_state();
    assert!(
        state
            .attestation
            .as_ref()
            .is_none_or(|receipt| receipt.head_oid != head),
        "a diagnostic bundle never attests its revision"
    );
    let (receipt, artifacts) = state.lab_bundle.as_ref().unwrap();
    assert_eq!(
        receipt,
        &VmLabReceipt {
            head_oid: head.clone(),
            accepted: false
        }
    );
    assert!(
        !vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path()),
        "a bundle composed over the baseline carries no fault twins"
    );
    assert_composed_example_app_bundle(&workspace, artifacts, &head);
    assert!(!workspace.path.join(APP_PREVIEW_CATALOG_RELATIVE).exists());
    drop(state);
    drop(broker);

    let (restored, _) = restore_vm_lab_bundle(&workspace)
        .unwrap()
        .expect("the composed diagnostic bundle survives a Mutator restart");
    assert!(!restored.accepted);
    assert_eq!(
        inspect_build_readiness(&workspace, &head, None),
        BuildReadiness::Required,
        "a diagnostic bundle never makes Try or Merge ready"
    );
}

/// Fault twins exist only in the complete runtime, so asking for them asks
/// for it even where composing over the baseline would do; so does any range
/// that changes more than applications.
#[test]
fn fault_twins_or_a_stable_change_build_the_complete_runtime() {
    let (temporary, repository) = test_repository();
    let (workspace, _) = chat_adding_an_app_over_a_canonical_baseline(
        &temporary,
        &repository,
        178,
        "vm-build",
        "target/seeddesk-app-lab-catalog/seeddesk-app-catalog",
        "",
    );
    let (_, composed, _) = prepare_brokered_vm_lab_build(&workspace, false).unwrap();
    assert_eq!(
        composed,
        PreviewScope::registry(["example-app".to_owned()]).unwrap()
    );
    assert_eq!(composed.hand_over(), "apps example-app");
    let (_, complete, _) = prepare_brokered_vm_lab_build(&workspace, true).unwrap();
    assert_eq!(complete, PreviewScope::Bundle);
    assert_eq!(complete.hand_over(), "runtime");

    commit_repo_file(
        &workspace.path,
        "src.rs",
        "fn changed() {}\n",
        "change a stable source",
    );
    let (_, stable, _) = prepare_brokered_vm_lab_build(&workspace, false).unwrap();
    assert_eq!(stable, PreviewScope::Bundle);
}

/// An app-only landing keeps the complete runtime its gate handed over, under
/// the scope of the range it judged, and a pristine chat at the landed commit
/// inherits it like any other kept runtime.
#[test]
fn a_new_chat_inherits_the_runtime_an_app_only_landing_kept() {
    let (temporary, repository) = test_repository();
    let base = git_head(&repository);
    let release = temporary.path().join("canonical-app-release");
    write_test_release_outputs_at(&release);
    fs::remove_file(release.join("seeddesk-app-future")).unwrap();
    let base_catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: base.clone(),
        applications: Vec::new(),
    };
    write_catalog_executable(&release.join("seeddesk-app-catalog"), &base_catalog);
    shared_seeddesk_state_directory(&repository.join(".git")).unwrap();
    drop(
        seeddesk_core::canonical_build::retain_canonical_build(
            &repository.join(".git"),
            &release,
            &base,
            &GateScope::Full,
        )
        .unwrap(),
    );

    let head = commit_repo_file(
        &repository,
        "apps/example-app/seeddesk-app.toml",
        "fixture app\n",
        "land canonical app",
    );
    write_file_with_mode(
        &release.join("seeddesk-app-example-app"),
        "#!/bin/sh\nexit 0\n",
        0o700,
    );
    let full_catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: head.clone(),
        applications: vec![lab_fixture_application("example-app", "Example App", None)],
    };
    write_catalog_executable(&release.join("seeddesk-app-catalog"), &full_catalog);
    let scope = GateScope::apps(["example-app".to_owned()]).unwrap();
    drop(
        seeddesk_core::canonical_build::retain_canonical_build(
            &repository.join(".git"),
            &release,
            &head,
            &scope,
        )
        .unwrap(),
    );
    seeddesk_core::canonical_build::prune_canonical_builds(&repository.join(".git"), &head)
        .unwrap();

    let workspace = ChatWorkspace::create(&repository, 177).unwrap();
    let (receipt, artifacts) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the pristine chat inherits the runtime the app-only landing kept");
    assert_eq!(receipt.gate_scope(), Some(&scope));
    assert!(accepted_proof_is_bootable(&receipt, &artifacts));
    assert!(workspace.vm_baseline_path.exists());
}

fn lab_fixture_application(
    identifier: &str,
    title: &str,
    repository: Option<&str>,
) -> seeddesk_core::desktop_protocol::RepositoryApplication {
    seeddesk_core::desktop_protocol::RepositoryApplication {
        id: identifier.to_owned(),
        repository: repository.map(ToOwned::to_owned),
        title: title.to_owned(),
        description: format!("{title} fixture"),
        keywords: Vec::new(),
        locales: Default::default(),
        artifact: format!("app-{identifier}"),
        icon_png: Vec::new(),
        width: 640,
        height: 480,
        background: false,
        open_path: false,
        command_argv: false,
        xwayland: false,
        type_ahead: false,
        noninteractive: false,
        unlisted: false,
        open_types: Vec::new(),
        open_extensions: Vec::new(),
        places: Vec::new(),
        capabilities: Default::default(),
    }
}

/// Fixture: builds a lab bundle (`bundle_build`) with SeedDesk's `existing-app` and `lamp` plus
/// staged asset-repo `our-apps` (`clock` and shadowing `lamp`) at `repository_build`.
fn lab_bundle_with_staged_repository_apps(
    temporary: &TempDir,
    bundle_build: &str,
    repository_build: &str,
) -> (ProtectedArtifactDirectory, PathBuf) {
    let lab = ProtectedArtifactDirectory::create(temporary.path().join("lab")).unwrap();
    let sources = temporary.path().join("bundle-sources");
    for name in ["seeddesk-app-existing-app", "seeddesk-app-lamp"] {
        let source = sources.join(name);
        write_file_with_mode(&source, stamped_runtime_fixture(bundle_build, name), 0o755);
        lab.store(OsStr::new(name), &source).unwrap();
    }
    let catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: bundle_build.to_owned(),
        applications: vec![
            lab_fixture_application("existing-app", "Existing App", None),
            lab_fixture_application("lamp", "Lamp", None),
        ],
    };
    lab.store_bytes(
        OsStr::new("seeddesk-app-catalog"),
        &seeddesk_core::canonical_build::repository_catalog_executable_bytes(&catalog).unwrap(),
    )
    .unwrap();

    let checkout = temporary.path().join("checkout");
    let staged = checkout.join(crate::gate::artifacts::canonical::VM_LAB_REPOSITORY_APPS_RELATIVE);
    for name in ["seeddesk-app-clock", "seeddesk-app-lamp"] {
        write_file_with_mode(
            &staged.join("release").join(name),
            stamped_runtime_fixture(repository_build, &format!("our-apps {name}")),
            0o755,
        );
    }
    let repository_catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: repository_build.to_owned(),
        applications: vec![
            lab_fixture_application("clock", "Clock", Some("our-apps")),
            lab_fixture_application("lamp", "Our Lamp", Some("our-apps")),
        ],
    };
    write_repo_file(
        &staged,
        &format!("seeddesk-app-preview-catalog/builds/{repository_build}.json"),
        serde_json::to_vec(&repository_catalog).unwrap(),
    );
    (lab, checkout)
}

/// A VM lab installs a single build ID, so opened asset-repo apps join the bundle restamped to the
/// bundle's build, shadowing colliding SeedDesk apps and listed under their repository.
#[test]
fn a_vm_lab_bundle_carries_the_opened_repositories_apps_under_its_own_build() {
    use crate::gate::artifacts::canonical::{
        lay_repository_apps_over_vm_lab_with_timeout, LabRepositoryApps,
    };
    let temporary = tempfile::tempdir().unwrap();
    let bundle_build = "b".repeat(40);
    let repository_build = "c".repeat(40);
    let (lab, checkout) =
        lab_bundle_with_staged_repository_apps(&temporary, &bundle_build, &repository_build);

    lay_repository_apps_over_vm_lab_with_timeout(
        &checkout,
        &lab,
        &[LabRepositoryApps {
            repository: "our-apps".to_owned(),
            head_oid: repository_build.clone(),
            application_ids: vec!["clock".to_owned(), "lamp".to_owned()],
        }],
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();

    let catalog =
        read_baseline_repository_catalog_with_timeout(&lab, TEST_LOADED_PROCESS_DEADLINE).unwrap();
    assert_eq!(catalog.build_id, bundle_build);
    assert_eq!(
        catalog
            .applications
            .iter()
            .map(|application| (
                application.id.as_str(),
                application.title.as_str(),
                application.repository.as_deref()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("clock", "Clock", Some("our-apps")),
            ("existing-app", "Existing App", None),
            ("lamp", "Our Lamp", Some("our-apps")),
        ]
    );
    for name in ["seeddesk-app-clock", "seeddesk-app-lamp"] {
        let carried = lab.pinned_path().join(name);
        assert_eq!(
            fs::read(&carried).unwrap(),
            stamped_runtime_fixture(&bundle_build, &format!("our-apps {name}")),
            "{name} carries the repository's bytes under the bundle's build"
        );
        assert_eq!(fs::metadata(&carried).unwrap().mode() & 0o777, 0o500);
    }
    assert_eq!(
        fs::read(lab.pinned_path().join("seeddesk-app-existing-app")).unwrap(),
        stamped_runtime_fixture(&bundle_build, "seeddesk-app-existing-app"),
        "SeedDesk's own apps are left as the bundle had them"
    );

    // A bundle for a chat with no asset repository open is left alone.
    let catalog_before = fs::read(lab.pinned_path().join("seeddesk-app-catalog")).unwrap();
    lay_repository_apps_over_vm_lab_with_timeout(
        &checkout,
        &lab,
        &[],
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();
    assert_eq!(
        fs::read(lab.pinned_path().join("seeddesk-app-catalog")).unwrap(),
        catalog_before
    );
}

/// What the build staged has to be exactly what the chat's worktrees hold at
/// the commits the bundle was asked for; anything else is refused before the
/// bundle changes.
#[test]
fn a_vm_lab_bundle_refuses_repository_apps_other_than_its_worktrees_hold() {
    use crate::gate::artifacts::canonical::{
        lay_repository_apps_over_vm_lab_with_timeout, LabRepositoryApps,
    };
    let temporary = tempfile::tempdir().unwrap();
    let bundle_build = "b".repeat(40);
    let repository_build = "c".repeat(40);
    let (lab, checkout) =
        lab_bundle_with_staged_repository_apps(&temporary, &bundle_build, &repository_build);
    let catalog_before = fs::read(lab.pinned_path().join("seeddesk-app-catalog")).unwrap();
    let lamp_before = fs::read(lab.pinned_path().join("seeddesk-app-lamp")).unwrap();

    let refusal = lay_repository_apps_over_vm_lab_with_timeout(
        &checkout,
        &lab,
        &[LabRepositoryApps {
            repository: "our-apps".to_owned(),
            head_oid: repository_build.clone(),
            application_ids: vec!["clock".to_owned(), "gone".to_owned(), "lamp".to_owned()],
        }],
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap_err();
    assert!(
        format!("{refusal:#}").contains("not staged: gone; not asked for: none"),
        "{refusal:#}"
    );

    // Apps staged for an earlier commit of the worktree are not this one's.
    let refusal = lay_repository_apps_over_vm_lab_with_timeout(
        &checkout,
        &lab,
        &[LabRepositoryApps {
            repository: "our-apps".to_owned(),
            head_oid: "d".repeat(40),
            application_ids: vec!["clock".to_owned(), "lamp".to_owned()],
        }],
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap_err();
    assert!(
        format!("{refusal:#}").contains("the staged apps of the asset repository our-apps"),
        "{refusal:#}"
    );

    assert_eq!(
        fs::read(lab.pinned_path().join("seeddesk-app-catalog")).unwrap(),
        catalog_before
    );
    assert_eq!(
        fs::read(lab.pinned_path().join("seeddesk-app-lamp")).unwrap(),
        lamp_before
    );
    assert!(!lab.pinned_path().join("seeddesk-app-clock").exists());
}

/// A lab carries every app of every asset repository worktree the chat
/// opened, at its exact commit: an uncommitted change there is refused, as one
/// in SeedDesk's worktree is, and a worktree with no commit has nothing to carry.
#[test]
fn a_vm_lab_carries_every_app_of_each_opened_repository_worktree() {
    use crate::gate::artifacts::canonical::{lab_repository_apps, LabRepositoryApps};
    let temporary = tempfile::tempdir().unwrap();
    let worktree = temporary.path().join("our-apps");
    for directory in ["clock", "lamp", ".hidden", "docs"] {
        fs::create_dir_all(worktree.join(directory)).unwrap();
    }
    for app in ["clock", "lamp", ".hidden"] {
        seeddesk_atomic_file::write(worktree.join(app).join("seeddesk-app.toml"), "").unwrap();
    }
    let work = |head_oid: Option<String>, uncommitted: bool| crate::AppWorktreeWork {
        repository: "our-apps".to_owned(),
        commits: 0,
        uncommitted,
        head_oid,
        base_oid: None,
        changed_paths: Vec::new(),
        manual_integration_reasons: Vec::new(),
        path: worktree.clone(),
        clone: temporary.path().join("clone"),
        base_branch: "main".to_owned(),
    };
    assert_eq!(
        lab_repository_apps(&[work(Some("c".repeat(40)), false)]).unwrap(),
        vec![LabRepositoryApps {
            repository: "our-apps".to_owned(),
            head_oid: "c".repeat(40),
            application_ids: vec!["clock".to_owned(), "lamp".to_owned()],
        }],
        "every app of the worktree, changed or not"
    );
    assert_eq!(
        lab_repository_apps(&[work(None, false)]).unwrap(),
        Vec::new()
    );
    let refusal = lab_repository_apps(&[work(Some("c".repeat(40)), true)]).unwrap_err();
    assert!(
        format!("{refusal:#}").contains("commit the intended work there first"),
        "{refusal:#}"
    );
}

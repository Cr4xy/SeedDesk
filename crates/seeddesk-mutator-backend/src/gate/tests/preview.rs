use super::*;
use crate::gate::artifacts::protected::{
    app_preview_catalog_name, app_preview_payload_name, retain_app_preview,
};

const TEST_ACTIVATION_TOKEN: &str = "550e8400-e29b-41d4-a716-446655440000";
const SCOPED_CONTROLLER_HELP: &str = "--expected-user-app --expected-active-candidate --expected-active-build --expected-active-token";

#[track_caller]
fn stage_beside_generation_app(
    workspace: &ChatWorkspace,
    id: &str,
    build: &str,
    payload_bytes: &str,
    catalog_bytes: &str,
) -> PathBuf {
    let staged = workspace.path.join(REPOSITORY_APPS_BESIDE_GENERATION);
    write_file_with_mode(
        &staged.join(format!("release/seeddesk-app-{id}")),
        payload_bytes,
        0o700,
    );
    write_repo_file(
        &staged,
        &format!("seeddesk-app-preview-catalog/builds/{build}.json"),
        catalog_bytes,
    );
    staged
}

#[track_caller]
fn empty_layer_scoped_identities(
    workspace: &ChatWorkspace,
    home: &Path,
    ids: &[String],
    work: &[AppWorktreeWork],
) -> BTreeMap<String, ExpectedUserApplication> {
    scoped_repository_identities(
        &workspace.path,
        &seeddesk_asset_repositories::Locations::under_home(home),
        ids,
        work,
        &crate::asset_repositories::user_layer::Layer::new(),
    )
    .unwrap()
}

fn previewed_candidate(candidate_id: &str, revision_oid: &str, token: &str) -> FrozenCandidate {
    FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: Some(candidate_id.to_owned()),
        revision_oid: revision_oid.to_owned(),
        base_oid: "0".repeat(40),
        previewed: true,
        activation_token: Some(token.to_owned()),
        activation_build_id: Some("b".repeat(40)),
        approved: false,
        proposal_id: None,
    }
}

fn incompatible_protocol(api_delta: u32, schema_delta: u32) -> DesktopProtocolCompatibility {
    DesktopProtocolCompatibility {
        contract_key: Some(seeddesk_desktop_contract::current()),
        api_version: DESKTOP_API_VERSION.wrapping_add(api_delta),
        state_schema: DESKTOP_STATE_SCHEMA.wrapping_add(schema_delta),
    }
}

fn incompatible_eligibility(api_delta: u32, schema_delta: u32) -> HotReloadEligibility {
    HotReloadEligibility::PreviewIncompatible {
        candidate: incompatible_protocol(api_delta, schema_delta),
        running: DesktopProtocolCompatibility::current(),
    }
}

fn ready_action(
    assessment: &WorkspaceAssessment,
    request: CandidateRequest,
) -> Option<CandidateAction> {
    candidate_action_for_state(
        true,
        assessment,
        BuildReadiness::Ready,
        None,
        None,
        None,
        request,
    )
}

// Argument-routing fixtures use stand-in catalogs/payloads. Retain them in the
// same flat proof layout production uses; absent fixtures remain absent.
fn preview_artifacts(workspace: &ChatWorkspace) -> ProtectedArtifactDirectory {
    let proof = ProtectedArtifactDirectory::new().unwrap();
    for target in [
        workspace.path.join("target"),
        workspace.path.join(REPOSITORY_APPS_BESIDE_GENERATION),
    ] {
        if !target.exists() {
            continue;
        }
        retain_app_preview(&target, &proof, &[]).unwrap();
        if let Ok(entries) = fs::read_dir(target.join("release")) {
            for entry in entries {
                let entry = entry.unwrap();
                let name = entry.file_name();
                if let Some(id) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix("seeddesk-app-"))
                {
                    proof
                        .store_bytes(
                            OsStr::new(&app_preview_payload_name(id)),
                            &fs::read(entry.path()).unwrap(),
                        )
                        .unwrap();
                }
            }
        }
    }
    proof
}

fn preview_payload_path(proof: &ProtectedArtifactDirectory, id: &str) -> PathBuf {
    proof.path.join(app_preview_payload_name(id))
}

fn preview_catalog_path(proof: &ProtectedArtifactDirectory, build: Option<&str>) -> PathBuf {
    proof.path.join(app_preview_catalog_name(build))
}

/// Opens every file an activation names as the broker does: in a process that neither started the
/// controller nor inherited its descriptors, after the controller has exited.
fn broker_reads(arguments: &[String], flag: &str) -> Vec<Vec<u8>> {
    values_of(arguments, flag)
        .iter()
        .map(|value| {
            let path = value
                .split_once('=')
                .map_or(value.as_str(), |(_, path)| path);
            let output = Command::new("/bin/cat").arg(path).output().unwrap();
            assert!(
                output.status.success(),
                "the broker cannot read {flag} {value}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        })
        .collect()
}

#[test]
fn an_app_try_reads_accepted_bytes_after_in_place_rebuild_and_catalog_replacement() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 1941).unwrap();
    write_fixture_app_manifest(&workspace.path, "example-app", "fixture\n");
    let payload = workspace
        .path
        .join("target/release/seeddesk-app-example-app");
    write_file_with_mode(&payload, "accepted executable", 0o700);
    let catalog = workspace.path.join(APP_PREVIEW_CATALOG_RELATIVE);
    write_repo_file(
        &workspace.path,
        APP_PREVIEW_CATALOG_RELATIVE,
        "accepted catalog",
    );
    write_file_with_mode(
        &payload.with_file_name("unrelated-build-output"),
        "unrelated",
        0o700,
    );
    let handoff = BuildArtifactHandoff::with_publication(
        ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap(),
        ArtifactHandoffKind::Accepted,
    )
    .unwrap();
    let revision = "b".repeat(40);
    let build_catalog = workspace
        .path
        .join(APP_PREVIEW_BUILD_CATALOGS_RELATIVE)
        .join(format!("{revision}.json"));
    write_repo_file(
        &workspace.path,
        &format!("{APP_PREVIEW_BUILD_CATALOGS_RELATIVE}/{revision}.json"),
        "accepted build catalog",
    );
    let scope = GateScope::apps(["example-app".into(), "removed-app".into()]).unwrap();
    let receipt = freeze_build_artifacts(&workspace, &revision, &scope, &handoff).unwrap();
    persist_protected_build(&handoff.publication, &receipt).unwrap();
    assert!(!handoff
        .publication
        .publication_path("unrelated-build-output")
        .exists());
    drop(handoff);
    let (_, proof) = restore_protected_build(&workspace).unwrap().unwrap();

    // A linker may rewrite an existing inode; a catalog writer may rename it.
    {
        // atomic-write: exempt simulates a later linker writing the existing inode in place
        let mut rebuilt = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&payload)
            .unwrap();
        std::io::Write::write_all(&mut rebuilt, b"later rebuilt executable").unwrap();
    }
    seeddesk_atomic_file::write(&catalog, "later changed catalog").unwrap();
    seeddesk_atomic_file::write(&build_catalog, "later build catalog").unwrap();
    assert_eq!(
        fs::read(proof.publication_path(&app_preview_catalog_name(Some(&revision)))).unwrap(),
        b"accepted build catalog"
    );
    let (controller, arguments, response) = stand_in_controller(temporary.path(), true);
    let candidate = "a".repeat(64);
    answer_activated(&response, &candidate, &revision);
    activate_application_preview_with_scope(
        &controller,
        &workspace,
        &proof,
        &candidate,
        &revision,
        scope.application_ids(),
        &[],
        &BTreeMap::new(),
    )
    .unwrap();
    let arguments = recorded(&arguments);
    assert_eq!(
        broker_reads(&arguments, "--application"),
        [b"accepted executable"]
    );
    assert_eq!(broker_reads(&arguments, "--catalog"), [b"accepted catalog"]);
    assert!(!proof
        .publication_path(&app_preview_payload_name("removed-app"))
        .exists());
}

#[test]
fn a_generation_keeps_its_repository_overlay_after_staging_is_removed() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 1942).unwrap();
    let work = our_apps_work(&temporary, "hello");
    write_test_release_outputs(&workspace);
    let build = work.head_oid.clone().unwrap();
    let staged = stage_beside_generation_app(
        &workspace,
        "hello",
        &build,
        "accepted repository executable",
        "accepted repository catalog",
    );
    let handoff = BuildArtifactHandoff::with_publication(
        ProtectedArtifactDirectory::new().unwrap(),
        ArtifactHandoffKind::Accepted,
    )
    .unwrap();
    freeze_build_artifacts(&workspace, &"b".repeat(40), &GateScope::Full, &handoff).unwrap();
    let runtime_names =
        crate::vm_controller::artifact_names(&handoff.publication.pinned_path()).unwrap();
    assert!(
        runtime_names
            .iter()
            .all(|name| !name.starts_with(crate::gate::APP_PREVIEW_PREFIX)),
        "preview-only copies do not join the VM runtime transfer"
    );
    fs::remove_dir_all(staged).unwrap();
    let beside =
        staged_repository_apps_beside_generation(&workspace, &handoff.publication, &[work])
            .unwrap();
    assert_eq!(
        beside[0].payload,
        preview_payload_path(&handoff.publication, "hello")
    );
    assert_eq!(
        fs::read(
            handoff
                .publication
                .publication_path(&app_preview_payload_name("hello"))
        )
        .unwrap(),
        b"accepted repository executable"
    );
    assert_eq!(
        fs::read(
            handoff
                .publication
                .publication_path(&app_preview_catalog_name(Some(&build)))
        )
        .unwrap(),
        b"accepted repository catalog"
    );
    // Removing all repository apps stages an empty release directory.
    fs::create_dir_all(
        workspace
            .path
            .join(REPOSITORY_APPS_BESIDE_GENERATION)
            .join("release"),
    )
    .unwrap();
    let removal = BuildArtifactHandoff::with_publication(
        ProtectedArtifactDirectory::new().unwrap(),
        ArtifactHandoffKind::Accepted,
    )
    .unwrap();
    freeze_build_artifacts(&workspace, &"b".repeat(40), &GateScope::Full, &removal).unwrap();
}

#[test]
fn direct_app_preview_identity_names_the_revision_and_changed_ids() {
    let revision = "a".repeat(40);
    let first = application_preview_id(
        &revision,
        &["first-app".to_owned(), "second-app".to_owned()],
    );
    assert_eq!(first.len(), 64);
    assert_eq!(
        first,
        application_preview_id(
            &revision,
            &["first-app".to_owned(), "second-app".to_owned()]
        )
    );
    assert_ne!(
        first,
        application_preview_id(&revision, &["first-app".to_owned()])
    );
    assert_ne!(
        first,
        application_preview_id(&"b".repeat(40), &["first-app".to_owned()])
    );
}

#[test]
fn direct_app_preview_uses_the_route_owned_delta_after_a_full_catalog_build() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 178).unwrap();
    write_fixture_app_manifest(&workspace.path, "example-app", "fixture app\n");

    let accepted_catalog = workspace.path.join(APP_PREVIEW_CATALOG_RELATIVE);
    write_repo_file(
        &workspace.path,
        APP_PREVIEW_CATALOG_RELATIVE,
        b"accepted changed-app catalog\n",
    );
    let full_catalog = workspace
        .path
        .join("target/seeddesk-app-catalog/catalog.json");
    write_repo_file(
        &workspace.path,
        "target/seeddesk-app-catalog/catalog.json",
        b"later diagnostic full catalog\n",
    );

    let (controller, recorded_arguments, response) = stand_in_controller(temporary.path(), false);
    let preview_id = "a".repeat(64);
    let build_id = "b".repeat(40);
    answer_activated(&response, &preview_id, &build_id);

    let proof = preview_artifacts(&workspace);
    assert_eq!(
        activate_application_preview(
            &controller,
            &workspace,
            &proof,
            &preview_id,
            &build_id,
            &["example-app".to_owned()],
            &[],
        )
        .unwrap()
        .token,
        TEST_ACTIVATION_TOKEN
    );
    let arguments = recorded(&recorded_arguments);
    let catalog_index = arguments
        .iter()
        .position(|argument| argument == "--catalog")
        .unwrap();
    assert_eq!(
        Path::new(&arguments[catalog_index + 1]),
        preview_catalog_path(&proof, None).as_path()
    );
    assert_ne!(
        Path::new(&arguments[catalog_index + 1]),
        full_catalog.as_path(),
        "a later full or VM build must not become the direct-preview catalog"
    );
    assert_eq!(
        fs::read(accepted_catalog).unwrap(),
        b"accepted changed-app catalog\n"
    );
}

/// Stand-in controller recording all call args except `activate-app-builds` queries (answered per
/// `knows_builds` to match installed controller versions), returning `response` for activations.
fn stand_in_controller(directory: &Path, knows_builds: bool) -> (PathBuf, PathBuf, PathBuf) {
    let recorded_arguments = directory.join("activation-arguments");
    let response = directory.join("activation-response");
    let controller = directory.join("activation-controller");
    let question = if knows_builds {
        format!("echo '{SCOPED_CONTROLLER_HELP}'; exit 0")
    } else {
        "echo \"error: unrecognized subcommand 'activate-app-builds'\" >&2; exit 2".to_owned()
    };
    write_file_with_mode(
        &controller,
        format!(
            "#!/bin/sh\nset -eu\nif [ \"${{2:-}}\" = --help ]; then {question}; fi\nprintf '%s\\n' \"$@\" >'{}'\n/bin/cat '{}'\n", // atomic-write: exempt read after the stand-in controller exited
            recorded_arguments.display(),
            response.display(),
        ),
        0o700,
    );
    (controller, recorded_arguments, response)
}

fn answer_activated(response: &Path, preview_id: &str, build_id: &str) {
    seeddesk_atomic_file::write(
        response,
        control_reply("activated", preview_id, build_id, TEST_ACTIVATION_TOKEN).to_string(),
    )
    .unwrap();
}

fn recorded(arguments: &Path) -> Vec<String> {
    fs::read_to_string(arguments)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn values_of(arguments: &[String], flag: &str) -> Vec<String> {
    arguments
        .windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
        .collect()
}

fn our_apps_work(temporary: &TempDir, changed: &str) -> crate::AppWorktreeWork {
    let app_worktree = temporary.path().join("workspace/our-apps");
    fs::create_dir_all(app_worktree.join(changed)).unwrap();
    seeddesk_atomic_file::write(
        app_worktree.join(changed).join("seeddesk-app.toml"),
        "fixture\n",
    )
    .unwrap();
    crate::AppWorktreeWork {
        manual_integration_reasons: Vec::new(),
        repository: "our-apps".to_owned(),
        commits: 1,
        uncommitted: false,
        head_oid: Some("c".repeat(40)),
        base_oid: Some("d".repeat(40)),
        changed_paths: vec![format!("{changed}/src/main.rs")],
        path: app_worktree,
        clone: temporary.path().join("clones/our-apps"),
        base_branch: "main".to_owned(),
    }
}

#[test]
fn moving_a_repository_app_into_a_generation_never_suppresses_or_removes_it() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 6240).unwrap();
    let mut work = our_apps_work(&temporary, "hello");
    fs::remove_dir_all(work.path.join("hello")).unwrap();
    work.changed_paths.push("gone/src/main.rs".to_owned());
    write_fixture_app_manifest(&workspace.path, "hello", "fixture\n");
    seeddesk_atomic_file::write(workspace.path.join("generation-change.txt"), "changed\n").unwrap();
    run_git(
        &workspace.path,
        &["add", "apps/hello", "generation-change.txt"],
    );
    run_git(
        &workspace.path,
        &[
            "commit",
            "-q",
            "-m",
            "move an app into the changed generation",
        ],
    );
    let mut assessment = workspace.inspect().unwrap();
    assessment.app_work = vec![work.clone()];
    assert!(matches!(
        chat_preview_scope_of(&workspace, &assessment).unwrap(),
        PreviewScope::Bundle
    ));
    assert_eq!(
        crate::repository_preview_ids(&workspace.path, std::slice::from_ref(&work)).unwrap(),
        ["gone"]
    );
    assert!(staged_repository_apps_beside_generation(
        &workspace,
        &preview_artifacts(&workspace),
        std::slice::from_ref(&work)
    )
    .unwrap()
    .is_empty());
    let ids = crate::repository_preview_ids(&workspace.path, std::slice::from_ref(&work)).unwrap();
    let scoped = empty_layer_scoped_identities(
        &workspace,
        temporary.path(),
        &ids,
        std::slice::from_ref(&work),
    );
    assert_eq!(scoped.keys().cloned().collect::<Vec<_>>(), ["gone"]);
    assert!(!scoped.contains_key("hello"));
}

#[test]
fn moving_a_repository_app_into_an_app_preview_uses_seeddesks_payload_without_scope() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 6242).unwrap();
    let work = our_apps_work(&temporary, "hello");
    fs::remove_dir_all(work.path.join("hello")).unwrap();
    write_fixture_app_manifest(&workspace.path, "hello", "fixture\n");
    run_git(&workspace.path, &["add", "apps/hello"]);
    run_git(
        &workspace.path,
        &["commit", "-q", "-m", "move one app into SeedDesk"],
    );
    let mut assessment = workspace.inspect().unwrap();
    assessment.app_work = vec![work.clone()];
    let PreviewScope::Registry {
        application_ids, ..
    } = chat_preview_scope_of(&workspace, &assessment).unwrap()
    else {
        panic!("an app-only move-in must remain a registry preview");
    };
    assert_eq!(application_ids, ["hello"]);
    let scoped = empty_layer_scoped_identities(
        &workspace,
        temporary.path(),
        &application_ids,
        std::slice::from_ref(&work),
    );
    assert!(scoped.is_empty(), "SeedDesk's moved-in ID is never scoped");

    write_repo_file(
        &workspace.path,
        APP_PREVIEW_CATALOG_RELATIVE,
        "SeedDesk's changed-app catalog\n",
    );
    write_repo_file(
        &workspace.path,
        "target/release/seeddesk-app-hello",
        "SeedDesk's hello payload\n",
    );
    let (controller, arguments, response) = stand_in_controller(temporary.path(), false);
    let preview = "e".repeat(64);
    answer_activated(&response, &preview, &assessment.head_oid);
    let proof = preview_artifacts(&workspace);
    activate_application_preview(
        &controller,
        &workspace,
        &proof,
        &preview,
        &assessment.head_oid,
        &application_ids,
        std::slice::from_ref(&work),
    )
    .unwrap();
    let arguments = recorded(&arguments);
    assert_eq!(arguments[0], "activate-apps");
    assert_eq!(
        values_of(&arguments, "--application"),
        [format!(
            "hello={}",
            preview_payload_path(&proof, "hello").display()
        )]
    );
    assert_eq!(
        values_of(&arguments, "--catalog"),
        [preview_catalog_path(&proof, None).display().to_string()]
    );
    assert_eq!(
        values_of(&arguments, "--expected-build-id"),
        [assessment.head_oid]
    );
    assert!(values_of(&arguments, "--removed").is_empty());
    assert!(values_of(&arguments, "--expected-user-app").is_empty());
}

#[test]
fn a_both_present_app_keeps_repository_ownership_in_registry_and_generation_previews() {
    seeddesk_test_seal::seal_test!();
    for bundle in [false, true] {
        let (temporary, repository) = test_repository();
        let workspace =
            ChatWorkspace::create(&repository, if bundle { 6244 } else { 6243 }).unwrap();
        let work = our_apps_work(&temporary, "hello");
        write_fixture_app_manifest(&workspace.path, "hello", "SeedDesk copy\n");
        if bundle {
            seeddesk_atomic_file::write(
                workspace.path.join("generation-change.txt"),
                "generation change\n",
            )
            .unwrap();
        }
        run_git(&workspace.path, &["add", "."]);
        run_git(
            &workspace.path,
            &["commit", "-q", "-m", "retain a same-ID SeedDesk copy"],
        );
        let mut assessment = workspace.inspect().unwrap();
        assessment.app_work = vec![work.clone()];
        let scope = chat_preview_scope_of(&workspace, &assessment).unwrap();
        let ids = if bundle {
            assert_eq!(scope, PreviewScope::Bundle);
            crate::repository_preview_ids(&workspace.path, std::slice::from_ref(&work)).unwrap()
        } else {
            let PreviewScope::Registry {
                application_ids, ..
            } = scope
            else {
                panic!("app-only work stays a registry preview");
            };
            application_ids
        };
        assert_eq!(ids, ["hello"]);
        let scoped = empty_layer_scoped_identities(
            &workspace,
            temporary.path(),
            &ids,
            std::slice::from_ref(&work),
        );
        assert_eq!(
            scoped,
            BTreeMap::from([("hello".to_owned(), ExpectedUserApplication::Absent {})])
        );
        let (controller, arguments, response) = stand_in_controller(temporary.path(), true);
        let preview = "e".repeat(64);
        let repo_head = work.head_oid.as_ref().unwrap();
        let expected_build = if bundle {
            &assessment.head_oid
        } else {
            repo_head
        };
        answer_activated(&response, &preview, expected_build);
        let proof;
        if bundle {
            stage_beside_generation_app(
                &workspace,
                "hello",
                repo_head,
                "repository payload\n",
                "repository catalog\n",
            );
            proof = preview_artifacts(&workspace);
            let beside = staged_repository_apps_beside_generation(
                &workspace,
                &proof,
                std::slice::from_ref(&work),
            )
            .unwrap();
            assert_eq!(beside.len(), 1);
            assert_eq!(beside[0].build_id, *repo_head);
            activate_generation_preview(
                &controller,
                &workspace,
                &proof,
                &preview,
                &assessment.head_oid,
                &beside,
                &scoped,
                &BTreeSet::new(),
            )
            .unwrap();
        } else {
            proof = preview_artifacts(&workspace);
            activate_application_preview_with_scope(
                &controller,
                &workspace,
                &proof,
                &preview,
                &assessment.head_oid,
                &ids,
                std::slice::from_ref(&work),
                &scoped,
            )
            .unwrap();
        }
        let arguments = recorded(&arguments);
        assert_eq!(arguments[0], "activate-scoped-apps");
        assert_eq!(
            values_of(&arguments, "--expected-user-app"),
            ["hello={\"state\":\"absent\"}"]
        );
        assert_eq!(
            values_of(&arguments, "--application"),
            [format!(
                "hello={}",
                preview_payload_path(&proof, "hello").display()
            )]
        );
        assert_eq!(
            values_of(&arguments, "--expected-build-id"),
            std::slice::from_ref(expected_build)
        );
        assert_eq!(
            values_of(&arguments, "--catalog"),
            [format!(
                "{repo_head}={}",
                preview_catalog_path(&proof, if bundle { Some(repo_head) } else { None }).display()
            )]
        );
        assert!(values_of(&arguments, "--removed").is_empty());
    }
}

#[test]
fn a_failed_repository_overlay_reports_the_stale_sentence_or_the_partial_preview() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 6241).unwrap();
    fs::create_dir_all(workspace.path.join("target")).unwrap();
    let candidate = "e".repeat(64);
    let revision = "b".repeat(40);
    let calls = temporary.path().join("overlay-calls");
    let controller = temporary.path().join("overlay-controller");
    for reason in [
        STALE_REPOSITORY_OVERLAY,
        "repository artifact could not be read",
    ] {
        // A separate file keeps the decided text out of shell quoting.
        let reason_file = temporary.path().join("refusal.txt");
        seeddesk_atomic_file::write(
            &reason_file,
            format!("Error: broker rejected direct application activation: {reason}\n"),
        )
        .unwrap();
        seeddesk_test_seal::descriptors::write_executable(&controller, format!(
            "#!/bin/sh\nset -eu\nif [ \"${{2:-}}\" = --help ]; then echo '{SCOPED_CONTROLLER_HELP}'; exit 0; fi\nprintf '%s\\n' \"$1\" >>'{}'\nif [ \"$1\" = activate-bundle ]; then printf '%s' '{}'; else /bin/cat '{}' >&2; exit 1; fi\n", // atomic-write: exempt appended by the stand-in, read after exit
            calls.display(), control_reply("activated", &candidate, &revision, TEST_ACTIVATION_TOKEN), reason_file.display(),
        ).as_bytes()).unwrap();
        let error = activate_generation_preview(
            &controller,
            &workspace,
            &preview_artifacts(&workspace),
            &candidate,
            &revision,
            &[],
            &BTreeMap::from([("gone".to_owned(), ExpectedUserApplication::Absent {})]),
            &BTreeSet::from(["gone".to_owned()]),
        )
        .unwrap_err();
        let message = format!("{error:#}");
        if reason == STALE_REPOSITORY_OVERLAY {
            assert_eq!(message, STALE_REPOSITORY_OVERLAY);
        } else {
            assert!(
                message.starts_with(UNFINISHED_REPOSITORY_PREVIEW),
                "{message}"
            );
            assert!(message.contains(reason));
        }
        assert_eq!(
            fs::read_to_string(&calls)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            ["activate-bundle", "activate-scoped-apps"]
        );
        fs::remove_file(&calls).unwrap();
    }
}

/// Asset-repo app Try reads staged payload from the gate checkout under the repo's commit;
/// multi-build previews replace both SeedDesk and repo catalogs in one change activated under the
/// SeedDesk commit.
#[test]
fn direct_app_preview_of_a_repository_app_names_the_repositorys_build() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 179).unwrap();
    let work = our_apps_work(&temporary, "hello");
    let repository_commit = work.head_oid.clone().unwrap();
    let (controller, recorded_arguments, response) = stand_in_controller(temporary.path(), true);
    let preview_id = "a".repeat(64);
    answer_activated(&response, &preview_id, &repository_commit);

    let revision = "b".repeat(40);
    let proof = preview_artifacts(&workspace);
    let activation = activate_application_preview_with_scope(
        &controller,
        &workspace,
        &proof,
        &preview_id,
        &revision,
        &["hello".to_owned()],
        std::slice::from_ref(&work),
        &BTreeMap::from([("hello".to_owned(), ExpectedUserApplication::Absent {})]),
    )
    .unwrap();
    // Approve expects the build the broker activated the preview under.
    assert_eq!(activation.build_id, repository_commit);
    let arguments = recorded(&recorded_arguments);
    assert_eq!(arguments[0], "activate-scoped-apps");
    assert_eq!(
        values_of(&arguments, "--expected-build-id"),
        std::slice::from_ref(&repository_commit)
    );
    assert_eq!(
        values_of(&arguments, "--application"),
        [format!(
            "hello={}",
            preview_payload_path(&proof, "hello").display()
        )]
    );

    // SeedDesk's own app beside it carries the SeedDesk commit instead.
    write_fixture_app_manifest(&workspace.path, "example-app", "fixture app\n");
    answer_activated(&response, &preview_id, &revision);
    let activation = activate_application_preview_with_scope(
        &controller,
        &workspace,
        &proof,
        &preview_id,
        &revision,
        &["example-app".to_owned(), "hello".to_owned()],
        std::slice::from_ref(&work),
        &BTreeMap::from([("hello".to_owned(), ExpectedUserApplication::Absent {})]),
    )
    .unwrap();
    assert_eq!(activation.build_id, revision);
    let arguments = recorded(&recorded_arguments);
    assert_eq!(arguments[0], "activate-scoped-apps");
    assert_eq!(
        values_of(&arguments, "--expected-build-id"),
        std::slice::from_ref(&revision)
    );
    let mut named = values_of(&arguments, "--catalog");
    named.sort();
    let mut expected = vec![
        format!(
            "{revision}={}",
            preview_catalog_path(&proof, Some(&revision)).display()
        ),
        format!(
            "{repository_commit}={}",
            preview_catalog_path(&proof, Some(&repository_commit)).display()
        ),
    ];
    expected.sort();
    assert_eq!(named, expected);
    assert_eq!(
        values_of(&arguments, "--application"),
        [
            format!(
                "example-app={}",
                preview_payload_path(&proof, "example-app").display()
            ),
            format!("hello={}", preview_payload_path(&proof, "hello").display()),
        ]
    );
}

/// Generation previews stage repo apps in an unread sibling dir (refusing if absent, as after
/// pre-preview gates); removed apps are scoped tombstones without payloads. Activates generation
/// then overlays apps under candidate and SeedDesk commit, returning the final token for Approve.
#[test]
fn a_generation_preview_lays_the_chats_repository_apps_over_it() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 181).unwrap();
    let mut work = our_apps_work(&temporary, "hello");
    work.changed_paths.push("gone/src/main.rs".to_owned());
    let repository_commit = work.head_oid.clone().unwrap();
    let work = [work];
    assert_eq!(
        crate::repository_apps_beside_generation(&workspace.path, &work).unwrap(),
        ["hello"]
    );
    assert_eq!(
        crate::repository_preview_ids(&workspace.path, &work).unwrap(),
        ["gone", "hello"]
    );

    let refused =
        staged_repository_apps_beside_generation(&workspace, &preview_artifacts(&workspace), &work)
            .unwrap_err()
            .to_string();
    assert!(
        refused.contains("did not stage hello from our-apps")
            && refused.contains("run make check again"),
        "{refused}"
    );
    let staged = stage_beside_generation_app(
        &workspace,
        "hello",
        &repository_commit,
        "hello payload\n",
        "{}\n",
    );
    let proof = preview_artifacts(&workspace);
    let beside = staged_repository_apps_beside_generation(&workspace, &proof, &work).unwrap();
    assert_eq!(
        beside,
        [RepositoryAppBesideGeneration {
            identifier: "hello".to_owned(),
            payload: preview_payload_path(&proof, "hello"),
            build_id: repository_commit.clone(),
        }]
    );
    assert!(
        !staged.starts_with(workspace.path.join("target/release")),
        "nothing laid beside the generation is part of it"
    );

    let calls = temporary.path().join("controller-calls");
    let controller = temporary.path().join("generation-controller");
    write_file_with_mode(
        &controller,
        format!(
            "#!/bin/sh\nset -eu\nif [ \"${{2:-}}\" = --help ]; then echo '{SCOPED_CONTROLLER_HELP}'; exit 0; fi\nprintf '%s\\n' \"$@\" -- >>'{}'\n\
             token={TEST_ACTIVATION_TOKEN}; if [ \"$1\" = activate-scoped-apps ]; then token=550e8400-e29b-41d4-a716-446655440001; fi\n\
             printf '{{\"status\":\"activated\",\"version\":%s,\"candidate_id\":\"%s\",\"build_id\":\"%s\",\"activation_token\":\"%s\"}}' \
             {GENERATION_CONTROL_VERSION} \"$3\" '{}' \"$token\"\n", // atomic-write: exempt appended by the stand-in controller, read after it exited
            calls.display(),
            "b".repeat(40),
        ),
        0o700,
    );
    let candidate = "e".repeat(64);
    let revision = "b".repeat(40);

    let activation = activate_generation_preview(
        &controller,
        &workspace,
        &proof,
        &candidate,
        &revision,
        &[],
        &BTreeMap::new(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(activation.token, "550e8400-e29b-41d4-a716-446655440000");
    assert_eq!(activation.build_id, revision);
    fs::remove_file(&calls).unwrap();

    // The token of the last step, under SeedDesk's commit, which is the
    // build Approve then expects.
    let activation = activate_generation_preview(
        &controller,
        &workspace,
        &proof,
        &candidate,
        &revision,
        &beside,
        &BTreeMap::from([("hello".to_owned(), ExpectedUserApplication::Absent {})]),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(activation.token, "550e8400-e29b-41d4-a716-446655440001");
    assert_eq!(activation.build_id, revision);
    let recorded = fs::read_to_string(&calls).unwrap();
    let steps = recorded
        .split("--\n")
        .filter(|step| !step.is_empty())
        .map(|step| step.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), 2, "{recorded}");
    assert_eq!(steps[0], ["activate-bundle", "--candidate-id", &candidate]);
    let laid = &steps[1];
    assert_eq!(laid[0], "activate-scoped-apps");
    assert_eq!(
        values_of(laid, "--preview-id"),
        std::slice::from_ref(&candidate)
    );
    assert_eq!(values_of(laid, "--expected-active-candidate"), [candidate]);
    assert_eq!(
        values_of(laid, "--expected-active-build"),
        std::slice::from_ref(&revision)
    );
    assert_eq!(
        values_of(laid, "--expected-active-token"),
        ["550e8400-e29b-41d4-a716-446655440000"]
    );
    assert_eq!(
        values_of(laid, "--expected-user-app"),
        ["hello={\"state\":\"absent\"}"]
    );
    assert_eq!(values_of(laid, "--expected-build-id"), [revision]);
    assert_eq!(
        values_of(laid, "--catalog"),
        [format!(
            "{repository_commit}={}",
            preview_catalog_path(&proof, Some(&repository_commit)).display()
        )]
    );
    assert_eq!(
        values_of(laid, "--application"),
        [format!(
            "hello={}",
            preview_payload_path(&proof, "hello").display()
        )]
    );
    assert_eq!(broker_reads(laid, "--catalog"), [b"{}\n"]);
    assert_eq!(broker_reads(laid, "--application"), [b"hello payload\n"]);
    assert!(values_of(laid, "--removed").is_empty(), "{laid:?}");

    // A removal-only overlay still needs the exact first activation fence,
    // but neither the gate nor the controller needs a removed app's payload.
    fs::remove_file(&calls).unwrap();
    let activation = activate_generation_preview(
        &controller,
        &workspace,
        &proof,
        &"e".repeat(64),
        &"b".repeat(40),
        &[],
        &BTreeMap::from([("gone".to_owned(), ExpectedUserApplication::Absent {})]),
        &BTreeSet::from(["gone".to_owned()]),
    )
    .unwrap();
    assert_eq!(activation.token, "550e8400-e29b-41d4-a716-446655440001");
    let recorded = fs::read_to_string(&calls).unwrap();
    let overlay = recorded
        .split("--\n")
        .nth(1)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(overlay[0], "activate-scoped-apps");
    assert_eq!(values_of(&overlay, "--removed"), ["gone"]);
    assert!(values_of(&overlay, "--application").is_empty());
    assert_eq!(
        values_of(&overlay, "--expected-active-token"),
        ["550e8400-e29b-41d4-a716-446655440000"]
    );
}

/// A SeedDesk installed before it could replace the apps of several builds
/// in one preview is asked whether it can before anything is activated, and
/// the person is told to restart into one that can.
#[test]
fn a_preview_of_several_builds_on_an_older_seeddesk_asks_for_a_restart() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 180).unwrap();
    let work = our_apps_work(&temporary, "hello");
    write_fixture_app_manifest(&workspace.path, "example-app", "fixture app\n");
    let (controller, recorded_arguments, response) = stand_in_controller(temporary.path(), false);
    let preview_id = "a".repeat(64);
    let revision = "b".repeat(40);
    answer_activated(&response, &preview_id, &revision);
    let refused = activate_application_preview(
        &controller,
        &workspace,
        &preview_artifacts(&workspace),
        &preview_id,
        &revision,
        &["example-app".to_owned(), "hello".to_owned()],
        std::slice::from_ref(&work),
    )
    .unwrap_err();
    assert_eq!(format!("{refused:#}"), SCOPED_PREVIEW_RESTART);
    assert!(!recorded_arguments.exists(), "nothing was activated");
}

/// Moving an app out of SeedDesk `apps/` to an asset repo's top under the same ID replaces it with
/// the repo's build in one activation that emits no removal.
#[test]
fn a_moved_out_app_is_replaced_by_its_repositorys_build_and_not_removed() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 181).unwrap();
    assert!(!workspace.path.join("apps/moving").exists());
    let work = crate::AppWorktreeWork {
        manual_integration_reasons: Vec::new(),
        changed_paths: vec![
            "moving/seeddesk-app.toml".to_owned(),
            "moving/src/main.rs".to_owned(),
        ],
        ..our_apps_work(&temporary, "moving")
    };
    let repository_commit = work.head_oid.clone().unwrap();
    let (controller, recorded_arguments, response) = stand_in_controller(temporary.path(), true);
    let preview_id = "a".repeat(64);
    answer_activated(&response, &preview_id, &repository_commit);
    let proof = preview_artifacts(&workspace);
    activate_application_preview_with_scope(
        &controller,
        &workspace,
        &proof,
        &preview_id,
        &"b".repeat(40),
        &["moving".to_owned()],
        std::slice::from_ref(&work),
        &BTreeMap::from([("moving".to_owned(), ExpectedUserApplication::Absent {})]),
    )
    .unwrap();
    let arguments = recorded(&recorded_arguments);
    assert_eq!(arguments[0], "activate-scoped-apps");
    assert_eq!(
        values_of(&arguments, "--catalog"),
        [format!(
            "{repository_commit}={}",
            preview_catalog_path(&proof, None).display()
        )]
    );
    assert_eq!(
        values_of(&arguments, "--expected-build-id"),
        [repository_commit]
    );
    assert_eq!(
        values_of(&arguments, "--application"),
        [format!(
            "moving={}",
            preview_payload_path(&proof, "moving").display()
        )]
    );
    assert!(values_of(&arguments, "--removed").is_empty());
}

/// Chat predating canonical's desktop-protocol bump with one generation-only commit on top: its
/// build is internally valid and disagrees only with the running session's handshake.
fn workspace_with_a_stale_desktop_protocol(chat_id: u64) -> (TempDir, PathBuf, ChatWorkspace, u32) {
    let (temporary, repository) = test_repository();
    let old_api = DESKTOP_API_VERSION.checked_sub(1).unwrap();
    let protocol_path = "crates/seeddesk-core/src/desktop_protocol.rs";
    let current = fs::read_to_string(repository.join(protocol_path)).unwrap();
    let old = current.replace(
        &format!("pub const DESKTOP_API_VERSION: u32 = {DESKTOP_API_VERSION};"),
        &format!("pub const DESKTOP_API_VERSION: u32 = {old_api};"),
    );
    commit_repo_file(&repository, protocol_path, old, "old desktop protocol");
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    commit_repo_file(
        &repository,
        protocol_path,
        current,
        "current desktop protocol",
    );
    commit_repo_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "chat work",
    );
    (temporary, repository, workspace, old_api)
}

#[test]
fn stale_desktop_protocol_blocks_try_until_the_chat_takes_the_current_base() {
    let (_temporary, repository, workspace, old_api) = workspace_with_a_stale_desktop_protocol(43);

    let assessment = workspace.inspect().unwrap();
    assert!(matches!(
        assessment.eligibility,
        HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: _,
                api_version,
                state_schema: DESKTOP_STATE_SCHEMA,
            },
            running: DesktopProtocolCompatibility {
                contract_key: _,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
            },
        } if api_version == old_api
    ));
    assert_eq!(
        ready_action(&assessment, CandidateRequest::Ordinary),
        None,
        "an incompatible candidate must never authorize an activation that can only fail"
    );
    assert_eq!(
        ready_action(&assessment, CandidateRequest::UnreviewedMerge),
        Some(CandidateAction::MergeUnreviewed),
        "the merge itself is still available to a person who asks for it explicitly"
    );
    let blocked = blocked_try_reason_for_state(
        true,
        &assessment,
        BuildReadiness::Ready,
        false,
        None,
        None,
        None,
    )
    .expect("the incompatible candidate remains visible as a disabled Try");
    assert!(
        blocked.contains(&format!("desktop API {old_api}")),
        "{blocked}"
    );
    assert!(
        blocked.contains(&format!("desktop API {DESKTOP_API_VERSION}")),
        "{blocked}"
    );
    assert!(blocked.contains("behind its current base"), "{blocked}");

    let canonical = git_head(&repository);
    assert!(matches!(
        automatically_merge_worktree(
            &workspace.git_places(),
            &assessment.proposal_base_oid,
            &canonical,
            "current main",
        )
        .unwrap(),
        IncomingMerge::Merged { .. }
    ));
    let updated = workspace.inspect().unwrap();
    assert_eq!(updated.eligibility, HotReloadEligibility::HotReloadable);
    assert_eq!(updated.proposal_base_oid, canonical);
}

/// Single authority for both header offer and press: once the merge manager holds the exact commit,
/// every eligibility withholds its offer so it cannot be approved twice.
#[test]
fn no_eligibility_offers_a_revision_the_merge_manager_already_holds() {
    let head = "1".repeat(40);
    let held = Some(head.as_str());
    let elsewhere = "f".repeat(40);
    let assessment = |eligibility| {
        test_assessment_at(&head, &["crates/seeddesk-desktop/src/main.rs"], eligibility)
    };
    let preview = previewed_candidate("candidate-held", &head, "token-held");
    let offered = [
        (
            assessment(HotReloadEligibility::HotReloadable),
            None,
            CandidateRequest::Ordinary,
            CandidateAction::Try,
        ),
        (
            assessment(HotReloadEligibility::HotReloadable),
            Some(&preview),
            CandidateRequest::Ordinary,
            CandidateAction::Approve,
        ),
        (
            assessment(HotReloadEligibility::DocumentationOnly),
            None,
            CandidateRequest::Ordinary,
            CandidateAction::MergeDocumentation,
        ),
        (
            assessment(HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            }),
            None,
            CandidateRequest::Ordinary,
            CandidateAction::MergeUnreviewed,
        ),
        (
            assessment(incompatible_eligibility(1, 0)),
            None,
            CandidateRequest::UnreviewedMerge,
            CandidateAction::MergeUnreviewed,
        ),
        (
            assessment(HotReloadEligibility::HotReloadable),
            None,
            CandidateRequest::AutomaticMerge,
            CandidateAction::MergeUnreviewed,
        ),
        (
            assessment(incompatible_eligibility(1, 0)),
            None,
            CandidateRequest::AutomaticMerge,
            CandidateAction::MergeUnreviewed,
        ),
    ];
    for (workspace, candidate, request, action) in offered {
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                candidate,
                Some(elsewhere.as_str()),
                None,
                request,
            ),
            Some(action),
            "a report about another commit says nothing about this one: {:?}",
            workspace.eligibility
        );
        assert_eq!(
            candidate_action_for_state(
                true,
                &workspace,
                BuildReadiness::Ready,
                candidate,
                held,
                None,
                request,
            ),
            None,
            "the merge manager already holds this commit: {:?}",
            workspace.eligibility
        );
    }

    // A merge repair is the one offer that hands the manager what it is
    // waiting for rather than proposing this chat's own revision, so it is
    // answered before the question this test is about.
    assert_eq!(
        candidate_action_for_state(
            true,
            &assessment(HotReloadEligibility::HotReloadable),
            BuildReadiness::Ready,
            None,
            held,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        Some(CandidateAction::UseAsMergeRepair)
    );
}

/// Automatic merge only widens Try to merge without a preview: busy chats and merge repairs match a
/// normal press, already-running previews are approved as-is, and already-approved commits are not
/// merged twice.
#[test]
fn an_automatic_merge_widens_nothing_else_a_press_answers() {
    let head = "2".repeat(40);
    let hot = test_assessment_at(
        &head,
        &["crates/seeddesk-desktop/src/main.rs"],
        HotReloadEligibility::HotReloadable,
    );
    let automatic = |ready, candidate, repair| {
        candidate_action_for_state(
            ready,
            &hot,
            BuildReadiness::Ready,
            candidate,
            None,
            repair,
            CandidateRequest::AutomaticMerge,
        )
    };
    assert_eq!(
        automatic(false, None, None),
        None,
        "nothing is merged while the agent is still working"
    );
    assert_eq!(
        automatic(true, None, Some(MergeRepairState::Pending)),
        Some(CandidateAction::UseAsMergeRepair),
        "a merge repair is answered before the chat's own merge, as for any press"
    );
    let preview = previewed_candidate("candidate-auto", &head, "token-auto");
    assert_eq!(
        automatic(true, Some(&preview), None),
        Some(CandidateAction::Approve),
        "a revision the person is already looking at is approved as previewed"
    );
    let approved = FrozenCandidate {
        approved: true,
        ..preview.clone()
    };
    assert_eq!(
        automatic(true, Some(&approved), None),
        None,
        "a commit already queued is not merged twice"
    );
}

#[track_caller]
fn open_test_chat_session(
    repository: &Path,
    chat_id: u64,
    workspace: ChatWorkspace,
    agent: ChatAgent,
) -> ChatSession {
    let store = ChatStore::open(repository).unwrap();
    let claim = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .expect("claim the test chat");
    ChatSession::open(
        chat_id,
        agent,
        workspace,
        ChatOwnership {
            store,
            _claim: claim,
        },
    )
    .unwrap()
}

fn test_assessment_at(
    head: &str,
    changed_paths: &[&str],
    eligibility: HotReloadEligibility,
) -> WorkspaceAssessment {
    WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: head.to_owned(),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: changed_paths.iter().map(|p| (*p).to_owned()).collect(),
        eligibility,
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    }
}

fn test_assessment(
    changed_paths: &[&str],
    eligibility: HotReloadEligibility,
) -> WorkspaceAssessment {
    test_assessment_at(&"1".repeat(40), changed_paths, eligibility)
}

fn control_reply(status: &str, candidate_id: &str, build_id: &str, token: &str) -> Value {
    json!({
        "status": status,
        "version": GENERATION_CONTROL_VERSION,
        "candidate_id": candidate_id,
        "build_id": build_id,
        "activation_token": token,
    })
}

/// The freeze point for skipping a preview: a revision that would offer Try is
/// frozen for a merge without a preview for the person's held Shift and for
/// the automatic merge, while an ordinary press there still belongs to Try.
#[test]
fn only_an_explicit_request_freezes_a_previewable_revision_for_merging() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 45).unwrap();
    commit_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"auto merged work\"); }\n",
        "chat work",
    );
    let head_oid = crate::test_git::git_head(&workspace.path);
    write_test_protected_build(&workspace, &head_oid);
    let agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let session = open_test_chat_session(&repository, 45, workspace, agent);
    assert_eq!(
        session.workspace_assessment.eligibility,
        HotReloadEligibility::HotReloadable
    );
    let mut chat = ConversationCore::new(agent);
    chat.status = ChatStatus::Ready;
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::Ordinary),
        Some(CandidateAction::Try)
    );
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::UnreviewedMerge),
        Some(CandidateAction::MergeUnreviewed)
    );
    let press = session.workspace.inspect().unwrap();
    let refused = freeze_unreviewed_candidate(
        &session.workspace,
        &session.build_broker,
        &press,
        CandidateRequest::Ordinary,
    )
    .expect_err("an ordinary press on a previewable revision is a Try");
    assert!(
        format!("{refused:#}").contains("merged without a preview"),
        "{refused:#}"
    );
    for request in [
        CandidateRequest::UnreviewedMerge,
        CandidateRequest::AutomaticMerge,
    ] {
        let frozen =
            freeze_unreviewed_candidate(&session.workspace, &session.build_broker, &press, request)
                .expect("an explicit request freezes the exact attested commit");
        assert_eq!(frozen.revision_oid, head_oid);
        assert_eq!(
            frozen.candidate_id, None,
            "nothing is published for a merge that skips its preview"
        );
        assert!(!frozen.previewed && frozen.activation_token.is_none() && !frozen.approved);
    }
}

/// Forced merge's authorization point: `freeze_unreviewed_candidate` re-inspects at press time
/// rather than trusting stale UI state, refusing ordinary presses on unpreviewable revisions while
/// accepting explicit ones.
#[test]
fn only_an_explicit_request_freezes_an_unpreviewable_revision_for_merging() {
    let (_temporary, repository, workspace, _old_api) = workspace_with_a_stale_desktop_protocol(44);
    let head_oid = crate::test_git::git_head(&workspace.path);
    write_test_protected_build(&workspace, &head_oid);

    let agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let session = open_test_chat_session(&repository, 44, workspace, agent);
    let mut chat = ConversationCore::new(agent);
    chat.status = ChatStatus::Ready;

    assert_eq!(session.build_readiness, BuildReadiness::Ready);
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::Ordinary),
        None,
        "the accepted build does not make a preview this session cannot run pressable"
    );
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::UnreviewedMerge),
        Some(CandidateAction::MergeUnreviewed)
    );

    let press = session.workspace.inspect().unwrap();
    let refused = freeze_unreviewed_candidate(
        &session.workspace,
        &session.build_broker,
        &press,
        CandidateRequest::Ordinary,
    )
    .expect_err("an ordinary press must not freeze a previewable revision for merging");
    assert!(
        format!("{refused:#}").contains("merged without a preview"),
        "{refused:#}"
    );
    let frozen = freeze_unreviewed_candidate(
        &session.workspace,
        &session.build_broker,
        &press,
        CandidateRequest::UnreviewedMerge,
    )
    .expect("the explicit request freezes the exact attested commit");
    assert_eq!(frozen.revision_oid, head_oid);
    assert_eq!(
        frozen.candidate_id, None,
        "nothing is published for a merge that never previews"
    );
    assert!(!frozen.previewed && frozen.activation_token.is_none());
    assert!(!frozen.approved);
}

#[test]
fn preview_activation_probe_treats_rejection_as_inactive() {
    let candidate_id = "a".repeat(64);
    let token = TEST_ACTIVATION_TOKEN;
    let confirmed = control_reply("confirmed", &candidate_id, "build", token).to_string();
    assert_eq!(
        parse_preview_activation_probe(confirmed.as_bytes(), &candidate_id, token,).unwrap(),
        PreviewActivationProbe::Active
    );
    let rejected = json!({
        "status": "rejected",
        "version": GENERATION_CONTROL_VERSION,
        "reason": "candidate ID or activation token is no longer active",
    })
    .to_string();
    assert_eq!(
        parse_preview_activation_probe(rejected.as_bytes(), &candidate_id, token,).unwrap(),
        PreviewActivationProbe::Inactive
    );
    let mut with_extra = control_reply("confirmed", &candidate_id, "build", token);
    with_extra["unexpected"] = json!(true);
    for invalid in [
        control_reply("confirmed", &"b".repeat(64), "build", token),
        with_extra,
    ] {
        assert!(parse_preview_activation_probe(
            invalid.to_string().as_bytes(),
            &candidate_id,
            token,
        )
        .is_err());
    }
}

#[test]
fn preview_activation_is_bound_to_candidate_and_opaque_token() {
    let candidate_id = "a".repeat(64);
    let build_id = "0123456789abcdef";
    let token = TEST_ACTIVATION_TOKEN;
    assert_eq!(
        parse_published_preview_response(
            &json!({"candidate_id": candidate_id}).to_string(),
            &candidate_id,
        )
        .unwrap(),
        candidate_id
    );
    assert!(parse_published_preview_response(
        &json!({"candidate_id": candidate_id, "unexpected": true}).to_string(),
        &candidate_id,
    )
    .is_err());
    let response = control_reply("activated", &candidate_id, build_id, token).to_string();
    assert_eq!(
        parse_activation_response(&response, &candidate_id, build_id).unwrap(),
        PreviewActivation {
            token: token.to_owned(),
            build_id: build_id.to_owned(),
        }
    );
    assert!(parse_activation_response(&response, &"b".repeat(64), build_id).is_err());
    assert!(parse_activation_response(&response, &candidate_id, "different").is_err());
    let mut bad_activation = control_reply("activated", &candidate_id, build_id, token);
    bad_activation["unexpected"] = json!(true);
    assert!(
        parse_activation_response(&bad_activation.to_string(), &candidate_id, build_id).is_err()
    );
    assert!(parse_activation_response(
        &json!({"status": "activated", "candidate_id": &candidate_id}).to_string(),
        &candidate_id,
        build_id,
    )
    .is_err());

    let confirmation = control_reply("confirmed", &candidate_id, build_id, token).to_string();
    validate_active_confirmation(&confirmation, &candidate_id, build_id, token).unwrap();
    assert!(
        validate_active_confirmation(&confirmation, &candidate_id, "different", token).is_err()
    );
    let mut bad_confirmation = control_reply("confirmed", &candidate_id, build_id, token);
    bad_confirmation["unexpected"] = json!(true);
    assert!(validate_active_confirmation(
        &bad_confirmation.to_string(),
        &candidate_id,
        build_id,
        token,
    )
    .is_err());
}

/// Installed controllers are only replaced on launch; detecting a different generation-naming
/// contract yields a clear restart prompt instead of two disagreeing content addresses.
#[test]
fn an_installed_controller_of_another_vintage_is_recognised_before_publishing() {
    assert!(installed_controller_names_generations_this_way(Some(
        &seeddesk_core::generation_bundle::generation_bundle_contract_version()
    )));
    assert!(!installed_controller_names_generations_this_way(Some(
        "0000000000000000"
    )));
    assert!(!installed_controller_names_generations_this_way(Some("")));
    // A controller installed before the question existed answers nothing.
    assert!(!installed_controller_names_generations_this_way(None));
}

#[test]
fn a_refused_preview_says_which_control_replaces_the_installed_seeddesk() {
    assert!(INSTALLED_SEEDDESK_IS_ANOTHER_BUILD.contains("Restart SeedDesk"));
    assert!(INSTALLED_SEEDDESK_IS_ANOTHER_BUILD.contains("Try this version"));
    for internal in ["candidate", "bundle", "content id", "contract"] {
        assert!(
            !INSTALLED_SEEDDESK_IS_ANOTHER_BUILD.contains(internal),
            "the person reading this is told about {internal}"
        );
    }
}

#[test]
fn a_generation_published_under_another_name_is_reported_as_changed_outputs() {
    let expected = "a".repeat(64);
    let published = "b".repeat(64);
    let error = parse_published_preview_response(
        &json!({ "candidate_id": published }).to_string(),
        &expected,
    )
    .expect_err("a generation named differently than the tested build is refused");
    let reported = format!("{error:#}");
    assert!(reported.contains("nothing was activated"), "{reported}");
    assert!(reported.contains("make check"), "{reported}");
    assert!(reported.contains(&"b".repeat(12)), "{reported}");
    assert!(reported.contains(&"a".repeat(12)), "{reported}");
    assert!(!reported.contains(&published), "{reported}");
}

/// A press inspects once and re-reads only HEAD and the worktree's
/// cleanliness before activation. Either moving after preparation still
/// refuses the activation, before the controller is ever asked.
#[test]
fn a_prepared_preview_is_refused_when_the_worktree_moves_before_activation() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 63).unwrap();
    let app = workspace.path.join("apps/first-app/src/main.rs");
    commit_repo_file(
        &workspace.path,
        "apps/first-app/src/main.rs",
        "fn main() { println!(\"prepared\"); }\n",
        "change an app",
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
    let prepared = assessment.head_oid.clone();
    let candidate_id = application_preview_id(&prepared, &["first-app".to_owned()]);
    let (controller, runs) = fake_activating_controller(temporary.path());
    let activate = || {
        activate_prepared_preview(
            &controller,
            &workspace,
            &preview_artifacts(&workspace),
            &assessment,
            &candidate_id,
            &prepared,
        )
    };

    let stray = workspace.path.join("stray.txt");
    seeddesk_atomic_file::write(&stray, "uncommitted\n").unwrap();
    let refused = activate().unwrap_err();
    assert!(
        format!("{refused:#}").contains("changed before preview activation"),
        "{refused:#}"
    );
    fs::remove_file(&stray).unwrap();

    seeddesk_atomic_file::write(&app, "fn main() { println!(\"moved on\"); }\n").unwrap();
    run_git(&workspace.path, &["commit", "-q", "-am", "move on"]);
    let refused = activate().unwrap_err();
    assert!(
        format!("{refused:#}").contains("changed before preview activation"),
        "{refused:#}"
    );
    assert_eq!(
        controller_runs(&runs),
        0,
        "a refused activation must never reach the controller"
    );

    // Back at exactly the prepared commit, nothing stands in its way, so the
    // refusals above were the check's and not the fixture's.
    run_git(&workspace.path, &["reset", "-q", "--hard", &prepared]);
    assert_eq!(activate().unwrap().token, TEST_ACTIVATION_TOKEN);
    assert_eq!(controller_runs(&runs), 1);
}

#[test]
fn an_accepted_merge_repair_can_be_handed_back_across_a_desktop_handshake_mismatch() {
    for eligibility in [
        incompatible_eligibility(1, 0),
        incompatible_eligibility(0, 1),
    ] {
        let mut workspace = test_assessment(&["crates/seeddesk-desktop/src/main.rs"], eligibility);
        let offer = |workspace: &WorkspaceAssessment, ready, build, repair| {
            candidate_action_for_state(
                ready,
                workspace,
                build,
                None,
                None,
                repair,
                CandidateRequest::Ordinary,
            )
        };
        let pending = Some(MergeRepairState::Pending);
        assert_eq!(
            offer(&workspace, true, BuildReadiness::Ready, pending),
            Some(CandidateAction::UseAsMergeRepair),
            "handing an accepted repair to integration activates no preview"
        );
        assert_eq!(
            offer(&workspace, true, BuildReadiness::Ready, None),
            None,
            "the running desktop still cannot preview this revision"
        );
        assert_eq!(
            offer(&workspace, true, BuildReadiness::Required, pending),
            None,
            "the exact repair must pass its gate"
        );
        assert_eq!(
            offer(&workspace, false, BuildReadiness::Ready, pending),
            None,
            "the agent must finish before handoff"
        );
        assert_eq!(
            offer(
                &workspace,
                true,
                BuildReadiness::Ready,
                Some(MergeRepairState::Concluded),
            ),
            None,
            "a concluded repair is never handed back again"
        );
        workspace.dirty = true;
        assert_eq!(
            offer(&workspace, true, BuildReadiness::Ready, pending),
            None,
            "uncommitted changes cannot accompany the accepted repair"
        );
    }
}

/// Flake hunt merges a repair chat's accepted commit unattended: previewable revisions answer with
/// Merge untested (like held Shift), while ordinary presses still offer Try and unbuilt commits
/// offer nothing.
#[test]
fn the_flake_hunts_automatic_merge_takes_an_accepted_previewable_commit_without_a_preview() {
    let assessment =
        |eligibility| test_assessment(&["crates/seeddesk-desktop/src/main.rs"], eligibility);
    let offer = |eligibility, readiness, request| {
        candidate_action_for_state(
            true,
            &assessment(eligibility),
            readiness,
            None,
            None,
            None,
            request,
        )
    };
    for (eligibility, action) in [
        (
            HotReloadEligibility::HotReloadable,
            CandidateAction::MergeUnreviewed,
        ),
        (
            incompatible_eligibility(1, 0),
            CandidateAction::MergeUnreviewed,
        ),
        (
            HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            },
            CandidateAction::MergeUnreviewed,
        ),
        (
            HotReloadEligibility::DocumentationOnly,
            CandidateAction::MergeDocumentation,
        ),
    ] {
        assert_eq!(
            offer(
                eligibility.clone(),
                BuildReadiness::Ready,
                CandidateRequest::AutomaticMerge
            ),
            Some(action),
            "{eligibility:?}"
        );
        assert_eq!(
            offer(
                eligibility.clone(),
                BuildReadiness::Required,
                CandidateRequest::AutomaticMerge
            ),
            None,
            "a commit its gate has not accepted is merged by nobody: {eligibility:?}"
        );
    }
    assert_eq!(
        offer(
            HotReloadEligibility::HotReloadable,
            BuildReadiness::Ready,
            CandidateRequest::Ordinary
        ),
        Some(CandidateAction::Try),
        "an ordinary press keeps its preview"
    );
    assert_eq!(
        offer(
            HotReloadEligibility::HotReloadable,
            BuildReadiness::Ready,
            CandidateRequest::UnreviewedMerge
        ),
        Some(CandidateAction::MergeUnreviewed),
        "a held Shift skips the preview just as the automatic merge does"
    );
}

#[test]
fn scoped_ownership_uses_installed_identity_and_inputs_including_removed_apps() {
    use seeddesk_asset_repositories::{
        installation::{self, Installation, InstalledApplication},
        lock::{self, LockPurpose, Wait},
        Locations, RepositoryName,
    };
    seeddesk_test_seal::seal_test!();
    let (temporary, _) = test_repository();
    let work = our_apps_work(&temporary, "hello");
    let locations = Locations::under_home(temporary.path());
    let name = RepositoryName::parse(&work.repository).unwrap();
    let ids = ["hello".to_owned()];
    let mut layer = crate::asset_repositories::user_layer::Layer::new();
    let check_identities = |layer: &crate::asset_repositories::user_layer::Layer| {
        scoped_repository_identities(
            temporary.path(),
            &locations,
            &ids,
            std::slice::from_ref(&work),
            layer,
        )
    };
    assert_eq!(
        check_identities(&layer).unwrap()["hello"],
        ExpectedUserApplication::Absent {}
    );
    let inputs = "a".repeat(64);
    layer.insert(
        "hello".to_owned(),
        crate::asset_repositories::user_layer::LayerEntry {
            repository: None,
            build_id: "installed-build".to_owned(),
            build_inputs: Some(inputs.clone()),
            offered: true,
            preview_suppressed: false,
        },
    );
    assert!(check_identities(&layer)
        .unwrap_err()
        .to_string()
        .contains("from elsewhere"));
    let held = lock::acquire(
        &lock::installation_lock(&locations),
        LockPurpose::Installation,
        Wait::Yes,
    )
    .unwrap()
    .unwrap();
    let mut record = Installation::default();
    record.applications.insert(
        "hello".to_owned(),
        InstalledApplication {
            title: "Hello".to_owned(),
            build: "desired-build".to_owned(),
            build_inputs: None,
            kept: "0123456789abcdef".to_owned(),
            installed: Some("installed-build".to_owned()),
            installed_inputs: Some(inputs.clone()),
            offered: true,
        },
    );
    installation::write(&locations, &name, &mut record, &held).unwrap();
    let expected = ExpectedUserApplication::Installed {
        build_id: "installed-build".to_owned(),
        build_inputs: Some(inputs.clone()),
    };
    assert_eq!(check_identities(&layer).unwrap()["hello"], expected);
    layer.get_mut("hello").unwrap().build_inputs = None;
    assert!(check_identities(&layer).is_err());
    layer.get_mut("hello").unwrap().build_inputs = Some(inputs.clone());
    record.applications.clear();
    record
        .removed
        .insert("hello".to_owned(), "installed-build".to_owned());
    record.removed_inputs.insert("hello".to_owned(), inputs);
    installation::write(&locations, &name, &mut record, &held).unwrap();
    assert_eq!(check_identities(&layer).unwrap()["hello"], expected);
    seeddesk_atomic_file::write(
        installation::record_path(&locations, &name),
        b"unreadable ownership record",
    )
    .unwrap();
    assert!(check_identities(&layer)
        .unwrap_err()
        .to_string()
        .contains("read ownership"));
    assert!(scoped_repository_identities(
        temporary.path(),
        &locations,
        &["seeddesk-only".to_owned()],
        &[],
        &layer
    )
    .unwrap()
    .is_empty());
}

#[test]
fn an_unavailable_scoped_preview_disables_try_and_retains_the_exact_attested_shift_merge() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 280).unwrap();
    let mut assessment = workspace.inspect().unwrap();
    assessment.eligibility = HotReloadEligibility::PreviewUnavailable {
        reason: SCOPED_PREVIEW_RESTART.to_owned(),
    };
    let offer = RangeOffer::of(&assessment, &workspace.base_branch, || {
        Ok(PreviewScope::Bundle)
    });
    assert_eq!(offer.word(), "try_disabled");
    assert!(offer
        .summary()
        .contains("Restart SeedDesk in the title bar"));
    assert!(offer
        .details()
        .iter()
        .any(|line| line.contains("Holding Shift")));
    assert_eq!(ready_action(&assessment, CandidateRequest::Ordinary), None);
    assert_eq!(
        ready_action(&assessment, CandidateRequest::UnreviewedMerge),
        Some(CandidateAction::MergeUnreviewed)
    );
    drop(temporary);
}

#[test]
fn documentation_control_describes_the_required_exact_commit_gate() {
    let workspace = test_assessment(&["docs/NOTES.md"], HotReloadEligibility::DocumentationOnly);
    for (running, expected) in [
        (false, "This exact Markdown-only commit has not passed the authoritative check. In this chat, run make check after committing every intended change."),
        (true, "The authoritative check for this exact Markdown-only commit is still running. Wait for it to finish."),
    ] {
        assert_eq!(blocked_try_reason_for_state(true, &workspace, BuildReadiness::Required, running, None, None, None).as_deref(), Some(expected));
        assert_eq!(candidate_action_for_state(true, &workspace, BuildReadiness::Required, None, None, None, CandidateRequest::Ordinary), None);
    }
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        Some(CandidateAction::MergeDocumentation)
    );
}

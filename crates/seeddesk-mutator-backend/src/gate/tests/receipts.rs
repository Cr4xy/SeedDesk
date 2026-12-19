use super::*;

#[test]
fn app_only_build_proof_retains_a_receipt_and_no_executables() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 75).unwrap();
    commit_example_app_change(&workspace);
    let (head_oid, preview) = prepare_brokered_build(&workspace, |_| Ok(())).unwrap();
    assert_eq!(
        preview,
        PreviewScope::registry(["example-app".to_owned()]).unwrap()
    );
    let scope = preview.gate_selection().unwrap().into_gate_scope().unwrap();
    assert_eq!(scope, GateScope::apps(["example-app".to_owned()]).unwrap());
    let proof = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap();
    let receipt = BuildReceipt::gated(head_oid, scope.clone()).with_app_size_advisories(vec![
        AppArtifactSizeAdvisory::new("example-app", APP_ARTIFACT_WARNING_BYTES + 1).unwrap(),
    ]);
    persist_protected_build(&proof, &receipt).unwrap();
    validate_protected_artifacts(&proof, false).unwrap();
    drop(proof);

    let (restored_receipt, restored) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the app-only receipt must survive restart");
    assert_eq!(restored_receipt, receipt);
    validate_protected_artifacts(&restored, false).unwrap();
    assert_eq!(fs::read_dir(restored.pinned_path()).unwrap().count(), 1);
}

#[test]
fn app_only_size_advisories_use_the_soft_threshold_and_hard_artifact_bound() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 176).unwrap();
    let release = workspace.path.join("target/release");
    fs::create_dir_all(&release).unwrap();
    let artifact = release.join("seeddesk-app-example-app");
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&artifact)
        .unwrap();
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700)).unwrap();
    let scope = GateScope::apps(["example-app".to_owned(), "removed-app".to_owned()]).unwrap();

    file.set_len(APP_ARTIFACT_WARNING_BYTES).unwrap();
    assert!(app_only_size_advisories(&workspace, &scope)
        .unwrap()
        .is_empty());

    file.set_len(APP_ARTIFACT_WARNING_BYTES + 1).unwrap();
    assert_eq!(
        app_only_size_advisories(&workspace, &scope).unwrap(),
        vec![AppArtifactSizeAdvisory::new("example-app", APP_ARTIFACT_WARNING_BYTES + 1).unwrap()]
    );

    file.set_len(seeddesk_core::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES + 1)
        .unwrap();
    assert!(
        app_only_size_advisories(&workspace, &scope).is_err(),
        "the advisory path must not soften the hard per-artifact bound"
    );
}

/// Verifies receipts record every gated asset-repo commit sorted by repo and round-trip; legacy
/// receipts without repo commits still decode as empty, while duplicate repos or none commits are
/// refused.
#[test]
fn a_build_receipt_names_the_asset_repository_commits_it_accepted() {
    let temporary = TempDir::new().unwrap();
    let head = "a".repeat(40);
    let receipt = BuildReceipt::gated(head.clone(), GateScope::apps(["hello".to_owned()]).unwrap())
        .with_repositories(vec![
            ("tools".to_owned(), "c".repeat(64)),
            ("our-apps".to_owned(), "b".repeat(40)),
        ]);
    assert_eq!(
        receipt.repositories,
        [
            ("our-apps".to_owned(), "b".repeat(40)),
            ("tools".to_owned(), "c".repeat(64)),
        ]
    );
    let path = temporary.path().join("receipt");
    seeddesk_atomic_file::write(&path, encode_build_receipt(&receipt)).unwrap();
    assert_eq!(read_build_receipt_file(&path, "receipt").unwrap(), receipt);

    seeddesk_atomic_file::write(
        &path,
        format!(
            "{APP_SIZE_BUILD_PROOF_RECEIPT_VERSION}\nhead {head}\nruntime-head {head}\nselection gate full\n"
        ),
    )
    .unwrap();
    assert!(read_build_receipt_file(&path, "receipt")
        .unwrap()
        .repositories
        .is_empty());
    for (line, why) in [
        (
            format!(
                "repository our-apps {}\nrepository our-apps {}\n",
                "b".repeat(40),
                "b".repeat(40)
            ),
            "twice",
        ),
        (
            "repository our-apps main\n".to_owned(),
            "a commit that is none",
        ),
        (
            format!("repository Our-Apps {}\n", "b".repeat(40)),
            "an invalid name",
        ),
    ] {
        seeddesk_atomic_file::write(
            &path,
            format!(
                "{BUILD_PROOF_RECEIPT_VERSION}\nhead {head}\nruntime-head {head}\nselection gate full\n{line}"
            ),
        )
        .unwrap();
        assert!(
            read_build_receipt_file(&path, "receipt").is_err(),
            "a receipt naming {why} is refused"
        );
    }
}

#[test]
fn a_diagnostic_vm_bundle_survives_restart_without_becoming_acceptance() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 175).unwrap();
    let head_oid = git_head(&workspace.path);
    let receipt = write_test_vm_lab_bundle(&workspace, &head_oid);

    assert!(
        !workspace.build_proof_path.exists(),
        "diagnostic output must never create an acceptance-proof path"
    );
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, None),
        BuildReadiness::Required,
        "a VM lab bundle cannot make Try or Merge ready"
    );
    let (restored_receipt, restored) = restore_vm_lab_bundle(&workspace)
        .unwrap()
        .expect("the exact diagnostic bundle survives a broker restart");
    assert_eq!(restored_receipt, receipt);
    assert!(!restored_receipt.accepted);
    validate_vm_lab_artifacts(&restored, true).unwrap();

    let forged = workspace.path.join("forged-lab-receipt");
    seeddesk_atomic_file::write(
        &forged,
        format!("{VM_LAB_RECEIPT_VERSION}\nhead {head_oid}\naccepted true\n"),
    )
    .unwrap();
    fs::set_permissions(&forged, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(
        read_vm_lab_receipt(&forged).is_err(),
        "the diagnostic receipt grammar must fail closed on an acceptance claim"
    );
}

#[test]
fn protected_release_output_accepts_arbitrary_executables_and_is_independent() {
    let directory = TempDir::new().unwrap();
    let publication =
        ProtectedArtifactDirectory::create(directory.path().join("durable-proof")).unwrap();
    let handoff =
        BuildArtifactHandoff::with_publication(publication, ArtifactHandoffKind::Accepted).unwrap();
    let names = [
        "seeddesk",
        "seeddeskctl",
        "seeddesk-desktop",
        "seeddesk-renderer",
        "seeddesk-mutator",
        "seeddesk-merge-manager",
        "future-application",
        "another-output",
    ];
    for name in names {
        let source = directory.path().join(name);
        let bytes = format!("exact release bytes for {name}");
        write_file_with_mode(&source, &bytes, 0o500);
        handoff
            .publication
            .store(OsStr::new(name), &source)
            .unwrap();

        write_file_with_mode(&source, b"post-handoff replacement", 0o700);
    }
    let receipt = BuildReceipt::gated("test-head", GateScope::Full);
    persist_protected_build(&handoff.publication, &receipt).unwrap();
    validate_protected_artifacts(&handoff.publication, true).unwrap();
    for name in names {
        assert_eq!(
            fs::read(handoff.publication.publication_path(name)).unwrap(),
            format!("exact release bytes for {name}").as_bytes()
        );
    }
}

#[test]
fn a_vm_lab_freeze_reuses_apps_but_keeps_the_instrumented_fault_catalog() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 82).unwrap();
    write_test_release_outputs(&workspace);
    let fault_release = workspace.path.join(".artifacts/fault-target/release");
    for name in [
        "seeddesk",
        "seeddeskctl",
        "seeddesk-desktop",
        "seeddesk-renderer",
        "seeddesk-app-catalog",
    ] {
        write_file_with_mode(
            &fault_release.join(name),
            format!("instrumented {name}"),
            0o700,
        );
    }

    let publication = ProtectedArtifactDirectory::new().unwrap();
    let handoff =
        BuildArtifactHandoff::with_publication(publication, ArtifactHandoffKind::VmLab).unwrap();
    freeze_build_artifacts(&workspace, &"a".repeat(40), &GateScope::Full, &handoff).unwrap();

    assert_eq!(
        fs::read(
            handoff
                .publication
                .publication_path("seeddesk-app-future-fault")
        )
        .unwrap(),
        b"future"
    );
    assert_eq!(
        fs::read(
            handoff
                .publication
                .publication_path("seeddesk-app-catalog-fault")
        )
        .unwrap(),
        b"instrumented seeddesk-app-catalog"
    );
}

#[test]
fn durable_build_proof_reopens_and_rejects_unsafe_metadata() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 72).unwrap();
    let head_oid = git_head(&workspace.path);
    let receipt = write_test_protected_build(&workspace, &head_oid);

    let (restored_receipt, restored) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the completed proof must survive reopening");
    assert_eq!(restored_receipt, receipt);
    validate_protected_artifacts(&restored, true).unwrap();
    drop(restored);

    let durable_receipt = workspace.build_proof_path.join(BUILD_PROOF_RECEIPT_NAME);
    fs::set_permissions(&durable_receipt, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(restore_protected_build(&workspace).is_err());
    assert!(
        !workspace.build_proof_path.exists(),
        "an invalid proof must be discarded rather than offered after restart"
    );
}

/// A rolling-upgrade chat without a copied baseline may still keep its
/// receipt-only app proof across a restart, naming what its gate ran.
#[test]
fn an_app_only_proof_restores_the_applications_its_gate_ran() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 91).unwrap();
    let scope = GateScope::apps(["first-app".to_owned(), "second-app".to_owned()]).unwrap();
    let receipt = BuildReceipt::gated("d".repeat(40), scope.clone());
    let proof = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap();
    persist_protected_build(&proof, &receipt).unwrap();
    drop(proof);

    let (restored, protected) = restore_protected_build(&workspace)
        .unwrap()
        .expect("an applications proof survives restart");
    assert_eq!(restored, receipt);
    assert_eq!(
        restored.gate_scope().unwrap().application_ids(),
        ["first-app", "second-app"]
    );
    validate_protected_artifacts(&protected, false).unwrap();
}

#[test]
fn candidate_identity_reads_the_retained_output_without_executing_it() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 16).unwrap();
    let head_oid = git_head(&workspace.path);
    let release = workspace.path.join("target/release");
    let side_effect = workspace.path.join("release-output-was-executed");
    write_file_with_mode(
        &release.join("seeddesk-desktop"),
        format!("#!/bin/sh\ntouch '{}'\n", side_effect.display()),
        0o700,
    );
    let receipt = write_test_protected_build(&workspace, &head_oid);
    assert_eq!(receipt.head_oid, head_oid);
    let (_restored_receipt, protected) = restore_protected_build(&workspace)
        .unwrap()
        .expect("restore retained test output");
    let candidate_id = expected_candidate_id(&protected).unwrap();
    assert_eq!(candidate_id.len(), 64);
    assert!(!side_effect.exists());

    seeddesk_atomic_file::write(
        release.join("seeddesk-desktop"),
        b"mutated after successful build",
    )
    .unwrap();
    assert_eq!(expected_candidate_id(&protected).unwrap(), candidate_id);
    assert!(!side_effect.exists());
}

#[test]
fn build_readiness_requires_broker_attestation_and_uses_the_protected_snapshot() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 20).unwrap();
    let head_oid = commit_repo_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"built\"); }\n",
        "built generation",
    );

    let before = build_input_stamp(&workspace, &head_oid);
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, None),
        BuildReadiness::Required
    );
    write_test_release_outputs(&workspace);
    let built = build_input_stamp(&workspace, &head_oid);
    assert_ne!(before, built);
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, None),
        BuildReadiness::Required,
        "chat-writable release output cannot authorize Try"
    );
    let attestation = write_test_protected_build(&workspace, &head_oid);
    assert_eq!(
        attestation.gate_scope(),
        Some(&GateScope::Full),
        "a complete generation's receipt keeps the one route every bundle proof reads as"
    );
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, Some(&attestation)),
        BuildReadiness::Ready
    );

    seeddesk_atomic_file::write(
        workspace.path.join("target/release/seeddesk-desktop"),
        b"changed after the receipt",
    )
    .unwrap();
    assert_ne!(built, build_input_stamp(&workspace, &head_oid));
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, Some(&attestation)),
        BuildReadiness::Ready,
        "the broker-owned snapshot, not later chat-writable Cargo output, is the accepted build"
    );
}

/// Abstract socket names stay bound while any forked child holds the listener fd pre-exec; dropping
/// the handoff must end its listener so callers are refused immediately rather than queued behind
/// that child.
#[test]
fn a_dropped_artifact_handoff_refuses_at_once_while_a_fork_holds_its_listener() {
    use std::os::linux::net::SocketAddrExt;
    let handoff = BuildArtifactHandoff::with_publication(
        ProtectedArtifactDirectory::new().unwrap(),
        ArtifactHandoffKind::Accepted,
    )
    .unwrap();
    let name = handoff
        .socket_name
        .strip_prefix('@')
        .unwrap()
        .as_bytes()
        .to_vec();
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(handoff);
    let address = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
    let refused = UnixStream::connect_addr(&address).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
}

#[test]
fn a_deferred_runtime_is_a_receipt_alone_until_a_preview_build_completes_it() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 76).unwrap();
    let head_oid = git_head(&workspace.path);

    // A complete generation's acceptance whose gate built no runtime: the
    // receipt alone, in the version only a deferred runtime is written in.
    let deferred = BuildReceipt::gated(&head_oid, GateScope::Full).with_runtime_deferred();
    assert!(deferred.awaits_runtime());
    let encoded = String::from_utf8(crate::gate::artifacts::receipts::encode_build_receipt(
        &deferred,
    ))
    .unwrap();
    assert!(
        encoded.starts_with("seeddesk-mutator-build-proof-v8\n"),
        "{encoded}"
    );
    let proof = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap();
    persist_protected_build(&proof, &deferred).unwrap();
    assert!(
        !crate::gate::candidate::accepted_proof_is_bootable(&deferred, &proof),
        "a guest cannot boot a runtime nobody built"
    );
    drop(proof);
    let (restored, restored_proof) = restore_protected_build(&workspace)
        .unwrap()
        .expect("a deferred acceptance survives a restart");
    assert_eq!(restored, deferred);
    assert_eq!(
        fs::read_dir(restored_proof.pinned_path()).unwrap().count(),
        1
    );
    drop(restored_proof);

    // A registry preview also survives restart with its payloads deferred,
    // in a version older hosts cannot mistake for ready app outputs.
    let registry = BuildReceipt::gated(
        &head_oid,
        GateScope::apps(["example-app".to_owned()]).unwrap(),
    )
    .with_runtime_deferred();
    let elsewhere = TempDir::new().unwrap();
    let other = ProtectedArtifactDirectory::create(elsewhere.path().join("proof")).unwrap();
    persist_protected_build(&other, &registry).unwrap();
    let encoded = fs::read_to_string(other.pinned_path().join(BUILD_PROOF_RECEIPT_NAME)).unwrap();
    assert!(encoded.starts_with("seeddesk-mutator-build-proof-v9\n"));
    assert_eq!(
        crate::gate::artifacts::receipts::read_build_receipt_file(
            &other.pinned_path().join(BUILD_PROOF_RECEIPT_NAME),
            "deferred apps"
        )
        .unwrap(),
        registry
    );
    assert!(!crate::gate::candidate::accepted_proof_is_bootable(
        &registry, &other
    ));

    // A preview build freezes the runtime beside the proof, persists the
    // whole receipt there and exchanges it into the deferred proof's place.
    let staging = crate::gate::artifacts::receipts::preview_build_staging_path(&workspace).unwrap();
    assert_eq!(staging.parent(), workspace.build_proof_path.parent());
    let staged = ProtectedArtifactDirectory::create(staging.clone()).unwrap();
    let release = TempDir::new().unwrap();
    for name in [
        "seeddesk",
        "seeddesk-desktop",
        "seeddesk-renderer",
        "seeddesk-app-catalog",
    ] {
        let source = release.path().join(name);
        write_file_with_mode(&source, format!("{name} release bytes"), 0o500);
        staged.store(OsStr::new(name), &source).unwrap();
    }
    let complete = BuildReceipt::gated(&head_oid, GateScope::Full);
    persist_protected_build(&staged, &complete).unwrap();
    let installed =
        crate::gate::artifacts::receipts::install_preview_build(&workspace, &staged).unwrap();
    drop(staged);
    assert!(
        !staging.exists(),
        "the deferred proof the exchange moved aside is gone"
    );
    assert_eq!(
        fs::read(installed.publication_path("seeddesk-desktop")).unwrap(),
        b"seeddesk-desktop release bytes"
    );
    drop(installed);
    let (restored, restored_proof) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the completed proof survives a restart");
    assert_eq!(restored, complete);
    assert!(!restored.awaits_runtime());
    validate_protected_artifacts(&restored_proof, true).unwrap();
    assert!(
        fs::read_to_string(workspace.build_proof_path.join(BUILD_PROOF_RECEIPT_NAME))
            .unwrap()
            .starts_with("seeddesk-mutator-build-proof-v7\n"),
        "a receipt with its runtime keeps the version every Mutator reads"
    );
}

#[test]
fn an_acceptance_handoff_takes_the_gates_word_that_it_deferred_the_runtime() {
    use std::io::{Read as _, Write as _};
    use std::os::linux::net::SocketAddrExt;
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 77).unwrap();
    let head_oid = "d".repeat(40);
    let ask = |socket: &str, credential: &str| -> Vec<u8> {
        let name = socket.strip_prefix('@').unwrap().as_bytes().to_vec();
        let address = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
        let mut stream = UnixStream::connect_addr(&address).unwrap();
        stream
            .write_all(
                format!("{ARTIFACT_HANDOFF_PROTOCOL_MAGIC} {credential} deferred\n").as_bytes(),
            )
            .unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        answer
    };
    let serve = |handoff: BuildArtifactHandoff, cancelled: &Arc<seeddesk_wait::Flag>| {
        let workspace = workspace.clone();
        let head_oid = head_oid.clone();
        let cancelled = Arc::clone(cancelled);
        std::thread::spawn(move || {
            serve_build_artifact_handoff(
                handoff,
                workspace,
                crate::gate::artifacts::protected::HandoffHead::new(&head_oid),
                GateScope::Full,
                cancelled,
                None,
            )
        })
    };

    let deferring = BuildArtifactHandoff::durable(&workspace.build_proof_path)
        .unwrap()
        .accepting_deferral();
    let (socket, credential) = (deferring.socket_name.clone(), deferring.credential.clone());
    let cancelled = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let server = serve(deferring, &cancelled);
    assert_eq!(ask(&socket, &credential), b"deferred\n");
    let (receipt, proof) = server
        .join()
        .unwrap()
        .unwrap()
        .expect("the deferral is the gate's answer");
    assert!(receipt.awaits_runtime());
    assert_eq!(receipt.head_oid, head_oid);
    assert_eq!(fs::read_dir(proof.pinned_path()).unwrap().count(), 0);
    drop(proof);

    // Any other handoff never answers it: the gate waits in vain and fails,
    // rather than pass with nothing frozen for a caller that needed it.
    let freezing = BuildArtifactHandoff::with_publication(
        ProtectedArtifactDirectory::new().unwrap(),
        ArtifactHandoffKind::Accepted,
    )
    .unwrap();
    assert!(!freezing.accepts_deferral());
    let (socket, credential) = (freezing.socket_name.clone(), freezing.credential.clone());
    let cancelled = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let server = serve(freezing, &cancelled);
    assert_eq!(ask(&socket, &credential), b"");
    cancelled.raise();
    assert!(server.join().unwrap().unwrap().is_none());
}

#[test]
fn contract_receipts_preserve_exact_compatibility_separately_from_source() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("receipt");
    let receipt = BuildReceipt::gated("1".repeat(40), GateScope::Full)
        .with_contract_key(Some(seeddesk_desktop_contract::current()));
    seeddesk_atomic_file::write(&path, encode_build_receipt(&receipt)).unwrap();
    assert_eq!(read_build_receipt_file(&path, "fixture").unwrap(), receipt);
    let mut changed = receipt.clone();
    changed.contract_key = Some(seeddesk_core::desktop_contract::ContractKey::from_digest(
        [0; 32],
    ));
    assert_ne!(
        encode_build_receipt(&changed),
        encode_build_receipt(&receipt)
    );
    let legacy = receipt.with_contract_key(None);
    seeddesk_atomic_file::write(&path, encode_build_receipt(&legacy)).unwrap();
    assert_eq!(read_build_receipt_file(&path, "fixture").unwrap(), legacy);
}

#[test]
fn generation_release_outputs_requires_and_hashes_seeddesk_renderer() {
    let source = TempDir::new().unwrap();
    for (name, bytes) in [
        ("seeddesk-desktop", b"desktop-v1".as_slice()),
        ("seeddesk-app-catalog", b"catalog-v1".as_slice()),
    ] {
        write_file_with_mode(&source.path().join(name), bytes, 0o700);
    }

    let missing_renderer = ProtectedArtifactDirectory::new().unwrap();
    for name in ["seeddesk-desktop", "seeddesk-app-catalog"] {
        missing_renderer
            .store(OsStr::new(name), &source.path().join(name))
            .unwrap();
    }
    let error = generation_release_outputs(&missing_renderer)
        .err()
        .expect("missing seeddesk-renderer must fail");
    assert!(
        format!("{error:#}").contains("seeddesk-renderer"),
        "{error:#}"
    );

    let renderer_v1 = source.path().join("seeddesk-renderer-v1");
    let renderer_v2 = source.path().join("seeddesk-renderer-v2");
    write_file_with_mode(&renderer_v1, b"renderer-v1", 0o700);
    write_file_with_mode(&renderer_v2, b"renderer-v2", 0o700);

    let first = ProtectedArtifactDirectory::new().unwrap();
    let second = ProtectedArtifactDirectory::new().unwrap();
    for (protected, renderer) in [(&first, &renderer_v1), (&second, &renderer_v2)] {
        for name in ["seeddesk-desktop", "seeddesk-app-catalog"] {
            protected
                .store(OsStr::new(name), &source.path().join(name))
                .unwrap();
        }
        protected
            .store(OsStr::new("seeddesk-renderer"), renderer)
            .unwrap();
    }

    let outputs = generation_release_outputs(&first).unwrap();
    assert_eq!(outputs.desktop, "seeddesk-desktop");
    assert_eq!(outputs.renderer, "seeddesk-renderer");
    assert!(!outputs.applications.contains_key("renderer"));
    assert_ne!(
        expected_candidate_id(&first).unwrap(),
        expected_candidate_id(&second).unwrap()
    );
}

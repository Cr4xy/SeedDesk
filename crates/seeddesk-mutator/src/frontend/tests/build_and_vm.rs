use super::*;
use crate::frontend::headless::HeadlessMutator;

fn await_retired_attempt(broker: &ChatBuildBroker) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    crate::gate::await_gate_activity_with(
        || seeddesk_test_seal::hang_guard::remaining(deadline),
        || broker.active_builds.load(Ordering::Acquire) == 0,
        || "broker attempt did not retire".to_owned(),
    );
}

fn await_file(path: &Path, what: &str) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    assert!(
        seeddesk_wait::Changes::of(path.parent().unwrap())
            .unwrap()
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || path.exists()
            )
            .unwrap(),
        "{what}"
    );
}

fn run_broker_request(broker: &ChatBuildBroker, kind: BuildRequestKind) -> (i32, Vec<u8>, Vec<u8>) {
    let barrier = Arc::new(Barrier::new(2));
    let access = broker.access().clone();
    let client_barrier = Arc::clone(&barrier);
    let client = thread::spawn(move || run_test_broker_client_for(access, client_barrier, kind));
    barrier.wait();
    let out = client.join().unwrap();
    await_retired_attempt(broker);
    out
}

fn test_vm_status(phase: &str) -> VmStatusWire {
    VmStatusWire {
        phase: phase.to_owned(),
        detail: None,
        revision_oid: None,
        incarnation: None,
        accepted: false,
        profile: None,
        grant_available: false,
        release_available: true,
        failure: None,
        archived: false,
    }
}

fn sample_ready_facts() -> vm_lease::VmReadyFacts {
    vm_lease::VmReadyFacts {
        slot: 1,
        width: 1_280,
        height: 800,
        applications: vec!["notepad".to_owned()],
        outputs: vec![0],
        touchscreen: true,
        relative_pointer: true,
        touchpad: true,
        guest_output_audio: true,
        stylus: false,
        source_root: "/home/seedtest/SeedDesk".to_owned(),
        desktop_ready: true,
        desktop_failure: None,
    }
}

#[track_caller]
fn stored_shared_entry(identity: &str, chat: u64) -> (tempfile::TempDir, ChatEntry) {
    let (temporary, store) = test_chat_store();
    drop(
        store
            .create_recorder(&test_created_record(identity, chat))
            .unwrap(),
    );
    let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
    (temporary, shared_entry_from_log(&store, loaded))
}

#[test]
fn preview_classification_receipts_and_settings_compat() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 76).unwrap();

    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
    seeddesk_atomic_file::write(workspace.path.join("NOTES.md"), "a note\n").unwrap();
    run_git(&workspace.path, &["add", "NOTES.md"]);
    run_git(&workspace.path, &["commit", "-q", "-m", "note"]);
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Documentation
    );

    let app_dir = workspace.path.join("apps/notepad/src");
    fs::create_dir_all(&app_dir).unwrap();
    seeddesk_atomic_file::write(app_dir.join("main.rs"), "fn main() {}\n").unwrap();
    run_git(&workspace.path, &["add", "apps"]);
    run_git(&workspace.path, &["commit", "-q", "-m", "change notepad"]);
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::registry(["notepad".to_owned()]).unwrap()
    );

    let mutator_dir = workspace.path.join("crates/seeddesk-mutator/src");
    fs::create_dir_all(&mutator_dir).unwrap();
    seeddesk_atomic_file::write(mutator_dir.join("main.rs"), "fn main() {}\n").unwrap();
    run_git(&workspace.path, &["add", "crates"]);
    run_git(&workspace.path, &["commit", "-q", "-m", "change mutator"]);
    let preview = chat_preview_scope(&workspace).unwrap();
    assert_eq!(preview, PreviewScope::Bundle);
    assert_eq!(preview.hand_over(), "runtime");
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );

    // Module stops being previewable the moment broker code reaches it.
    let ws2 = ChatWorkspace::create(&repository, 23).unwrap();
    seeddesk_atomic_file::write(ws2.path.join("src/notepad.rs"), "// edited\n").unwrap();
    run_git(
        &ws2.path,
        &["commit", "-qam", "change an application module"],
    );
    assert_eq!(
        ws2.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
    seeddesk_atomic_file::write(
        ws2.path.join("src/compositor.rs"),
        "pub fn run() { crate::notepad::edit() }\n",
    )
    .unwrap();
    run_git(&ws2.path, &["commit", "-qam", "reach it from the broker"]);
    assert!(matches!(
        ws2.inspect().unwrap().eligibility,
        HotReloadEligibility::MergeWithoutPreview { stable_paths, .. }
            if stable_paths == vec!["src/compositor.rs".to_owned(), "src/notepad.rs".to_owned()]
    ));

    for path in [
        "tests/vm/cache/forced-input",
        "tests/vm/artifacts/run/result",
        "tests/__pycache__/case.pyc",
        "docs/generated.pyc",
    ] {
        assert!(forbidden_proposal_input(path), "{path}");
    }
    for path in ["tests/vm/vm_test.py", "src/compositor.rs", "docs/notes.md"] {
        assert!(!forbidden_proposal_input(path), "{path}");
    }
    assert!(matches!(
        classify_hot_reload(
            Path::new("/nonexistent"),
            "",
            "",
            &[
                "src/compositor.rs".to_owned(),
                "tests/vm/cache/poison".to_owned()
            ],
            false,
        ),
        HotReloadEligibility::ManualRequired { .. }
    ));
    assert!(gate_left_a_bootable_generation(&GateScope::Full));
    assert!(gate_left_a_bootable_generation(
        &GateScope::desktop(["notepad".to_owned()]).unwrap()
    ));
    assert!(gate_left_a_bootable_generation(&GateScope::Mutator));
    assert!(!gate_left_a_bootable_generation(
        &GateScope::apps(["notepad".to_owned()]).unwrap()
    ));

    let head_oid = "c".repeat(40);
    let dir = TempDir::new().unwrap();
    for (idx, scope) in [
        GateScope::Full,
        GateScope::Mutator,
        GateScope::desktop(Vec::new()).unwrap(),
        GateScope::desktop(["notepad".to_owned(), "paint".to_owned()]).unwrap(),
        GateScope::apps(["notepad".to_owned(), "paint".to_owned()]).unwrap(),
        GateScope::mutator_apps(["notepad".to_owned()]).unwrap(),
        GateScope::desktop_mutator(Vec::new()).unwrap(),
        GateScope::desktop_mutator(["notepad".to_owned()]).unwrap(),
    ]
    .into_iter()
    .enumerate()
    {
        let receipt = BuildReceipt::gated(head_oid.clone(), scope);
        let path = dir.path().join(format!("receipt-{idx}"));
        seeddesk_atomic_file::write(&path, encode_build_receipt(&receipt)).unwrap();
        assert_eq!(read_build_receipt_file(&path, "test").unwrap(), receipt);
    }
    assert!(String::from_utf8(encode_build_receipt(&BuildReceipt::gated(
        head_oid.clone(),
        GateScope::apps(["paint".to_owned(), "notepad".to_owned()]).unwrap(),
    )))
    .unwrap()
    .ends_with("\nselection gate apps notepad paint\n"));
    assert!(String::from_utf8(encode_build_receipt(&BuildReceipt::gated(
        head_oid.clone(),
        GateScope::desktop(["paint".to_owned(), "notepad".to_owned()]).unwrap(),
    )))
    .unwrap()
    .ends_with("\nselection gate desktop notepad paint\n"));
    let doc = BuildReceipt::documentation(&head_oid, "b".repeat(40));
    let doc_path = dir.path().join("doc-receipt");
    seeddesk_atomic_file::write(&doc_path, encode_build_receipt(&doc)).unwrap();
    assert_eq!(read_build_receipt_file(&doc_path, "doc").unwrap(), doc);

    let b40 = "b".repeat(40);
    let big = 65 * 1024 * 1024;
    for (name, contents) in [
        ("legacy-v3", format!("seeddesk-mutator-build-proof-v3\nhead {head_oid}\nscope full\n")),
        ("unknown-route", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope everything\n")),
        ("empty-apps", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope apps\n")),
        ("unsorted-apps", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope apps paint notepad\n")),
        ("bad-app", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope apps Not_An_App\n")),
        ("mutator-apps", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope mutator paint\n")),
        ("unsorted-desktop", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nscope desktop paint notepad\n")),
        ("bad-head", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead not-an-oid\nruntime-head {b40}\nselection none\n")),
        ("bad-runtime", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head not-an-oid\nselection none\n")),
        ("runtime-mismatch", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head {b40}\nselection gate full\n")),
        ("no-gate-size", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head {b40}\nselection none\napp-size paint {big}\n")),
        ("size-outside-scope", format!("{BUILD_PROOF_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head {head_oid}\nselection gate apps notepad\napp-size paint {big}\n")),
    ] {
        let path = dir.path().join(name);
        seeddesk_atomic_file::write(&path, contents).unwrap();
        assert!(read_build_receipt_file(&path, "test").is_err(), "{name}");
    }

    let store = MutatorSettingsStore::open(&repository).unwrap();
    seeddesk_atomic_file::write(&store.path, br#"{"schema":1,"read_only_mounts":[]}"#).unwrap();
    let s = store.load().unwrap();
    assert_eq!(s.cpu_target_percent, None);
    assert!(s.build_previews_on_demand);
    seeddesk_atomic_file::write(
        &store.path,
        br#"{"schema":1,"read_only_mounts":[],"vm_slot_count":65,"gate_slot_count":5}"#,
    )
    .unwrap();
    assert_eq!(store.load().unwrap().cpu_target_percent, None);
    seeddesk_atomic_file::write(
        &store.path,
        br#"{"schema":1,"read_only_mounts":[],"cpu_target_percent":65}"#,
    )
    .unwrap();
    assert_eq!(store.load().unwrap().cpu_target_percent, Some(65));
    for refused in [5, 101] {
        seeddesk_atomic_file::write(
            &store.path,
            format!(r#"{{"schema":1,"read_only_mounts":[],"cpu_target_percent":{refused}}}"#),
        )
        .unwrap();
        assert!(store.load().is_err());
    }
    seeddesk_atomic_file::write(
        &store.path,
        br#"{"schema":1,"read_only_mounts":[],"future_intensity":12,"future_option":"kept"}"#,
    )
    .unwrap();
    store.set_build_previews_on_demand(false).unwrap();
    let fields: serde_json::Value =
        serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
    assert_eq!(fields["future_intensity"], 12);
    assert_eq!(fields["future_option"], "kept");
    assert!(!store.load().unwrap().build_previews_on_demand);
}

#[test]
fn canonical_inheritance_and_x_server_seeding() {
    let (temporary, repository) = test_repository();
    let ws_empty = ChatWorkspace::create(&repository, 76).unwrap();
    assert_eq!(
        inherit_while_canonical_operation_is_locked(&ws_empty).unwrap(),
        None
    );
    assert!(!ws_empty.build_proof_path.exists());

    let ws_locked = ChatWorkspace::create(&repository, 75).unwrap();
    let ws_pristine = ChatWorkspace::create(&repository, 74).unwrap();
    let ws_after_advance = ChatWorkspace::create(&repository, 79).unwrap();
    let head = checkout_git_stdout(
        &repository,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        "HEAD",
    )
    .unwrap()
    .trim()
    .to_owned();
    let release = temporary.path().join("accepted-release");
    write_test_release_outputs_at(&release);
    let accepted_candidate = test_candidate_id_for_release_outputs(&release);
    drop(
        retain_canonical_build(
            &ws_empty.common_git_directory,
            &release,
            &head,
            &GateScope::Full,
        )
        .unwrap(),
    );

    let locked_receipt = inherit_while_canonical_operation_is_locked(&ws_locked)
        .unwrap()
        .expect("stored baseline inherited while canonical build lock held");
    assert_eq!(locked_receipt.head_oid, head);
    assert!(ws_locked.build_proof_path.exists());

    let receipt = inherit_canonical_build(&ws_pristine)
        .unwrap()
        .expect("inherited canonical proof");
    assert_eq!(receipt, BuildReceipt::gated(&head, GateScope::Full));
    let (restored_receipt, protected) = restore_protected_build(&ws_pristine).unwrap().unwrap();
    assert_eq!(restored_receipt, receipt);
    assert_eq!(
        expected_candidate_id(&protected).unwrap(),
        accepted_candidate
    );
    assert_eq!(
        inspect_build_readiness(&ws_pristine, &head, Some(&restored_receipt)),
        BuildReadiness::Ready
    );
    let untouched = ws_pristine.inspect().unwrap();
    assert_eq!(untouched.eligibility, HotReloadEligibility::NoChanges);
    assert_eq!(
        candidate_action_for_state(
            true,
            &untouched,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary,
        ),
        None
    );

    commit_file(
        &repository,
        "canonical-next",
        "new canonical commit\n",
        "advance canonical",
    );
    assert_eq!(
        inherit_canonical_build(&ws_after_advance)
            .unwrap()
            .unwrap()
            .head_oid,
        head
    );

    seeddesk_atomic_file::write(release.join("seeddesk-desktop"), b"later canonical desktop")
        .unwrap();
    prune_canonical_builds_for_test(&ws_pristine, &"f".repeat(40));
    assert_eq!(
        fs::read(protected.publication_path("seeddesk-desktop")).unwrap(),
        b"desktop"
    );

    commit_file(&ws_pristine.path, "chat-change", "changed\n", "change chat");
    let changed_head = test_git_stdout(
        &ws_pristine.path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
    .unwrap();
    assert_eq!(
        inspect_build_readiness(&ws_pristine, changed_head.trim(), Some(&receipt)),
        BuildReadiness::Required
    );

    let (temporary_x, repo_x) = test_repository();
    fs::create_dir_all(repo_x.join("scripts")).unwrap();
    commit_file(
        &repo_x,
        "scripts/xwayland_server.py",
        "print('managed X server recipe')\n",
        "add X server recipe",
    );
    let (identity, receipt_bytes) = write_built_x_server_cache_entry(&repo_x, b"built X server");
    let ws_valid = ChatWorkspace::create(&repo_x, 91).unwrap();
    let seeded = ws_valid
        .path
        .join(MANAGED_X_SERVER_CACHE_RELATIVE)
        .join(&identity);
    assert_eq!(
        fs::read(seeded.join(MANAGED_X_SERVER_ARTIFACT_NAME)).unwrap(),
        b"built X server"
    );
    assert_eq!(
        fs::read(seeded.join(MANAGED_X_SERVER_RECEIPT_NAME)).unwrap(),
        receipt_bytes
    );
    assert_eq!(
        ws_valid.inspect().unwrap().eligibility,
        HotReloadEligibility::NoChanges
    );
    seeddesk_atomic_file::write(seeded.join("kept"), b"the chat's own").unwrap();
    assert_eq!(seed_managed_x_server_cache(&ws_valid).unwrap(), None);
    assert_eq!(fs::read(seeded.join("kept")).unwrap(), b"the chat's own");
    assert_eq!(
        fs::read(seeded.join(MANAGED_X_SERVER_ARTIFACT_NAME)).unwrap(),
        b"built X server"
    );

    seeddesk_atomic_file::write(
        repo_x
            .join(MANAGED_X_SERVER_CACHE_RELATIVE)
            .join(&identity)
            .join(MANAGED_X_SERVER_ARTIFACT_NAME),
        b"half of a rebuilt server",
    )
    .unwrap();
    let ws_torn = ChatWorkspace::create(&repo_x, 92).unwrap();
    assert!(!ws_torn
        .path
        .join(MANAGED_X_SERVER_CACHE_RELATIVE)
        .join(&identity)
        .exists());

    write_built_x_server_cache_entry(&repo_x, b"built X server");
    commit_file(
        &repo_x,
        "scripts/xwayland_server.py",
        "print('a changed managed X server recipe')\n",
        "change X server recipe",
    );
    let ws_stale = ChatWorkspace::create(&repo_x, 93).unwrap();
    assert!(!ws_stale.path.join(MANAGED_X_SERVER_CACHE_RELATIVE).exists());

    // The cache is created and written only through held folders: a link
    // the chat left on the way refuses the seeding, and nothing is created
    // where it points.
    write_built_x_server_cache_entry(&repo_x, b"built X server");
    let elsewhere = temporary_x.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::create_dir_all(ws_stale.path.join("target")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, ws_stale.path.join("target/seeddesk-xwayland")).unwrap();
    let refused = seed_managed_x_server_cache(&ws_stale).unwrap_err();
    assert!(
        format!("{refused:#}").contains("is in the way"),
        "{refused:#}"
    );
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn broker_auth_env_script_and_focused_vm() {
    let inherited = [
        ("HOME", "/safe/home"),
        ("USER", "seeddesk-test"),
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "C.UTF-8"),
        ("CARGO_HOME", "/safe/home/.cargo"),
        ("RUSTUP_HOME", "/safe/home/.rustup"),
        ("OPENAI_API_KEY", "must-not-cross"),
        ("ANTHROPIC_API_KEY", "must-not-cross"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "must-not-cross"),
        (ISOLATED_VALIDATION_ENV, "must-not-cross"),
        ("SSH_AUTH_SOCK", "/run/user/1000/agent.sock"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("UNLISTED_AMBIENT_SECRET", "must-not-cross"),
    ]
    .into_iter()
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let mut cmd = Command::new("/usr/bin/env");
    cmd.env("PREEXISTING_SECRET", "must-also-be-cleared");
    configure_brokered_build_environment(&mut cmd, inherited);
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    let env_lines: BTreeSet<_> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    for expected in [
        "HOME=/safe/home",
        "USER=seeddesk-test",
        "PATH=/usr/bin:/bin",
        "LANG=C.UTF-8",
        "CARGO_HOME=/safe/home/.cargo",
        "RUSTUP_HOME=/safe/home/.rustup",
        "TMPDIR=/tmp",
        "TMP=/tmp",
        "TEMP=/tmp",
    ] {
        assert!(env_lines.contains(expected), "missing {expected}");
    }
    assert!(env_lines.iter().all(|e| !e.contains("must-not-cross")));
    assert!(!env_lines.contains("PREEXISTING_SECRET=must-also-be-cleared"));
    assert!(!env_lines
        .iter()
        .any(|e| e.starts_with("SSH_AUTH_SOCK=") || e.starts_with("DBUS_SESSION_BUS_ADDRESS=")));

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scripts = root.join("scripts");
    fs::create_dir(&scripts).unwrap();
    let build_script = scripts.join("check.sh");
    seeddesk_atomic_file::write(
        &build_script,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/check.sh"
        )),
    )
    .unwrap();
    seeddesk_atomic_file::write(scripts.join("flake_gate.py"), "import sys\nsys.exit(0)\n")
        .unwrap();
    let client = root.join("trusted-client");
    seeddesk_atomic_file::write(&client, "#!/bin/sh\nprintf '%s\\n' \"$1\"\nexit 23\n").unwrap();
    fs::set_permissions(&client, fs::Permissions::from_mode(0o700)).unwrap();

    let delegated = Command::new("/bin/sh")
        .arg(&build_script)
        .env("SEEDDESK_MUTATOR_WORKTREE", root)
        .env(BUILD_BROKER_SOCKET_ENV, "/private/build.sock")
        .env(
            BUILD_BROKER_CREDENTIAL_ENV,
            "0123456789abcdef0123456789abcdef",
        )
        .env(BUILD_BROKER_CLIENT_ENV, &client)
        .env_remove(BUILD_BROKER_ACTIVE_ENV)
        .output()
        .unwrap();
    assert_eq!(delegated.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(delegated.stdout).unwrap(),
        format!("{BUILD_BROKER_CLIENT_ARGUMENT}\n")
    );
    assert!(delegated.stderr.is_empty());

    for (active, isolated, sock, expected_err) in [
        (
            None,
            None,
            Some("/private/build.sock"),
            "complete authenticated build broker environment",
        ),
        (None, None, None, "refusing to run an unbrokered build"),
        (Some("2"), None, None, "marker has an invalid value"),
        (
            Some("1"),
            None,
            None,
            "inconsistent with an isolated trusted build",
        ),
        (
            Some("1"),
            Some("1"),
            Some("/private/build.sock"),
            "inconsistent with an isolated trusted build",
        ),
    ] {
        let mut c = Command::new("/bin/sh");
        c.arg(&build_script)
            .env("SEEDDESK_MUTATOR_WORKTREE", root)
            .env_remove(BUILD_BROKER_SOCKET_ENV)
            .env_remove(BUILD_BROKER_CREDENTIAL_ENV)
            .env_remove(BUILD_BROKER_CLIENT_ENV)
            .env_remove(BUILD_BROKER_ACTIVE_ENV)
            .env_remove(ISOLATED_VALIDATION_ENV);
        if let Some(v) = active {
            c.env(BUILD_BROKER_ACTIVE_ENV, v);
        }
        if let Some(v) = isolated {
            c.env(ISOLATED_VALIDATION_ENV, v);
        }
        if let Some(v) = sock {
            c.env(BUILD_BROKER_SOCKET_ENV, v);
        }
        let res = c.output().unwrap();
        assert!(!res.status.success());
        assert!(
            String::from_utf8(res.stderr)
                .unwrap()
                .contains(expected_err),
            "missing {expected_err:?}"
        );
    }

    let (_temporary, repository) = test_repository();
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        r#"test-vm:
	@test "$(VM_MODE)" = full
	@test "$$SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE" = 1
	@test "$$SEEDDESK_ISOLATED_VALIDATION" = 1
	@test -z "$${SEEDDESK_MUTATOR_BUILD_SOCKET+x}$${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}$${SEEDDESK_MUTATOR_BUILD_CLIENT+x}"
	@if test -e focused-fail; then echo focused-failure >&2; exit 17; fi
	@echo focused-full-only
"#,
    )
    .unwrap();
    run_git(&repository, &["add", "Makefile"]);
    run_git(
        &repository,
        &["commit", "-q", "-m", "add fake focused VM target"],
    );

    let workspace = ChatWorkspace::create(&repository, 85).unwrap();
    seeddesk_atomic_file::write(workspace.path.join("src/compositor.rs"), "// committed\n")
        .unwrap();
    run_git(&workspace.path, &["add", "src/compositor.rs"]);
    run_git(
        &workspace.path,
        &["commit", "-q", "-m", "full-route change"],
    );
    let head_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let accepted = write_test_protected_build(&workspace, &head_oid);
    let lab = write_test_vm_lab_bundle(&workspace, &head_oid);
    let broker = ChatBuildBroker::start(&workspace, 85).unwrap();

    let socket_path = broker.access.socket_path.clone();
    let client_path = broker.access.client_path.clone();
    let client_source = broker.access.client_source.clone();
    assert!(fs::symlink_metadata(&socket_path)
        .unwrap()
        .file_type()
        .is_socket());
    assert!(fs::symlink_metadata(&client_path)
        .unwrap()
        .file_type()
        .is_file());
    let running_meta = fs::metadata(std::env::current_exe().unwrap()).unwrap();
    let copied_meta = fs::metadata(&client_source).unwrap();
    assert_eq!((copied_meta.len(), copied_meta.blocks()), (0, 0));
    assert_ne!(
        (running_meta.dev(), running_meta.ino()),
        (copied_meta.dev(), copied_meta.ino())
    );
    let mut stream = UnixStream::connect(&socket_path).unwrap();
    stream
        .write_all(&build_broker_request(
            "ffffffffffffffffffffffffffffffff",
            BuildRequestKind::Acceptance,
        ))
        .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(format!(
        "{:#}",
        relay_build_frames(&mut stream, io::sink(), io::sink()).unwrap_err()
    )
    .contains("request rejected"));
    let (left, right) = UnixStream::pair().unwrap();
    assert_eq!(unix_peer_uid(&left).unwrap(), unsafe { libc::geteuid() });
    assert_eq!(unix_peer_uid(&right).unwrap(), unsafe { libc::geteuid() });

    seeddesk_atomic_file::write(workspace.path.join("src/compositor.rs"), "// dirty\n").unwrap();
    assert!(workspace.inspect().unwrap().dirty);
    let (raw, stdout, stderr) =
        run_broker_request(&broker, BuildRequestKind::FocusedVm(VmTestMode::Full));
    assert!(
        std::process::ExitStatus::from_raw(raw).success(),
        "stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    assert!(String::from_utf8_lossy(&stdout).contains("focused-full-only"));

    seeddesk_atomic_file::write(workspace.path.join("focused-fail"), "fail\n").unwrap();
    let (raw, _, stderr) =
        run_broker_request(&broker, BuildRequestKind::FocusedVm(VmTestMode::Full));
    assert!(!std::process::ExitStatus::from_raw(raw).success());
    assert!(String::from_utf8_lossy(&stderr).contains("focused-failure"));

    let state = broker.build_state();
    assert_eq!(state.attestation.as_ref(), Some(&accepted));
    assert_eq!(state.lab_bundle.as_ref().map(|(r, _)| r), Some(&lab));
    validate_protected_artifacts(
        state.protected_artifacts.as_ref().unwrap(),
        accepted.gate_scope().is_some_and(|s| !s.is_apps()),
    )
    .unwrap();
    validate_vm_lab_artifacts(&state.lab_bundle.as_ref().unwrap().1, true).unwrap();
    assert!(state.gate_lifecycle.is_empty() && state.failed_gates == 0);
    drop(state);
    drop(broker);
    assert!(!socket_path.exists() && !client_path.exists() && !client_source.exists());

    let (restored_accepted, restored_artifacts) =
        restore_protected_build(&workspace).unwrap().unwrap();
    assert_eq!(restored_accepted, accepted);
    validate_protected_artifacts(
        &restored_artifacts,
        accepted.gate_scope().is_some_and(|s| !s.is_apps()),
    )
    .unwrap();
    let (restored_lab, restored_lab_artifacts) =
        restore_vm_lab_bundle(&workspace).unwrap().unwrap();
    assert_eq!(restored_lab, lab);
    validate_vm_lab_artifacts(&restored_lab_artifacts, true).unwrap();
}

#[test]
fn build_broker_retains_release_output_across_completed_attempts() {
    let (_temporary, repository) = test_repository();
    let fake_build = repository.join("fake-build.sh");
    seeddesk_atomic_file::write(
        &fake_build,
        r#"#!/bin/sh
set -eu
mkdir -p target
if [ -e target/fail-build ]; then
    echo requested-build-failure >&2
    exit 71
fi
mkdir target/build-active 2>/dev/null || { echo overlapping-build >&2; exit 99; }
trap 'rmdir target/build-active' EXIT
mkdir -p target/release
for name in seeddesk seeddeskctl seeddesk-desktop seeddesk-mutator seeddesk-merge-manager future-application; do
    chmod 0700 "target/release/$name" 2>/dev/null || true
    printf '%s' "$name" > "target/release/$name" # atomic-write: exempt read only by the handoff below, after every write
    chmod 0500 "target/release/$name"
done
python3 - <<'PY'
import os, socket, array
address = os.environ['SEEDDESK_ARTIFACT_HANDOFF_SOCKET']
if address.startswith('@'):
    address = '\0' + address[1:]
request = ('seeddesk-artifact-handoff-v1 ' + os.environ['SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL'] + '\n').encode('ascii')
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
    connection.connect(address)
    connection.sendall(request)
    connection.shutdown(socket.SHUT_WR)
    response, ancillary, _flags, _address = connection.recvmsg(16, socket.CMSG_SPACE(4))
    descriptors = array.array('i')
    for level, kind, data in ancillary:
        if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
            descriptors.frombytes(data[:len(data) - (len(data) % descriptors.itemsize)])
    for descriptor in descriptors:
        os.close(descriptor)
    if response != b'bundle\n' or len(descriptors) != 1:
        raise SystemExit('artifact handoff failed')
PY
echo brokered-stdout
echo brokered-stderr >&2
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_build, fs::Permissions::from_mode(0o755)).unwrap();
    seeddesk_atomic_file::write(repository.join("Makefile"), "check:\n\t./fake-build.sh\n")
        .unwrap();
    run_git(&repository, &["add", "Makefile", "fake-build.sh"]);
    run_git(&repository, &["commit", "-q", "-m", "add fake build"]);

    let workspace = ChatWorkspace::create(&repository, 46).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 46).unwrap();
    assert!(broker.build_state().attestation.is_none());
    for _ in 0..2 {
        let (raw, stdout, stderr) = run_broker_request(&broker, BuildRequestKind::Acceptance);
        let stdout = String::from_utf8(stdout).unwrap();
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(
            std::process::ExitStatus::from_raw(raw).success(),
            "raw={raw}; stdout={stdout:?}; stderr={stderr:?}"
        );
        assert!(stdout.contains("brokered-stdout") && stderr.contains("brokered-stderr"));
        assert!(!stderr.contains("overlapping-build"));
    }
    let head_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let receipt = BuildReceipt::gated(&head_oid, GateScope::Full)
        .with_contract_key(Some(seeddesk_desktop_contract::current()));
    assert_eq!(broker.build_state().attestation.as_ref(), Some(&receipt));
    assert_eq!(
        inspect_build_readiness(
            &workspace,
            &head_oid,
            broker.build_state().attestation.as_ref()
        ),
        BuildReadiness::Ready
    );
    drop(broker);

    let broker = ChatBuildBroker::start(&workspace, 46).unwrap();
    let restored_state = broker.build_state();
    assert_eq!(restored_state.attestation.as_ref(), Some(&receipt));
    let restored_artifacts = restored_state.protected_artifacts.as_ref().unwrap();
    validate_protected_artifacts(restored_artifacts, true).unwrap();
    assert_eq!(
        fs::read(restored_artifacts.publication_path("future-application")).unwrap(),
        b"future-application"
    );
    let current_desktop = workspace.path.join("target/release/seeddesk-desktop");
    fs::set_permissions(&current_desktop, fs::Permissions::from_mode(0o700)).unwrap();
    seeddesk_atomic_file::write(&current_desktop, b"chat-writable replacement").unwrap();
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, restored_state.attestation.as_ref()),
        BuildReadiness::Ready
    );
    validate_protected_artifacts(restored_artifacts, true).unwrap();
    drop(restored_state);

    seeddesk_atomic_file::write(workspace.path.join("target/fail-build"), b"fail\n").unwrap();
    let (raw, _, stderr) = run_broker_request(&broker, BuildRequestKind::Acceptance);
    assert!(!std::process::ExitStatus::from_raw(raw).success());
    assert!(String::from_utf8(stderr)
        .unwrap()
        .contains("requested-build-failure"));
    assert!(broker.build_state().attestation.is_none());
    assert!(!workspace.build_proof_path.exists());
    assert_eq!(
        inspect_build_readiness(&workspace, &head_oid, None),
        BuildReadiness::Required
    );
    drop(broker);
    let restarted = ChatBuildBroker::start(&workspace, 46).unwrap();
    assert!(restarted.build_state().attestation.is_none());
}

#[test]
fn deferred_preview_builds_complete_bundle_and_registry_acceptances() {
    let (_tmp_entry, mut entry) = stored_shared_entry("00000000000000000000000000000181", 181);
    entry.shared.host = Some(test_host_descriptor(
        "00000000000000000000000000000181",
        "i-181-preview.sock",
        18_100,
    ));
    entry.shared.preview_build_required = true;
    assert!(!entry.try_builds_preview_first());
    entry.shared.candidate_action = Some(CandidateAction::Try);
    assert!(entry.try_builds_preview_first());
    entry.shared.preview_build_required = false;
    assert!(!entry.try_builds_preview_first());

    let (_temporary, repository) = test_repository();
    let freeze = r#"python3 - <<'PY'
import array, os, socket
address = os.environ.get('SEEDDESK_ARTIFACT_HANDOFF_SOCKET') or os.environ['SEEDDESK_APP_PREVIEW_HANDOFF_SOCKET']
if address.startswith('@'):
    address = '\0' + address[1:]
request = 'seeddesk-artifact-handoff-v1 ' + (os.environ.get('SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL') or os.environ['SEEDDESK_APP_PREVIEW_HANDOFF_CREDENTIAL'])
deferred = os.environ.get('FIXTURE_DEFERRED') == '1'
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
    connection.connect(address)
    connection.sendall((request + (' deferred' if deferred else '') + '\n').encode('ascii'))
    connection.shutdown(socket.SHUT_WR)
    if deferred:
        if connection.recv(64) != b'deferred\n':
            raise SystemExit('the deferral was not acknowledged')
    else:
        response, ancillary, _flags, _address = connection.recvmsg(16, socket.CMSG_SPACE(4))
        descriptors = array.array('i')
        for level, kind, data in ancillary:
            if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                descriptors.frombytes(data[:len(data) - (len(data) % descriptors.itemsize)])
        for descriptor in descriptors:
            os.close(descriptor)
        if response != b'bundle\n' or len(descriptors) != 1:
            raise SystemExit('artifact handoff failed')
PY
"#;
    let build_runtime = "mkdir -p target/release target/seeddesk-app-preview-catalog/seeddesk-app-catalog\ncp fixture-app-catalog.json target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json\nfor name in seeddesk seeddesk-desktop seeddesk-app-catalog; do\n    chmod 0700 \"target/release/$name\" 2>/dev/null || true\n    printf '%s' \"$name\" > \"target/release/$name\" # atomic-write: exempt read only by the handoff below, after every write\n    chmod 0500 \"target/release/$name\"\ndone\n";
    seeddesk_atomic_file::write(repository.join("fixture-app-catalog.json"), "{}\n").unwrap();
    seeddesk_atomic_file::write(
        repository.join("fake-gate.sh"),
        format!(
            "#!/bin/sh\nset -eu\nif [ \"${{SEEDDESK_GATE_DEFER_RUNTIME:-${{SEEDDESK_GATE_DEFER_APP_PREVIEW:-}}}}\" = 1 ]; then\n    FIXTURE_DEFERRED=1\n    export FIXTURE_DEFERRED\nelse\n{build_runtime}fi\n{freeze}echo deferred-the-runtime\n"
        ),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("fake-preview.sh"),
        format!(
            "#!/bin/sh\nset -eu\nif [ -e ignored-input ]; then\n    echo preview-fixture-failure >&2\n    exit 3\nfi\n{build_runtime}{freeze}echo built-the-preview\n"
        ),
    )
    .unwrap();
    for script in ["fake-gate.sh", "fake-preview.sh"] {
        fs::set_permissions(repository.join(script), fs::Permissions::from_mode(0o755)).unwrap();
    }
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "check:\n\t./fake-gate.sh\npreview-build:\n\t./fake-preview.sh\n",
    )
    .unwrap();
    run_git(
        &repository,
        &[
            "add",
            "Makefile",
            "fake-gate.sh",
            "fake-preview.sh",
            "fixture-app-catalog.json",
        ],
    );
    run_git(
        &repository,
        &["commit", "-q", "-m", "add fake gate and preview build"],
    );

    let settings = MutatorSettingsStore::open(&repository).unwrap();
    for (chat_num, registry) in [(47, false), (48, true)] {
        let workspace = ChatWorkspace::create(&repository, chat_num).unwrap();
        let scope = if registry {
            let source = workspace.path.join("apps/example-app/src/main.rs");
            fs::create_dir_all(source.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&source, "fn main() {}\n").unwrap();
            run_git(&workspace.path, &["add", "apps/example-app/src/main.rs"]);
            run_git(&workspace.path, &["commit", "-q", "-m", "change an app"]);
            GateScope::apps(["example-app".to_owned()]).unwrap()
        } else {
            GateScope::Full
        };
        settings.set_build_previews_on_demand(false).unwrap();
        let broker = ChatBuildBroker::start(&workspace, chat_num).unwrap();
        let (raw, stdout, stderr) = run_broker_request(&broker, BuildRequestKind::Acceptance);
        assert!(
            std::process::ExitStatus::from_raw(raw).success(),
            "eager: stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        {
            let state = broker.build_state();
            let receipt = state.attestation.as_ref().unwrap();
            let artifacts = state.protected_artifacts.as_ref().unwrap();
            assert!(!receipt.awaits_runtime());
            if registry {
                assert_eq!(fs::read_dir(artifacts.pinned_path()).unwrap().count(), 2);
                assert_eq!(
                    fs::read(artifacts.publication_path("app-preview-catalog.json")).unwrap(),
                    b"{}\n"
                );
            } else {
                assert!(crate::gate::accepted_proof_is_bootable(receipt, artifacts));
                assert_eq!(
                    fs::read(artifacts.publication_path("seeddesk-desktop")).unwrap(),
                    b"seeddesk-desktop"
                );
            }
        }

        settings.set_build_previews_on_demand(true).unwrap();
        let (raw, stdout, stderr) = run_broker_request(&broker, BuildRequestKind::Acceptance);
        assert!(
            std::process::ExitStatus::from_raw(raw).success(),
            "deferred: stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        let head_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();
        let deferred = BuildReceipt::gated(&head_oid, scope.clone())
            .with_contract_key(Some(seeddesk_desktop_contract::current()))
            .with_runtime_deferred();
        {
            let state = broker.build_state();
            assert_eq!(state.attestation.as_ref(), Some(&deferred));
            let proof = state.protected_artifacts.as_ref().unwrap();
            assert_eq!(fs::read_dir(proof.pinned_path()).unwrap().count(), 1);
            assert!(!crate::gate::accepted_proof_is_bootable(&deferred, proof));
            assert_eq!(
                inspect_build_readiness(&workspace, &head_oid, state.attestation.as_ref()),
                BuildReadiness::Ready
            );
        }

        let failing = workspace.path.join("ignored-input");
        seeddesk_atomic_file::write(&failing, "fail\n").unwrap();
        broker
            .start_unattended(AuthenticatedBuildRequest::plain(
                BuildRequestKind::PreviewBuild,
            ))
            .unwrap();
        await_retired_attempt(&broker);
        let notices = {
            let state = broker.build_state();
            assert_eq!(state.attestation.as_ref(), Some(&deferred));
            let failures: Vec<_> = state
                .gate_lifecycle
                .iter()
                .filter(|e| matches!(e, GateLifecycleEvent::PreviewBuildFailed { .. }))
                .collect();
            assert_eq!(failures.len(), 1);
            let GateLifecycleEvent::PreviewBuildFailed {
                output_log: Some(log),
                ..
            } = failures[0]
            else {
                panic!("missing retained log");
            };
            assert!(fs::read_to_string(log)
                .unwrap()
                .contains("preview-fixture-failure"));
            state.gate_lifecycle.len()
        };
        fs::remove_file(&failing).unwrap();

        broker
            .start_unattended(AuthenticatedBuildRequest::plain(
                BuildRequestKind::PreviewBuild,
            ))
            .unwrap();
        await_retired_attempt(&broker);
        assert_eq!(broker.build_state().gate_lifecycle.len(), notices);
        let complete = BuildReceipt::gated(&head_oid, scope)
            .with_contract_key(Some(seeddesk_desktop_contract::current()));
        {
            let state = broker.build_state();
            assert_eq!(state.attestation.as_ref(), Some(&complete));
            let artifacts = state.protected_artifacts.as_ref().unwrap();
            validate_protected_artifacts(artifacts, !registry).unwrap();
            if registry {
                assert_eq!(fs::read_dir(artifacts.pinned_path()).unwrap().count(), 2);
            } else {
                assert_eq!(
                    fs::read(artifacts.publication_path("seeddesk-desktop")).unwrap(),
                    b"seeddesk-desktop"
                );
            }
        }
        assert!(!crate::gate::preview_build_staging_path(&workspace)
            .unwrap()
            .exists());
        drop(broker);
        let restarted = ChatBuildBroker::start(&workspace, chat_num).unwrap();
        assert_eq!(
            restarted.build_state().attestation.as_ref(),
            Some(&complete)
        );
    }
}

#[test]
fn generic_host_auxiliary_inherits_the_recovery_fence() {
    const ROOT_ENV: &str = "SEEDDESK_TEST_HOST_AUXILIARY_ROOT";
    const RELEASE_ENV: &str = "SEEDDESK_TEST_HOST_AUXILIARY_RELEASE";
    const IDENTITY: &str = "44444444444444444444444444444444";

    if let (Some(root), Some(release)) = (
        std::env::var_os(ROOT_ENV).map(PathBuf::from),
        std::env::var_os(RELEASE_ENV).map(PathBuf::from),
    ) {
        let store = ChatStore::open(&root).unwrap();
        let exclusive = store
            .probe_chat_process_exclusion(IDENTITY)
            .unwrap()
            .expect("exclusive recovery admission");
        let presence = ChatHostProcessLease::install(exclusive).unwrap();
        presence.downgrade_to_presence().unwrap();
        let ready = root.join("host-auxiliary.ready");
        let sandbox_ready = root.join("host-auxiliary-sandbox.ready");
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("printf 'ready\\n' > \"$1\"; exec sleep infinity") // atomic-write: exempt only its existence is tested
            .arg("sh")
            .arg(&sandbox_ready);
        let mut auxiliary =
            spawn_bounded_command(&command, "test generic chat-host auxiliary", false).unwrap();
        await_file(
            &sandbox_ready,
            "generic chat-host auxiliary never became ready",
        );
        assert!(auxiliary.try_wait().unwrap().is_none());
        drop(presence);
        seeddesk_atomic_file::write(&ready, b"ready\n").unwrap();
        await_file(&release, "parent never released the auxiliary fence helper");
        kill_process_group(&auxiliary);
        let _ = auxiliary.kill();
        wait_observed_child(&mut auxiliary).unwrap();
        return;
    }

    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let ready = repository.join("host-auxiliary.ready");
    let release = repository.join("host-auxiliary.release");
    let mut helper = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "frontend::tests::build_and_vm::generic_host_auxiliary_inherits_the_recovery_fence",
            "--nocapture",
        ])
        .env(ROOT_ENV, &repository)
        .env(RELEASE_ENV, &release)
        .spawn()
        .unwrap();
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    let appeared = seeddesk_wait::Changes::of(&repository).unwrap();
    let exit = seeddesk_wait::Process::of_child(&helper).unwrap();
    while !ready.exists() && !exit.ended().unwrap() {
        if seeddesk_wait::first_ready(
            &[
                (
                    std::os::fd::AsFd::as_fd(&appeared),
                    seeddesk_wait::Interest::Readable,
                ),
                (
                    std::os::fd::AsFd::as_fd(&exit),
                    seeddesk_wait::Interest::Readable,
                ),
            ],
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap()
        .is_none()
        {
            break;
        }
        appeared.forget().unwrap();
    }
    let became_ready = ready.exists();
    let replacement_blocked = became_ready
        && store
            .probe_chat_process_exclusion(IDENTITY)
            .unwrap()
            .is_none();
    seeddesk_atomic_file::write(&release, b"release\n").unwrap();
    let status = helper.wait().unwrap();
    assert!(became_ready && status.success(), "status={status}");
    assert!(
        replacement_blocked,
        "dropping host File exposed a still-running generic auxiliary process"
    );
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    assert!(
        seeddesk_wait::lock_free(&store.process_lock_path(IDENTITY), &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
    );
    drop(
        store
            .probe_chat_process_exclusion(IDENTITY)
            .unwrap()
            .unwrap(),
    );
}

#[test]
fn brokered_build_holds_the_recovery_fence_until_its_real_sandbox_exits() {
    let (_temporary, repository) = test_repository();
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "check:\n\tmkdir -p target\n\ttouch target/build-live\n\texec sleep infinity\n",
    )
    .unwrap();
    run_git(&repository, &["add", "Makefile"]);
    run_git(&repository, &["commit", "-q", "-m", "add blocking build"]);
    let workspace = ChatWorkspace::create(&repository, 44).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let broker = ChatBuildBroker::start_fenced(&workspace, 44, &store).unwrap();
    let access = broker.access.clone();
    let mut stream = UnixStream::connect(&access.socket_path).unwrap();
    stream
        .write_all(&build_broker_request(
            &access.credential,
            BuildRequestKind::Acceptance,
        ))
        .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let response = seeddesk_wait::spawn(thread::Builder::new(), move || {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let status = relay_build_frames(&mut stream, &mut stdout, &mut stderr)
            .map_err(|error| format!("{error:#}"));
        (status, stdout, stderr)
    })
    .unwrap();

    let marker = workspace.path.join("target/build-live");
    let deadline = seeddesk_test_seal::hang_guard::deadline(3 * TEST_LOADED_PROCESS_DEADLINE);
    let changes = seeddesk_wait::Changes::of(&workspace.path).unwrap();
    let mut watching_target = false;
    while !marker.exists() {
        if !watching_target && marker.parent().unwrap().is_dir() {
            changes.watch(marker.parent().unwrap()).unwrap();
            watching_target = true;
            continue;
        }
        if response.is_finished() || seeddesk_test_seal::hang_guard::passed(deadline) {
            drop(broker);
            let (status, stdout, stderr) = response.join().unwrap();
            panic!(
                "brokered build failed before live marker: status={status:?}\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            );
        }
        seeddesk_wait::first_ready(
            &[
                (
                    std::os::fd::AsFd::as_fd(&changes),
                    seeddesk_wait::Interest::Readable,
                ),
                (
                    std::os::fd::AsFd::as_fd(&response),
                    seeddesk_wait::Interest::Readable,
                ),
            ],
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap();
        changes.forget().unwrap();
    }
    assert!(store
        .probe_chat_process_exclusion(&workspace.identity)
        .unwrap()
        .is_none());
    let provider = store
        .claim_chat_process_presence(&workspace.identity)
        .unwrap()
        .expect("provider may run beside brokered build");
    drop(provider);

    drop(broker);
    let (status, _, _) = response.join().unwrap();
    if let Ok(raw) = status {
        assert!(!std::process::ExitStatus::from_raw(raw).success());
    }
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    assert!(
        seeddesk_wait::lock_free(&store.process_lock_path(&workspace.identity), &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
    );
    drop(
        store
            .probe_chat_process_exclusion(&workspace.identity)
            .unwrap()
            .unwrap(),
    );
}

#[test]
fn vm_ui_controls_sidebar_badges_and_manager_entries() {
    const PHASES: &[(&str, &str, Option<VmControlActionWire>)] = &[
        ("off", "Grant VM", Some(VmControlActionWire::Grant)),
        ("idle", "Take VM away", Some(VmControlActionWire::Release)),
        (
            "waiting",
            "Take VM away",
            Some(VmControlActionWire::Release),
        ),
        (
            "booting",
            "Take VM away",
            Some(VmControlActionWire::Release),
        ),
        ("ready", "Take VM away", Some(VmControlActionWire::Release)),
        (
            "degraded",
            "Take VM away",
            Some(VmControlActionWire::Release),
        ),
        (
            "pausing",
            "Take VM away",
            Some(VmControlActionWire::Release),
        ),
        ("stopping", "VM stopping", None),
        (
            "failed",
            "VM failed \u{b7} retry",
            Some(VmControlActionWire::Grant),
        ),
    ];
    let font = test_font();
    for &(phase, label, action) in PHASES {
        let (drawn, _, decided) = vm_control_appearance(phase);
        assert_eq!((drawn, decided), (label, action), "{phase}");
        if let Some(action) = action {
            let (pending_label, color) = vm_control_decided_appearance(phase, action);
            assert_ne!(pending_label, drawn);
            assert_eq!(color, header_vm_pending_color());
            assert_eq!(
                fit_text_prefix(
                    &font,
                    pending_label,
                    header_vm_width() - 12,
                    seeddesk_ui::appearance::text_pixels(13.0)
                ),
                pending_label
            );
        }
    }
    assert_eq!(vm_control_appearance("nonsense").0, "Grant VM");
    assert_eq!(
        vm_control_decided_appearance("booting", VmControlActionWire::Release).0,
        "Cancelling VM"
    );
    assert_eq!(
        vm_control_decided_appearance("ready", VmControlActionWire::Release).0,
        "Taking VM away"
    );

    let waiting = test_vm_status("waiting");
    let failed = |reason: &str| VmStatusWire {
        phase: "failed".to_owned(),
        failure: Some(reason.to_owned()),
        ..waiting.clone()
    };
    let ans = vm_decision_answer;
    assert_eq!(ans(None), ("off", None));
    assert!(!vm_control_decision_is_settled(
        ans(None),
        ans(None),
        Duration::ZERO
    ));
    assert!(vm_control_decision_is_settled(
        ans(None),
        ans(Some(&waiting)),
        Duration::ZERO
    ));
    assert!(vm_control_decision_is_settled(
        ans(Some(&failed("no /dev/kvm"))),
        ans(Some(&failed("no accepted build"))),
        Duration::ZERO
    ));
    let ready = VmStatusWire {
        phase: "ready".to_owned(),
        detail: Some("Slot 1, 1280x800 guest pixels, 2 application(s).".to_owned()),
        ..waiting.clone()
    };
    let busier = VmStatusWire {
        detail: Some("Slot 1, 1280x800 guest pixels, 3 application(s).".to_owned()),
        ..ready.clone()
    };
    assert!(!vm_control_decision_is_settled(
        ans(Some(&ready)),
        ans(Some(&busier)),
        Duration::ZERO
    ));
    assert!(!vm_control_decision_is_settled(
        ans(Some(&ready)),
        ans(Some(&ready)),
        VM_CONTROL_DECISION_HOLD - Duration::from_millis(1)
    ));
    assert!(vm_control_decision_is_settled(
        ans(Some(&ready)),
        ans(Some(&ready)),
        VM_CONTROL_DECISION_HOLD
    ));

    assert!(vm_screen_control_is_offered_for(
        true,
        vm_lease::VmPhase::Ready.wire()
    ));
    assert!(!vm_screen_control_is_offered_for(
        false,
        vm_lease::VmPhase::Ready.wire()
    ));
    for p in [
        "off", "waiting", "booting", "stopping", "failed", "nonsense",
    ] {
        assert!(!vm_screen_control_is_offered_for(true, p));
    }

    let start = seeddesk_core::clock::behaviour();
    let mut panel = VmScreenPanel::opened(
        "0123456789abcdef0123456789abcdef".to_owned(),
        "Fix the dock".to_owned(),
    );
    assert!(panel.derived_status(start).is_some());
    panel.picture = Some((Thumbnail::new(1, 1, vec![0, 0, 0]), start));
    assert_eq!(
        panel.derived_status(start + VM_SCREEN_STALE_AFTER - Duration::from_millis(1)),
        None
    );
    assert!(panel
        .derived_status(start + Duration::from_secs(9))
        .unwrap()
        .contains("9 seconds"));
    panel.failure = Some("lease taken away".to_owned());
    assert_eq!(
        panel.derived_status(start).as_deref(),
        Some("lease taken away")
    );
    assert!(panel.picture.is_some());

    let summary = vm_status_summary(&VmStatusWire {
        detail: Some("Slot 1, 1280x800 guest pixels, 3 application(s).".to_owned()),
        revision_oid: Some("c0ffeec0ffeec0ffeec0ffeec0ffeec0ffeec0ff".to_owned()),
        incarnation: Some(2),
        profile: Some("normal".to_owned()),
        ..test_vm_status("ready")
    });
    assert!(
        summary.starts_with("VM ready")
            && summary.contains("c0ffeec")
            && summary.contains("1280x800")
    );
    let fail_sum = vm_status_summary(&VmStatusWire {
        detail: Some("slot 1".to_owned()),
        failure: Some("no /dev/kvm".to_owned()),
        ..test_vm_status("failed")
    });
    assert!(fail_sum.contains("/dev/kvm") && !fail_sum.contains("slot 1"));
    let ws = "mutator/chat-2  ·  base main@3aa5513";
    let line = workspace_line_with_vm(Some("VM failed"), ws);
    assert!(line.starts_with("VM failed") && line.ends_with(ws));
    assert_eq!(workspace_line_with_vm(None, ws), ws);
    assert!(refused_operation_is_reported_in_the_band(
        &ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        }
    ));
    assert!(!refused_operation_is_reported_in_the_band(
        &ChatHostWireCommand::Stop
    ));
    assert!(!refused_operation_is_reported_in_the_band(
        &ChatHostWireCommand::ToMixed
    ));

    let id = "00000000000000000000000000000177";
    let (_tmp, mut entry) = stored_shared_entry(id, 177);
    let granted = VmStatusWire {
        detail: Some("The VM lab is granted.".to_owned()),
        profile: Some("normal".to_owned()),
        ..test_vm_status("idle")
    };
    entry.shared.vm = Some(granted.clone());
    assert!(!entry.has_vm_access());
    entry.shared.host = Some(test_host_descriptor(id, "i-177-vm.sock", 17_700));
    assert!(entry.has_vm_access());
    entry.shared.vm = Some(VmStatusWire {
        failure: Some("guest failed".to_owned()),
        ..granted.clone()
    });
    assert!(entry.has_vm_access());
    entry.shared.vm = Some(VmStatusWire {
        phase: "stopping".to_owned(),
        release_available: false,
        ..granted.clone()
    });
    assert!(!entry.has_vm_access());
    entry.shared.vm = Some(granted);
    assert!(retire_frontend_private_host(&mut entry.shared));
    entry.shared.host = Some(test_host_descriptor(id, "i-177-repl.sock", 17_701));
    assert!(entry.shared.vm.is_none() && !entry.has_vm_access());

    let observe = |entry: &mut ChatEntry, gate: ObservedGate| {
        project_authoritative_gate_progress(
            &mut entry.shared.authoritative_gate_progress,
            gate,
            start,
        );
    };
    entry.shared.host = None;
    observe(
        &mut entry,
        ObservedGate {
            running: true,
            elapsed_millis: Some(9_000),
            authoritative: true,
            failures: Some(0),
            ..ObservedGate::default()
        },
    );
    assert!(!entry.authoritative_gate_is_running());
    entry.shared.host = Some(test_host_descriptor(id, "i-178-gate.sock", 17_800));
    assert!(!entry.authoritative_gate_is_running());
    entry.shared.liveness = live_liveness("building", false);
    assert!(entry.authoritative_gate_is_running());
    observe(
        &mut entry,
        ObservedGate {
            running: true,
            elapsed_millis: Some(10_000),
            failures: Some(0),
            diagnostic: Some(RunningDiagnosticWire::VmLabBuild),
            ..ObservedGate::default()
        },
    );
    assert!(!entry.authoritative_gate_is_running() && !entry.focused_command_is_running());
    // The header calls a diagnostic by its own name and leaves the count of
    // failed gates, which is not this run's record, to the gates.
    observe(
        &mut entry,
        ObservedGate {
            running: true,
            elapsed_millis: Some(1_286_000),
            failures: Some(0),
            diagnostic: Some(RunningDiagnosticWire::FreshInstall),
            ..ObservedGate::default()
        },
    );
    entry.shared.host_revision = 1;
    let header = entry.status_line(0).0;
    assert!(
        header.starts_with("Fresh-install test running for 21m "),
        "{header}"
    );
    observe(
        &mut entry,
        ObservedGate {
            running: true,
            elapsed_millis: Some(9_000),
            failures: Some(0),
            diagnostic: Some(RunningDiagnosticWire::FocusedCommand),
            ..ObservedGate::default()
        },
    );
    assert!(entry.focused_command_is_running() && !entry.authoritative_gate_is_running());
    observe(
        &mut entry,
        ObservedGate {
            running: true,
            elapsed_millis: Some(10_000),
            failures: Some(0),
            ..ObservedGate::default()
        },
    );
    assert!(!entry.focused_command_is_running());
    observe(&mut entry, ObservedGate::default());
    assert!(!entry.authoritative_gate_is_running() && !entry.focused_command_is_running());

    let mut model = MergeManagerModel::default();
    let validating = ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt: 2,
        started_unix_ms: 1_725_000_000_000,
        output_path: PathBuf::from("/logs/validation.log"),
        failures_since_merge: 0,
    };
    model.apply_event(&test_phase_change(3, 1_725_000_000_000, validating.clone()));
    model.apply_event(&ManagerEvent {
        event_id: 4,
        timestamp_unix_ms: 1_725_000_000_050,
        kind: ManagerEventKind::ValidationStarted {
            oid: "a".repeat(40),
            attempt: 2,
            output_path: PathBuf::from("/logs/validation.log"),
        },
    });
    model.apply_activity(&test_activity_stream(
        "stream-1",
        1,
        &["Running job rust-tests", "→ failed: 1 test failed"],
    ));
    let entries = model.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, manager_episode_title(&validating));
    assert_eq!(entries[0].lines, 3);
    assert_eq!(entries[0].latest_line(), Some("→ failed: 1 test failed"));
    assert!(entries[0].running);
    model.apply_event(&ManagerEvent {
        event_id: 5,
        timestamp_unix_ms: 1_725_000_000_200,
        kind: ManagerEventKind::ValidationFinished {
            oid: "a".repeat(40),
            success: false,
            output_path: PathBuf::from("/logs/validation.log"),
        },
    });
    assert_eq!(model.entries().len(), 1);
    assert_eq!(model.entries()[0].outcome, crate::ManagerOutcome::Failed);
    assert!(manager_entry_identity(model.entries()[0]).contains("failed"));
    assert_eq!(
        manager_activity_source(&ActivitySource::Validation {
            oid: "a".repeat(40),
            attempt: 3,
            stage: "validation gate".to_owned(),
        }),
        "validation gate, attempt 3"
    );
}

#[test]
fn classification_notices_recorded_once_and_projected_to_frontend() {
    seeddesk_test_seal::seal_test!();
    let (temporary, host, mut chat) = test_hosted_single_chat(881);
    let mut window =
        HeadlessMutator::open_in(temporary, host.session.workspace.canonical_root.clone());
    chat.status = ChatStatus::Ready;
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        "11111111-2222-4333-8444-555555555555",
        "0123456789abcdef0123456789abcdef",
        "i-881-01234567.sock",
    );
    runtime.refresh_before_dispatch = false;
    let identity = runtime.host.session.workspace.identity.clone();
    let store = runtime.host.session.ownership.store.clone();
    let loaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
    assert!(window
        .mutator
        .adopt_discovered_chat(&identity, shared_entry_from_log(&store, loaded)));
    let index = window
        .mutator
        .chats
        .iter()
        .position(|e| e.identity() == identity)
        .unwrap();
    window.attach_host(index);
    window.mutator.set_chat_auto_merge(index, true);
    window.settle_filesystem();

    for (rev, eligibility, expected, offer) in [
        (
            "a",
            HotReloadEligibility::MergeWithoutPreview {
                stable_paths: Vec::new(),
                source_refusal: Some("a module path could not be resolved".to_owned()),
            },
            "no preview is available",
            Some(CandidateAction::MergeUnreviewed),
        ),
        (
            "b",
            HotReloadEligibility::InspectionFailed("Git could not read the commit".to_owned()),
            "Auto merge cannot proceed",
            None,
        ),
    ] {
        runtime.host.session.workspace_assessment.head_oid = rev.repeat(40);
        runtime.host.session.workspace_assessment.eligibility = eligibility;
        runtime.host.session.build_readiness = BuildReadiness::Required;
        assert!(!runtime.note_classification_attention());
        runtime.host.session.build_readiness = BuildReadiness::Ready;
        assert!(runtime.note_classification_attention());
        assert!(!runtime.note_classification_attention());
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
        let recorded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        runtime.core.classification_notice_revisions = recorded.classification_notice_revisions;
        runtime.core.messages.clear();
        assert!(!runtime.note_classification_attention());
        runtime.core.messages = recorded.messages;

        window
            .mutator
            .request_private_chat_host(
                index,
                ChatHostWireCommand::Snapshot {
                    since_revision: None,
                    after_transcript_ordinal: None,
                    merge_manager_hold: None,
                    question_routing: None,
                    merge_manager_socket: None,
                },
            )
            .unwrap();
        let req = window.host_request().unwrap();
        let mut resp = test_snapshot_response(String::new());
        resp.request_id = Some(req.request_id.clone());
        resp.guardian_epoch.clone_from(&req.host.guardian_epoch);
        resp.revision = window.mutator.chats[index].shared.host_revision + 1;
        let mut snap = runtime.snapshot(None);
        snap.host_pid = req.host.host_pid;
        snap.revision = resp.revision;
        resp.payload = Some(ChatHostWirePayload::Snapshot { snapshot: snap });
        window.answer_host(req, resp);
        window.mutator.poll_frontend_host_operations();
        window.mutator.poll_shared_tail_at(index);
        let entry = &window.mutator.chats[index];
        assert_eq!(entry.candidate_action(), offer);
        let item = format!("classification-attention:{}", rev.repeat(40));
        let notices: Vec<_> = entry
            .chat
            .messages
            .iter()
            .filter(|m| m.item_id.as_deref() == Some(&item))
            .collect();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].text.contains(expected) && notices[0].text.contains("Restart SeedDesk"));
    }
    runtime.host.session.workspace_assessment.head_oid = "a".repeat(40);
    assert!(!runtime.note_classification_attention());
}

#[test]
fn vm_lease_lifecycle_and_degraded_health() {
    let (_temporary, host, mut chat) = test_hosted_single_chat(882);
    chat.status = ChatStatus::Ready;
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        "11111111-2222-4333-8444-555555555555",
        "0123456789abcdef0123456789abcdef",
        "i-882-01234567.sock",
    );
    let identity = runtime.host.session.workspace.identity.clone();
    let store = runtime.host.session.ownership.store.clone();

    assert!(runtime.host.session.terminal_single_agent_host());
    let run = runtime.vm.grant("nonce".to_owned()).unwrap();
    assert!(!runtime.ready_to_exit().unwrap());
    let op_id = "0123456789abcdef0123456789abcdef";
    assert!(runtime.vm.begin_lifecycle_operation(
        op_id.to_owned(),
        vm_lease::VmLifecycleKind::Boot,
        run.epoch,
        None,
        vm_lease::VmLifecyclePhase::WaitingForSlot,
        "Waiting for a shared VM slot.".to_owned(),
    ));
    runtime.publish_vm_authority();
    let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
    let st = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(st.data["lifecycle_operation"]["operation_id"], json!(op_id));
    assert!(st.data["lifecycle_operation"].get("epoch").is_none());
    let wait = gateway.answer(&vm_bridge::VmToolRequest::WaitLifecycle {
        operation_id: op_id.to_owned(),
        timeout_ms: 1,
    });
    assert_eq!(wait.outcome, vm_bridge::VmPortalOutcome::Ok);
    assert_eq!(wait.data["completed"], json!(false));

    assert!(runtime.vm.release(vm_lease::VmRelease::Revoked).is_some());
    runtime.vm.note_stopped(vm_lease::VmAuthority {
        epoch: run.epoch,
        incarnation: 0,
    });
    runtime.publish_vm_authority();
    let rev = gateway.answer(&vm_bridge::VmToolRequest::WaitLifecycle {
        operation_id: op_id.to_owned(),
        timeout_ms: 100,
    });
    assert_eq!(rev.outcome, vm_bridge::VmPortalOutcome::Revoked);
    assert_eq!(rev.data["final_outcome"], json!("revoked"));
    assert!(runtime.ready_to_exit().unwrap());

    let run = runtime.vm.grant("nonce-2".to_owned()).unwrap();
    let a1 = runtime
        .vm
        .begin_boot(run.epoch, "c0ffee".to_owned(), false, "normal".to_owned())
        .unwrap();
    runtime.vm.note_failed(a1, "no usable /dev/kvm".to_owned());
    let wire = runtime.vm_status_wire().unwrap();
    assert_eq!(wire.phase, "idle");
    assert!(!wire.grant_available && wire.failure.as_deref().unwrap().contains("/dev/kvm"));
    let a2 = runtime
        .vm
        .begin_boot(run.epoch, "decaf0".to_owned(), false, "normal".to_owned())
        .unwrap();
    assert!(
        runtime.vm.failure().is_none() && a2.epoch == run.epoch && a2.incarnation != a1.incarnation
    );

    assert!(runtime.vm.note_slot_held(a2, 1));
    assert!(runtime.vm.note_ready(a2, &sample_ready_facts()));
    let degraded_reason = "the guest never registered an active session on its launch VT";
    assert!(runtime
        .vm
        .note_health(a2, false, Some(degraded_reason.to_owned())));
    runtime.publish_vm_authority();
    let deg = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(deg.data["phase"], json!("degraded"));
    assert_eq!(deg.data["desktop"], json!("failed"));
    assert_eq!(deg.data["failure"], json!(degraded_reason));
    assert_eq!(
        runtime.vm_status_wire().and_then(|w| w.failure).as_deref(),
        Some(degraded_reason)
    );
    assert!(runtime.vm.note_health(a2, true, None));
    runtime.publish_vm_authority();
    let rec = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(rec.data["phase"], json!("ready"));
    assert!(rec.data["failure"].is_null());

    runtime.core.status = ChatStatus::Streaming;
    runtime.core.background_tasks = 2;
    runtime.core.live_subordinate_agents = 1;
    assert_eq!(runtime.vm.authorize(), Ok(a2));
    store.write_chat_archived(&identity, true).unwrap();
    runtime.vm_archive_dirty = true;
    runtime.advance_vm();
    assert!(runtime.vm.authorize().is_err());
    assert_eq!(runtime.vm.phase(), vm_lease::VmPhase::Off);
    assert!(runtime.vm.run().is_none());
    assert_eq!(
        (
            runtime.core.background_tasks,
            runtime.core.live_subordinate_agents
        ),
        (2, 1)
    );
    assert_eq!(
        gateway
            .answer(&vm_bridge::VmToolRequest::Snapshot { output: 0 })
            .outcome,
        vm_bridge::VmPortalOutcome::Revoked
    );
}

#[test]
fn agent_sandbox_home_allowlist_and_resolver_bindings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let etc = root.join("etc");
    let runtime = root.join("run");
    let resolve_dir = runtime.join("systemd/resolve");
    let alias_dir = runtime.join("resolver");
    let outside = root.join("outside");
    let private_runtime = runtime.join("seeddesk");
    for d in [
        &etc,
        &resolve_dir,
        &alias_dir,
        &outside,
        &private_runtime,
        &root.join("var"),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    let stub = resolve_dir.join("stub-resolv.conf");
    seeddesk_atomic_file::write(&stub, "nameserver 127.0.0.53\n").unwrap();
    let direct = etc.join("resolv.conf");
    std::os::unix::fs::symlink("../run/systemd/resolve/stub-resolv.conf", &direct).unwrap();
    let b1 = resolver_binding_for(&direct, &runtime, &private_runtime)
        .unwrap()
        .unwrap();
    assert_eq!(
        (b1.source, b1.destination, b1.parent),
        (stub.clone(), stub, resolve_dir)
    );

    std::os::unix::fs::symlink("../run", root.join("var/run")).unwrap();
    let out_src = outside.join("resolv.conf");
    seeddesk_atomic_file::write(&out_src, "nameserver 192.0.2.1\n").unwrap();
    let rt_entry = alias_dir.join("resolv.conf");
    std::os::unix::fs::symlink("../../outside/resolv.conf", &rt_entry).unwrap();
    let aliased = etc.join("aliased.conf");
    std::os::unix::fs::symlink(root.join("var/run/resolver/resolv.conf"), &aliased).unwrap();
    let b2 = resolver_binding_for(&aliased, &runtime, &private_runtime)
        .unwrap()
        .unwrap();
    assert_eq!((b2.source, b2.destination), (out_src, rt_entry));

    let private_file = private_runtime.join("control");
    seeddesk_atomic_file::write(&private_file, "private\n").unwrap();
    let direct_priv = etc.join("direct.conf");
    std::os::unix::fs::symlink(&private_file, &direct_priv).unwrap();
    assert!(resolver_binding_for(&direct_priv, &runtime, &private_runtime).is_err());
    let pub_smuggle = alias_dir.join("smuggle.conf");
    std::os::unix::fs::symlink(&private_file, &pub_smuggle).unwrap();
    let indirect_priv = etc.join("indirect.conf");
    std::os::unix::fs::symlink(&pub_smuggle, &indirect_priv).unwrap();
    assert!(resolver_binding_for(&indirect_priv, &runtime, &private_runtime).is_err());

    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 11).unwrap();
    let home = agent_home_directory().unwrap();
    let approvals = seeddesk_core::sandbox::dependency_approvals_path_in(&home);
    let broker = ChatBuildBroker::start(&workspace, 71).unwrap();
    let sandbox_command = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            71,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap();
    let sandbox_args: Vec<_> = sandbox_command
        .prepared_arguments()
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let replaced = sandbox_args
        .windows(2)
        .position(|p| p[0] == "--tmpfs" && p[1] == home.to_string_lossy())
        .expect("missing --tmpfs for home");
    assert!(!sandbox_args
        .iter()
        .any(|a| a == &approvals.to_string_lossy()));
    let isolated_cache = home.join(".cache");
    let agent_cache = workspace
        .private_state_directory
        .join(AGENT_CACHE_STORE_DIRECTORY_NAME)
        .join(&workspace.identity);
    assert!(sandbox_args.windows(3).any(|t| {
        t[0] == "--bind-fd"
            && t[1].parse::<i32>().is_ok()
            && t[2] == isolated_cache.to_string_lossy()
    }));
    assert!(readable_agent_home_paths(&home)
        .iter()
        .all(|p| p != &isolated_cache));
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    for r in readable_agent_home_paths(&home) {
        if r.starts_with(&cargo_home) {
            continue;
        }
        let s = r.to_string_lossy().into_owned();
        let pos = sandbox_args.iter().position(|a| *a == s).unwrap();
        assert!(pos > replaced, "{s} restored before tmpfs");
    }

    let mut restored = readable_agent_home_paths(&home);
    restored.extend(crate::workspace::rust_inputs(&home, &repository).unwrap());
    for (var, default) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        let dir = std::env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(default));
        if dir.is_dir() {
            assert_unlisted_entries_are_hidden(&workspace, &dir, &restored, &mut 0);
        }
        restored.push(dir);
    }
    let npm = home.join(".npm");
    if npm.is_dir() {
        assert_unlisted_entries_are_hidden(&workspace, &npm, &[], &mut 0);
    }
    restored.push(npm);
    restored.push(isolated_cache);
    restored.push(home.join(".gitconfig"));
    restored.push(temporary.path().to_owned());
    let mut probed = 0;
    let layout =
        seeddesk_core::locations::RuntimeLocations::test_account(unsafe { libc::geteuid() }, &home);
    let performance = [layout.resolve(seeddesk_core::locations::PERFORMANCE_DIRECTORY)];
    for masked in [layout.private_root(), layout.runtime_directory()] {
        seeddesk_atomic_file::write(masked.join("private-home-canary"), b"private bytes").unwrap();
        restored.push(masked.to_owned());
        assert_unlisted_entries_are_hidden(&workspace, masked, &performance, &mut probed);
    }
    assert_unlisted_entries_are_hidden(&workspace, &home, &restored, &mut probed);
    assert!(probed > 0);

    for r in readable_agent_home_paths(&home) {
        assert!(
            run_sandboxed_until_success(&workspace, "/usr/bin/test", &["-e", r.to_str().unwrap()]),
            "missing {}",
            r.display()
        );
    }
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &[
            "-I",
            "-B",
            "-c",
            "import pathlib, sys; assert not pathlib.Path(sys.argv[1]).exists()",
            approvals.to_str().unwrap(),
        ]
    ));
    assert!(run_sandboxed_until_success(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "test \"$XDG_CACHE_HOME\" = \"$HOME/.cache\" && touch \"$XDG_CACHE_HOME/chat-cache-marker\"",
        ]
    ));
    assert!(agent_cache.join("chat-cache-marker").is_file());
    assert!(run_sandboxed_until_success(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "test -f \"$XDG_CACHE_HOME/chat-cache-marker\" && test ! -e \"$1/chat-cache-marker\"",
            "seeddesk-cache-test",
            agent_cache.to_str().unwrap(),
        ]
    ));
}

#[test]
fn outer_agent_sandbox_reads_sibling_worktrees_but_writes_only_its_own() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 9).unwrap();
    let alternative = temporary.path().join("external-volume");
    fs::create_dir(&alternative).unwrap();
    let settings = MutatorSettingsStore::open(&repository).unwrap();
    let bases = settings.add_worktree_storage_base(&alternative).unwrap();
    let repository_name = repository.file_name().unwrap().to_str().unwrap();
    let other_storage = worktree_storage_path_at_base(&bases[0], repository_name);
    let other_identity = "00000000000000000000000000000010";
    let other_workspace = ChatWorkspace::create_with_identity_in_storage(
        &repository,
        10,
        other_identity,
        &other_storage,
    )
    .unwrap();
    let chat_store = ChatStore::open(&repository).unwrap();
    let header = TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: other_identity.to_owned(),
        chat: 10,
        agent: Some(ChatAgent::chosen(AgentModel::CodexSol)),
        backend: None,
        model: None,
        branch: other_workspace.branch.clone(),
        worktree: other_workspace.path.clone(),
        base_branch: other_workspace.base_branch.clone(),
        base_oid: other_workspace.base_oid.clone(),
        workspace_deferred: false,
        worktrees_on_demand: false,
        created_unix_ms: now_unix_ms(),
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    };
    seeddesk_atomic_file::write(
        chat_store.log_path(other_identity),
        format!("{}\n", serde_json::to_string(&header).unwrap()),
    )
    .unwrap();

    let canonical_secret = repository.join("canonical-secret");
    seeddesk_atomic_file::write(&canonical_secret, "canonical private bytes\n").unwrap();
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/test",
        &["-e", canonical_secret.to_str().unwrap()]
    ));
    let sibling_secret = other_workspace.path.join("sibling-secret");
    seeddesk_atomic_file::write(&sibling_secret, "sibling private bytes\n").unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/grep",
        &[
            "-q",
            "sibling private bytes",
            sibling_secret.to_str().unwrap()
        ]
    ));
    let host_tmp_marker = tempfile::NamedTempFile::new().unwrap();
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/test",
        &["-e", host_tmp_marker.path().to_str().unwrap()]
    ));

    let broker = ChatBuildBroker::start(&workspace, 99).unwrap();
    let layout = seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        &agent_home_directory().unwrap(),
    );
    seeddesk_core::runtime_installation::prepare_storage(&layout).unwrap();
    let performance_directory = layout.resolve(PERFORMANCE_DIRECTORY);
    fs::create_dir_all(&performance_directory).unwrap();
    fs::set_permissions(&performance_directory, fs::Permissions::from_mode(0o700)).unwrap();
    let sandbox_command = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            99,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap();
    let args: Vec<_> = sandbox_command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    for storage in [
        workspace.path.parent().unwrap().to_string_lossy(),
        other_workspace.path.parent().unwrap().to_string_lossy(),
    ] {
        assert!(args
            .windows(3)
            .any(|t| t[0] == "--ro-bind" && t[1] == storage && t[2] == storage));
    }
    let encoded_storages = sandbox_command
        .get_envs()
        .find_map(|(n, v)| {
            (n == OsStr::new(AGENT_WORKTREES_ENV))
                .then_some(v)
                .flatten()
        })
        .unwrap();
    let mut exposed: Vec<_> = std::env::split_paths(encoded_storages).collect();
    exposed.sort();
    let mut expected_storages = vec![
        workspace.path.parent().unwrap().to_path_buf(),
        other_workspace.path.parent().unwrap().to_path_buf(),
    ];
    expected_storages.sort();
    assert_eq!(exposed, expected_storages);
    assert!(args.windows(2).any(|p| p == ["--dev", "/dev"]));
    assert!(!args.windows(3).any(|t| t[0] == "--bind" && t[1] == "/dev"));
    for masked in ["/tmp", "/run", "/var/log"] {
        assert!(args.windows(2).any(|p| p == ["--tmpfs", masked]));
    }
    let runtime_mask = args
        .windows(2)
        .position(|p| p == ["--tmpfs", "/var/lib/seeddesk"])
        .unwrap();
    let perf_expected = [
        "--ro-bind".to_owned(),
        performance_directory.to_string_lossy().into_owned(),
        performance_directory.to_string_lossy().into_owned(),
    ];
    let perf_pos = args.windows(3).position(|t| t == perf_expected);
    assert_eq!(
        perf_pos.is_some(),
        performance_record_binding(&performance_directory).is_some()
    );
    if let Some(pos) = perf_pos {
        assert!(pos > runtime_mask);
    }
    assert!(!args.windows(3).any(|t| {
        matches!(t[0].as_str(), "--bind" | "--ro-bind") && t[1] == "/run" && t[2] == "/run"
    }));
    if let Some(resolver) = resolver_binding(Path::new("/etc/resolv.conf")).unwrap() {
        let exp = [
            "--ro-bind".to_owned(),
            resolver.source.to_string_lossy().into_owned(),
            resolver.destination.to_string_lossy().into_owned(),
        ];
        assert!(args.windows(3).any(|t| t == exp));
        assert!(!resolver.destination.starts_with("/run/seeddesk"));
    }
    assert!(run_sandboxed_until_success(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "test -s /etc/resolv.conf && grep -q '^nameserver ' /etc/resolv.conf && test ! -e /run/seeddesk/control",
        ]
    ));
    assert!(run_sandboxed_until_success(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "! find /var/log -mindepth 1 -maxdepth 1 -print -quit | grep -q . && ! find /var/lib/seeddesk -mindepth 1 -maxdepth 1 ! -name performance -print -quit | grep -q .",
        ]
    ));

    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/touch",
        &["sandbox-created"]
    ));
    assert!(workspace.path.join("sandbox-created").is_file());
    fs::remove_file(workspace.path.join("sandbox-created")).unwrap();
    let shared_cache_marker = repository.join("tests/vm/cache/canonical-cache-marker");
    seeddesk_atomic_file::write(&shared_cache_marker, "shared cache\n").unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/test",
        &[
            "-f",
            workspace
                .canonical_root
                .join("tests/vm/cache/canonical-cache-marker")
                .to_str()
                .unwrap()
        ]
    ));
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[workspace
            .canonical_root
            .join("tests/vm/cache/sandbox-cache-write")
            .to_str()
            .unwrap()]
    ));
    assert!(!repository
        .join("tests/vm/cache/sandbox-cache-write")
        .is_file());
    // Nothing is mounted for the cache below the chat's worktree.
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/test",
        &[
            "!",
            "-e",
            workspace.path.join("tests/vm/cache").to_str().unwrap()
        ]
    ));
    let vm_acceptance_lock = repository.join(".git/seeddesk/vm-acceptance.lock");
    assert!(run_sandboxed_until_success(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "mkdir -p \"$(dirname \"$1\")\" && exec 8>\"$1\" && flock -n -x 8", // atomic-write: exempt a lock file
            "seeddesk-vm-lock-test",
            vm_acceptance_lock.to_str().unwrap(),
        ]
    ));

    let canonical_target = repository.join("canonical-must-stay-read-only");
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[canonical_target.to_str().unwrap()]
    ));
    assert!(!canonical_target.exists());
    let other_target = other_workspace.path.join("must-stay-read-only");
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[other_target.to_str().unwrap()]
    ));
    assert!(!other_target.exists());
    let sibling_build_status = workspace
        .sandboxed_build_helper_command(
            Path::new("/usr/bin/test"),
            &[
                "-e".to_owned(),
                sibling_secret.to_string_lossy().into_owned(),
            ],
            99,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!sibling_build_status.success());
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/git",
        &["branch", "must-not-create-canonical-ref"]
    ));

    let manager_state = repository.join(".git/seeddesk/merge-manager");
    fs::create_dir_all(&manager_state).unwrap();
    let manager_record = manager_state.join("events.jsonl");
    seeddesk_atomic_file::write(&manager_record, "{}\n").unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/test",
        &["-r", manager_record.to_str().unwrap()]
    ));
    let manager_control = repository.join(".git/seeddesk/merge-manager-control");
    fs::create_dir_all(&manager_control).unwrap();
    let manager_socket = manager_control.join("manager.sock");
    let _manager_listener = std::os::unix::net::UnixListener::bind(&manager_socket).unwrap();
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/test",
        &["-e", manager_socket.to_str().unwrap()]
    ));

    seeddesk_atomic_file::write(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { println!(\"sandboxed\"); }\n",
    )
    .unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/git",
        &["add", "crates/seeddesk-desktop/src/main.rs"]
    ));
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/git",
        &["commit", "-q", "-m", "sandboxed commit"]
    ));
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
}

use super::lifecycle_tests::helpers::{
    agent_true_cmd, assert_sandbox_test, build_helper_true_cmd, cmd_args, cmd_env, cmd_env_entry,
    cmd_has_arg, cmd_has_bind, cmd_has_bind_source, cmd_has_tmpfs, create_workspace, make_fifo,
    mount_destinations, opened_workspace_chat, run_sandbox_exit_probe, shared_state,
    workspace_chat, write_executable, write_file, ReapChildOnDrop, ALL_BUILD_SANDBOX_RESOURCES,
};
use super::paths::*;
use super::storage::*;
use super::*;
use crate::test_git::git_head;
use crate::tests_prelude::*;
use std::io::{BufRead, Read, Write};

#[track_caller]
fn assert_build_helper_can_remove(workspace: &ChatWorkspace, chat_id: u64, probe: &Path) {
    let mut command = workspace
        .sandboxed_build_helper_command(
            Path::new("/usr/bin/rm"),
            &[probe.to_str().unwrap().to_owned()],
            chat_id,
        )
        .unwrap();
    assert!(command.status().unwrap().success());
    assert!(!probe.exists());
}

fn offered_backend_representatives() -> Vec<AgentModel> {
    let mut seen = Vec::new();
    let mut representatives = Vec::new();
    for model in AgentModel::ALL {
        let backend = model.backend().expect("offered model has active backend");
        if !seen.contains(&backend) {
            seen.push(backend);
            representatives.push(model);
        }
    }
    representatives
}

#[test]
fn only_gates_and_placed_diagnostics_receive_the_runner_socket() {
    let (_temporary, _repository, workspace) = create_workspace(94);
    let shared = shared_state(&workspace);
    let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared);
    let admin_socket = seeddesk_workflow::sdscheduler_ipc::repo_admin_socket_path(&shared);
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    fs::create_dir_all(admin_socket.parent().unwrap()).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let _admin_listener = std::os::unix::net::UnixListener::bind(&admin_socket).unwrap();
    let private = shared.join("mutator-chats");
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let command = build_helper_true_cmd(&workspace, 94, resources);
        // Every brokered build and diagnostic that submits work to SDScheduler
        // receives its socket; only local post-stop cleanup stays disconnected.
        let allowed = resources != BuildSandboxResources::DIAGNOSTIC_CLEANUP;
        assert_eq!(cmd_has_arg(&command, &socket), allowed, "{resources:?}");
        assert_eq!(
            cmd_env(&command, seeddesk_workflow::sdscheduler_ipc::SOCKET_ENV).is_some(),
            allowed,
            "{resources:?}"
        );
        // No sandbox EVER receives the host-only admin socket or its environment variable.
        assert!(
            !cmd_has_arg(&command, &admin_socket)
                && !cmd_has_arg(&command, admin_socket.parent().unwrap()),
            "{resources:?} must never bind the host-only admin socket"
        );
        assert!(
            cmd_env(
                &command,
                seeddesk_workflow::sdscheduler_ipc::ADMIN_SOCKET_ENV
            )
            .is_none(),
            "{resources:?} must never receive SDSCHEDULER_ADMIN_SOCKET"
        );
        assert!(!cmd_has_arg(&command, &private));
    }
}

#[test]
fn build_sandboxes_clear_inherited_scheduler_attempt_id() {
    let (_temporary, _repository, workspace) = create_workspace(94);
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let command = build_helper_true_cmd(&workspace, 94, resources);
        assert!(
            cmd_env_entry(&command, seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV).is_none(),
            "{resources:?} starts from a cleared environment and must leave SEEDDESK_GATE_ATTEMPT_ID unset"
        );
    }
    // An agent sandbox inherits the Mutator's environment instead of clearing it,
    // so `sandboxed_workspace_command`'s explicit `env_remove` shows up as `Some(None)`.
    let broker = ChatBuildBroker::start(&workspace, 94).unwrap();
    let agent = agent_true_cmd(&workspace, 94, &broker);
    assert_eq!(
        cmd_env_entry(&agent, seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV),
        Some(None),
        "sandboxed_workspace_command must explicitly remove any inherited SEEDDESK_GATE_ATTEMPT_ID"
    );
}

#[test]
fn scheduler_public_ingress_follows_replacement_and_keeps_private_authority_hidden() {
    let (_temporary, _repository, workspace) = create_workspace(94);
    let shared = shared_state(&workspace);
    let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared);
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let private = shared.join("mutator-chats");
    write_file(private.join("central.json"), b"private key fixture");
    let script = "import os,pathlib,socket,sys\nprivate=pathlib.Path(sys.argv[1]); assert not (private/'central.json').exists()\nsock=os.environ['SDSCHEDULER_SOCKET']\nwith socket.socket(socket.AF_UNIX) as connection:\n connection.connect(sock); print('connected',flush=True); assert connection.recv(1)==b'X'\n";
    let arguments = vec!["-c".into(), script.into(), private.display().to_string()];
    let observed = retry_sandbox_probe(false, || {
        if socket.exists() {
            fs::remove_file(&socket)?;
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let mut command = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/python3"),
                &arguments,
                94,
                BuildSandboxResources::FOCUSED_COMMAND,
                None,
                None,
            )
            .unwrap();
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        let mut child = ReapChildOnDrop(command.spawn().unwrap());
        let mut output = std::io::BufReader::new(child.0.stdout.take().unwrap());
        let mut line = String::new();
        if output.read_line(&mut line)? == 0 {
            let status = child.0.wait()?;
            let mut diagnostic = String::new();
            child
                .0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut diagnostic)?;
            anyhow::bail!("SDScheduler sandbox did not reach its socket ({status}): {diagnostic}");
        }
        assert_eq!(line, "connected\n");
        let (mut connection, _) = listener.accept().unwrap();
        connection.write_all(b"X").unwrap();
        assert!(child.0.wait().unwrap().success());
        assert_eq!(
            fs::read(private.join("central.json")).unwrap(),
            b"private key fixture"
        );
        Ok(true)
    });
    assert!(observed.unwrap());
}

#[test]
fn only_authoritative_gates_are_offered_canonicals_exact_gate_machinery() {
    let (_temporary, repository, workspace) = create_workspace(95);
    let offered = |resources| {
        let command = build_helper_true_cmd(&workspace, 95, resources);
        (
            cmd_env(&command, super::environment::GATE_MACHINERY_ENV),
            cmd_env(&command, super::environment::GATE_MACHINERY_COMMIT_ENV),
            command,
        )
    };
    // Before canonical has a copy, no gate is offered one and each runs the
    // branch's own machinery.
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let (machinery, commit, _) = offered(resources);
        assert_eq!((machinery, commit), (None, None), "{resources:?}");
    }
    let copy = crate::canonical_source::ensure_canonical_source(&repository).unwrap();
    let current =
        crate::canonical_source::current_canonical_source_path(&workspace.common_git_directory)
            .unwrap();
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let (machinery, commit, command) = offered(resources);
        let authoritative = resources == BuildSandboxResources::AUTHORITATIVE_GATE;
        // One exact commit's copy, read-only at its own path; never the
        // `current` link, which moves with canonical while the gate runs.
        assert_eq!(
            cmd_has_bind(&command, "--ro-bind", &copy.path),
            authoritative,
            "{resources:?}"
        );
        assert!(!cmd_has_arg(&command, &current), "{resources:?}");
        if authoritative {
            assert_eq!(machinery.as_deref(), Some(copy.path.as_os_str()));
            assert_eq!(commit.as_deref(), Some(std::ffi::OsStr::new(&copy.commit)));
        } else {
            assert_eq!((machinery, commit), (None, None), "{resources:?}");
        }
    }
}

#[test]
fn empty_root_hides_unlisted_host_data_and_workspace_symlink_escapes() {
    let (temporary, _repository, workspace) = create_workspace(68);
    let secret = temporary
        .path()
        .join("private-user-data/mail-and-authentication-canary");
    write_file(&secret, b"unlisted private bytes");
    let escape = workspace.directory.join("outside-workspace");
    std::os::unix::fs::symlink(&secret, &escape).unwrap();
    let visible = workspace.directory.join("development-input");
    write_file(&visible, b"allowed development bytes");
    assert!(secret.is_file());
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &[
            "-c",
            "import pathlib, sys; private, escape, visible = map(pathlib.Path, sys.argv[1:]); assert not private.exists(); assert not escape.exists(); assert visible.read_bytes() == b'allowed development bytes'; assert pathlib.Path('/usr/bin/git').is_file(); assert not pathlib.Path('/media').exists() or not any(pathlib.Path('/media').iterdir())",
            secret.to_str().unwrap(),
            escape.to_str().unwrap(),
            visible.to_str().unwrap(),
        ]
    ));
}

#[test]
fn native_provider_view_exposes_only_its_selected_login_and_private_state() {
    let (temporary, _repository, workspace) = create_workspace(71);
    let profile = temporary.path().join("native-profile");
    write_file(profile.join("auth.json"), b"selected-login");
    write_file(
        profile.join("history.jsonl"),
        b"unrelated private conversation",
    );
    let state =
        crate::agents::ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
    std::os::unix::fs::symlink(profile.join("history.jsonl"), state.root.join("escape")).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 71).unwrap();
    let arguments = vec![
        "-c".to_owned(),
        format!("test \"$(cat \"$1/auth.json\")\" = selected-login && test ! -e \"$1/history.jsonl\" && test ! -e \"$1/escape\"; status=$?; if [ \"$status\" -eq 0 ]; then exit {SANDBOX_PROBE_TRUE_EXIT}; else exit {SANDBOX_PROBE_FALSE_EXIT}; fi"),
        "native-state-probe".to_owned(),
        profile.to_str().unwrap().to_owned(),
    ];
    let observed = run_sandbox_exit_probe(true, "native-state sandbox", || {
        Ok(workspace
            .sandboxed_agent_command_with_provider_state(
                Path::new("/bin/sh"),
                &arguments,
                71,
                AgentModel::CodexSol,
                broker.access(),
                None,
                Some(&state),
            )?
            .output()?)
    });
    assert!(observed);
}

#[test]
fn codex_account_switch_keeps_native_paths_and_uses_the_selected_login_and_software() {
    let (temporary, _repository, workspace) = create_workspace(72);
    let original = temporary.path().join("original-profile");
    let selected = temporary.path().join("selected-profile");
    for (profile, login) in [
        (&original, b"original-login"),
        (&selected, b"selected-login"),
    ] {
        write_file(profile.join("auth.json"), login);
        write_file(profile.join("skills/selected"), login);
        write_file(profile.join("AGENTS.md"), login);
        write_file(profile.join("history.jsonl"), b"unrelated history");
    }
    write_file(
        selected.join("config.toml"),
        b"model_reasoning_effort = 'max'\n",
    );
    let state = crate::agents::ProviderState::prepare_at(
        &workspace,
        AgentModel::CodexSol,
        &selected,
        &original,
    )
    .unwrap();
    write_file(
        state.root.join("sessions/original.jsonl"),
        b"this chat's history",
    );
    let broker = ChatBuildBroker::start(&workspace, 72).unwrap();
    let arguments = vec![
        "-c".to_owned(),
        format!("set -x; test \"$(cat \"$1/auth.json\")\" = selected-login && test \"$(cat \"$1/AGENTS.md\")\" = selected-login && test \"$(cat \"$1/skills/selected\")\" = selected-login && test \"$(cat \"$1/config.toml\")\" = \"model_reasoning_effort = 'max'\n[features]\" && test \"$(cat \"$1/sessions/original.jsonl\")\" = \"this chat's history\" && test ! -e \"$1/history.jsonl\" && test ! -e \"$2/auth.json\"; status=$?; if [ \"$status\" -eq 0 ]; then exit {SANDBOX_PROBE_TRUE_EXIT}; else exit {SANDBOX_PROBE_FALSE_EXIT}; fi"),
        "native-account-switch-probe".to_owned(),
        original.to_str().unwrap().to_owned(),
        selected.to_str().unwrap().to_owned(),
    ];
    let observed = run_sandbox_exit_probe(true, "account-switch sandbox", || {
        Ok(workspace
            .sandboxed_agent_command_with_provider_state(
                Path::new("/bin/sh"),
                &arguments,
                72,
                AgentModel::CodexSol,
                broker.access(),
                None,
                Some(&state),
            )?
            .output()?)
    });
    assert!(observed);
    // Only a sign-in in the shape Codex writes reaches the selected profile.
    let refreshed = br#"{"tokens":{"access_token":"refreshed-login"}}"#;
    write_file(state.root.join("auth.json"), refreshed);
    drop(state);
    assert_eq!(
        fs::read(original.join("auth.json")).unwrap(),
        b"original-login"
    );
    assert_eq!(fs::read(selected.join("auth.json")).unwrap(), refreshed);
}

#[test]
fn relocated_integration_is_readable_while_private_payloads_stay_masked() {
    use seeddesk_workflow::worktree_storage::artifacts::IntegrationPlacement;
    let (temporary, _repository, workspace) = create_workspace(64);
    let shared = shared_state(&workspace);
    let manager = shared.join("merge-manager");
    let integration = workspace
        .private_state_directory
        .join("integration-worktree");
    let visible = integration.join("warm-output");
    write_file(&visible, b"retained build");
    write_file(
        manager.join("integration-storage.json"),
        serde_json::to_vec(&IntegrationPlacement {
            schema: 1,
            destination: integration.clone(),
            copied: true,
            placed: true,
            legacy_inode: None,
        })
        .unwrap(),
    );
    let hidden = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Soak)
        .unwrap()
        .join("private");
    write_file(&hidden, b"private soak record");
    assert_sandbox_test(&workspace, "-r", &visible, true, "");
    assert_sandbox_test(&workspace, "-w", &visible, false, "");
    assert_sandbox_test(&workspace, "-e", &hidden, false, "");

    // It is neither shown nor copied from once others can change its base.
    let common = &workspace.common_git_directory;
    let shown = || super::storage::trusted_integration_worktree(common).unwrap();
    assert_eq!(shown(), Some(integration));
    let base = temporary.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(shown(), None);
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(manager.join("integration-storage.json")).unwrap();
    assert_eq!(shown(), Some(manager.join("integration-worktree")));
}

/// A job gate keeps no checklist of its own: what passed is a proof in the
/// shared store. So no build sandbox is shown a ledger, the lifecycle record
/// the controller once published, or the variables that named them.
#[test]
fn no_build_sandbox_is_shown_a_checklist_to_resume() {
    let (_temporary, _repository, workspace) = create_workspace(62);
    let retired_mounts = [
        std::ffi::OsStr::new("/run/seeddesk/gate-checkpoints"),
        std::ffi::OsStr::new("/run/seeddesk/gate-lifecycle"),
    ];
    for resources in [
        BuildSandboxResources::AUTHORITATIVE_GATE,
        BuildSandboxResources::FLAKE_GATE,
        BuildSandboxResources::VM_LAB_BUILD,
        BuildSandboxResources::VM_DIAGNOSTIC,
        BuildSandboxResources::FULL_REPOSITORY_DIAGNOSTIC,
        BuildSandboxResources::FOCUSED_COMMAND,
    ] {
        let command = build_helper_true_cmd(&workspace, 62, resources);
        assert!(
            !retired_mounts
                .iter()
                .any(|mount| cmd_has_arg(&command, mount)),
            "{resources:?}"
        );
        for retired in [
            "SEEDDESK_GATE_CHECKPOINT_DIRECTORY",
            "SEEDDESK_GATE_CHECKPOINT_STANDING",
            "SEEDDESK_GATE_SESSION",
            "SEEDDESK_GATE_LINEAGE",
        ] {
            assert!(
                cmd_env(&command, retired).is_none(),
                "{resources:?}: {retired}"
            );
        }
    }
}

#[test]
fn a_chat_sandbox_anchors_the_git_directories_it_binds_writable() {
    let (_temporary, repository, workspace) = create_workspace(62);
    let (reference_directory, reflog_directory) =
        chat_branch_directories(&repository, &workspace.branch);

    build_helper_true_cmd(&workspace, 62, BuildSandboxResources::AUTHORITATIVE_GATE);

    assert!(reference_directory.join(SANDBOX_BIND_ANCHOR_NAME).is_file());
    assert!(reflog_directory.join(SANDBOX_BIND_ANCHOR_NAME).is_file());
}

#[test]
fn shared_vm_mount_sources_reject_final_symlinks() {
    let (temporary, repository) = test_repository();
    let redirected_cache = temporary.path().join("redirected-cache");
    fs::create_dir(&redirected_cache).unwrap();
    std::os::unix::fs::symlink(&redirected_cache, repository.join("tests/vm/cache")).unwrap();
    let error = ChatWorkspace::create(&repository, 8).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));
    fs::remove_file(repository.join("tests/vm/cache")).unwrap();

    // Chat creation initializes shared Mutator state before reaching the rejected cache.
    // Give each final-component attack its own repository so earlier failures never leak state into
    // later cases.
    let (state_temporary, state_repository) = test_repository();
    let common_git_directory = state_repository.join(".git");
    let redirected_state = state_temporary.path().join("redirected-state");
    fs::create_dir(&redirected_state).unwrap();
    std::os::unix::fs::symlink(&redirected_state, common_git_directory.join("seeddesk")).unwrap();
    let error = ensure_vm_acceptance_lock(&common_git_directory).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));

    let (lock_temporary, lock_repository) = test_repository();
    let common_git_directory = lock_repository.join(".git");
    fs::create_dir(common_git_directory.join("seeddesk")).unwrap();
    let redirected_lock = lock_temporary.path().join("redirected-lock");
    seeddesk_atomic_file::write(&redirected_lock, "not the shared lock\n").unwrap();
    std::os::unix::fs::symlink(
        &redirected_lock,
        common_git_directory.join("seeddesk/vm-acceptance.lock"),
    )
    .unwrap();
    let error = ensure_vm_acceptance_lock(&common_git_directory).unwrap_err();
    assert!(format!("{error:#}").contains("open exact shared VM acceptance lock"));
}

/// `/bin/sh` for the focused VM script, stripping Test Worker Pool, trusted-broker, and caller
/// selector env vars.
/// `make focused` runs tests inside a placed job whose marker would otherwise skip the broker
/// hand-off under test.
fn focused_vm_command(script: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command.arg(script);
    for name in [
        "SEEDDESK_SDSCHEDULER_PLACED",
        "SEEDDESK_JOB_ID",
        "SEEDDESK_ISOLATED_VALIDATION",
        BUILD_BROKER_ACTIVE_ENV,
        "VM_MODE",
        "VM_CASE",
        "VM_REPEAT",
        "VM_REPEAT_FIRST",
        "VM_PROFILE",
        "VM_SEED",
        "VM_REVISION",
        "VM_KEEP_GOING",
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn focused_vm_script_delegates_one_validated_mode_to_the_broker() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let focused_script = root.join("scripts/test-vm.sh");
    write_file(
        &focused_script,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/test-vm.sh"
        )),
    );
    let client = root.join("trusted-client");
    write_executable(
        &client,
        0o700,
        "#!/bin/sh\nprintf '%s\\n' \"$@\"\nsed -n '1,2p' .artifacts/focused-vm-selection/request\nexit 23\n",
    );
    let run_focused = |envs: &[(&str, &str)]| {
        let mut command = focused_vm_command(&focused_script);
        command
            .env("SEEDDESK_MUTATOR_WORKTREE", root)
            .env(BUILD_BROKER_SOCKET_ENV, "/private/build.sock")
            .env(
                BUILD_BROKER_CREDENTIAL_ENV,
                "0123456789abcdef0123456789abcdef",
            )
            .env(BUILD_BROKER_CLIENT_ENV, &client);
        for (name, value) in envs {
            command.env(name, value);
        }
        command.output().unwrap()
    };

    let output = run_focused(&[("VM_MODE", "desktop")]);
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{VM_TEST_BROKER_CLIENT_ARGUMENT}\ndesktop\ndesktop\n\n")
    );
    assert!(output.stderr.is_empty());
    assert!(!root
        .join(".artifacts/focused-vm-selection/request")
        .exists());

    let selected = run_focused(&[("VM_MODE", "desktop"), ("VM_CASE", "reload")]);
    assert_eq!(selected.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(selected.stdout).unwrap(),
        format!("{VM_TEST_BROKER_CLIENT_ARGUMENT}\ndesktop\ndesktop\nreload\n")
    );
    assert!(selected.stderr.is_empty());
    assert!(!root
        .join(".artifacts/focused-vm-selection/request")
        .exists());

    let invalid = run_focused(&[("VM_MODE", "everything")]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8(invalid.stderr)
        .unwrap()
        .contains("VM_MODE=vkms|full|desktop|mutator"));

    let invalid_case = run_focused(&[("VM_MODE", "desktop"), ("VM_CASE", "reload;surprise")]);
    assert_eq!(invalid_case.status.code(), Some(2));
    assert!(String::from_utf8(invalid_case.stderr)
        .unwrap()
        .contains("lowercase letters, digits, and internal hyphens"));

    let incomplete = focused_vm_command(&focused_script)
        .env("VM_MODE", "full")
        .env("SEEDDESK_MUTATOR_WORKTREE", root)
        .env(BUILD_BROKER_SOCKET_ENV, "/private/build.sock")
        .env_remove(BUILD_BROKER_CREDENTIAL_ENV)
        .env_remove(BUILD_BROKER_CLIENT_ENV)
        .output()
        .unwrap();
    assert!(!incomplete.status.success());
    assert!(String::from_utf8(incomplete.stderr)
        .unwrap()
        .contains("complete authenticated build broker environment"));
}

#[test]
fn complete_gate_profile_delegates_to_its_diagnostic_broker_operation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let profile_script = root.join("scripts/test-all-profile.sh");
    write_file(
        &profile_script,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/test-all-profile.sh"
        )),
    );
    let client = root.join("trusted-client");
    write_executable(
        &client,
        0o700,
        "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 29\n",
    );

    let output = Command::new("/bin/sh")
        .arg(&profile_script)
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

    assert_eq!(output.status.code(), Some(29));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{TEST_ALL_PROFILE_BROKER_CLIENT_ARGUMENT}\n")
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn direct_outer_build_sandbox_preserves_usable_kvm_when_available() {
    let (_temporary, _repository, workspace) = create_workspace(43);
    let available = Command::new("/bin/sh")
        .args(["-c", "test -r /dev/kvm && test -w /dev/kvm"])
        .status()
        .unwrap()
        .success();
    let status = workspace
        .sandboxed_build_helper_command(
            Path::new("/bin/sh"),
            &[
                "-c".to_owned(),
                format!("if test -r /dev/kvm && test -w /dev/kvm; then exit {SANDBOX_PROBE_TRUE_EXIT}; else exit {SANDBOX_PROBE_FALSE_EXIT}; fi"),
            ],
            43,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(if available {
            SANDBOX_PROBE_TRUE_EXIT
        } else {
            SANDBOX_PROBE_FALSE_EXIT
        })
    );
}

#[test]
fn mutator_settings_persist_validated_read_only_mounts() {
    let home = agent_home_directory().unwrap();
    let mount = tempfile::TempDir::new_in(&home).unwrap();
    let marker = mount.path().join("reference-marker");
    seeddesk_atomic_file::write(&marker, "look here\n").unwrap();

    let (_temporary, repository) = test_repository();
    let store = MutatorSettingsStore::open(&repository).unwrap();
    assert!(store.stored_read_only_mounts().unwrap().is_empty());

    let mount_path = fs::canonicalize(mount.path()).unwrap();
    let saved = store
        .set_read_only_mounts(std::slice::from_ref(&mount_path))
        .unwrap();
    assert_eq!(saved, vec![mount_path]);
    let opened_paths: Vec<PathBuf> = store
        .opened_read_only_mounts()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(opened_paths, saved);

    let reloaded = MutatorSettingsStore::open(&repository).unwrap();
    assert_eq!(reloaded.stored_read_only_mounts().unwrap(), saved);

    let home_error = validate_agent_read_only_mount(
        home.as_os_str(),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap_err();
    assert!(format!("{home_error:#}").contains("replace $HOME"));

    let canonical_error = validate_agent_read_only_mount(
        repository.as_os_str(),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap_err();
    assert!(format!("{canonical_error:#}").contains("canonical SeedDesk checkout"));
}

#[test]
fn shared_settings_are_edited_without_undoing_each_other() {
    let (temporary, repository) = test_repository();
    let first = MutatorSettingsStore::open(&repository).unwrap();
    let second = MutatorSettingsStore::open(&repository).unwrap();
    let mount = tempfile::tempdir().unwrap();
    let storage_base = temporary.path().join("extra-storage");
    fs::create_dir(&storage_base).unwrap();
    let storage_bases = first.add_worktree_storage_base(&storage_base).unwrap();
    assert_eq!(first.load().unwrap().cpu_target_percent, None);
    first.set_build_previews_on_demand(false).unwrap();
    second.set_cpu_target(Some(65)).unwrap();
    let mount_path = fs::canonicalize(mount.path()).unwrap();
    let mounted = first
        .set_read_only_mounts(std::slice::from_ref(&mount_path))
        .unwrap();
    assert!(!second.load().unwrap().build_previews_on_demand);
    assert_eq!(second.load().unwrap().cpu_target_percent, Some(65));
    second.set_cpu_target(None).unwrap();
    assert_eq!(
        first.validated_panel_settings().unwrap(),
        PanelSettings {
            mounts: mounted,
            cpu_target_percent: None,
            worktree_storage_bases: storage_bases,
        }
    );
    for refused in [5, 101] {
        assert!(first.set_cpu_target(Some(refused)).is_err());
    }
    assert_eq!(second.load().unwrap().cpu_target_percent, None);
    assert!(
        !MutatorSettingsStore::open(&repository)
            .unwrap()
            .load()
            .unwrap()
            .build_previews_on_demand
    );
}

#[test]
fn read_only_mounts_and_worktree_storage_cannot_cover_each_other() {
    let (temporary, repository) = test_repository();
    let base = temporary.path().join("external-volume");
    fs::create_dir(&base).unwrap();
    let store = MutatorSettingsStore::open(&repository).unwrap();
    let configured = store.add_worktree_storage_base(&base).unwrap();

    let error = store
        .set_read_only_mounts(&[configured[0].clone()])
        .unwrap_err();
    assert!(format!("{error:#}").contains("overlaps"));

    store.remove_worktree_storage_base(&configured[0]).unwrap();
    store
        .set_read_only_mounts(&[configured[0].clone()])
        .unwrap();
    let error = store.add_worktree_storage_base(&configured[0]).unwrap_err();
    assert!(format!("{error:#}").contains("overlaps"));
    assert!(store.validated_worktree_storage_bases().unwrap().is_empty());
}

/// The scheduler reads the person's CPU target from Mutator Settings itself,
/// so no sandbox is told one, whatever the settings choose; nor are the
/// capacities it replaced. Sealed, so the Mutator under test inherits nothing.
#[test]
fn no_sandbox_is_told_a_cpu_target_or_a_slot_capacity() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository, workspace) = create_workspace(73);
    let store = MutatorSettingsStore::open(&repository).unwrap();
    store.set_cpu_target(Some(65)).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 73).unwrap();
    for command in [
        workspace
            .sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 73)
            .unwrap(),
        workspace
            .sandboxed_vm_build_helper_command(Path::new("/usr/bin/true"), &[], 73)
            .unwrap(),
        agent_true_cmd(&workspace, 73, &broker),
    ] {
        for retired in [
            "SEEDDESK_TEST_WORKER_CPU_TARGET",
            "SEEDDESK_GATE_SLOTS",
            "SEEDDESK_VM_ACCEPTANCE_SLOTS",
        ] {
            assert_eq!(cmd_env(&command, retired), None, "{retired}");
        }
    }
}

/// Gates write proofs and passing component outputs to shared stores as jobs pass (`make vm-build`
/// shares component-store access); diagnostic builds see neither.
/// Agents and focused commands get read-only access to both so focused commands match the agent's
/// shell.
#[test]
fn the_proof_store_is_writable_for_a_gate_readable_for_an_agent_and_absent_otherwise() {
    let (_temporary, _repository, workspace) = create_workspace(74);
    let shared = shared_state(&workspace);
    for (directory, variable) in [
        (
            seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME,
            seeddesk_core::gate_history::PROOF_STORE_ENV,
        ),
        (
            seeddesk_core::gate_history::COMPONENT_STORE_DIRECTORY_NAME,
            seeddesk_core::gate_history::COMPONENT_STORE_ENV,
        ),
    ] {
        let store = shared.join(directory);
        let binds = |command: &Command, flag: &str| cmd_has_bind(command, flag, &store);
        let named = |command: &Command| cmd_env(command, variable);

        let gate = workspace
            .sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 74)
            .unwrap();
        assert!(store.is_dir(), "{directory} is created before it is bound");
        let is_proof = variable == seeddesk_core::gate_history::PROOF_STORE_ENV;
        let assert_gate_access = |command: &Command, label: &str| {
            if is_proof {
                assert!(
                    binds(command, "--ro-bind") && !binds(command, "--bind"),
                    "{label} sees {directory} strictly read-only"
                );
            } else {
                assert!(binds(command, "--bind"), "{label} writes to {directory}");
            }
            assert_eq!(named(command), Some(store.clone().into_os_string()));
        };
        assert_gate_access(&gate, "a gate");

        // The Flake Gate reads flake records from the shared proof store
        // read-only; SDScheduler owns every flake proof write on the host.
        let flake_gate = workspace
            .sandboxed_flake_gate_helper_command(Path::new("/usr/bin/true"), &[], 74)
            .unwrap();
        assert_gate_access(&flake_gate, "the Flake Gate");

        let broker = ChatBuildBroker::start(&workspace, 74).unwrap();
        let agent = agent_true_cmd(&workspace, 74, &broker);
        assert!(binds(&agent, "--ro-bind"), "an agent reads {directory}");
        assert!(!binds(&agent, "--bind"), "an agent never writes to it");
        assert_eq!(named(&agent), Some(store.clone().into_os_string()));
        drop(broker);

        let vm_build = workspace
            .sandboxed_vm_build_helper_command(Path::new("/usr/bin/true"), &[], 74)
            .unwrap();
        if variable == seeddesk_core::gate_history::COMPONENT_STORE_ENV {
            assert!(
                binds(&vm_build, "--bind"),
                "make vm-build takes and keeps runtime components"
            );
            assert_eq!(named(&vm_build), Some(store.clone().into_os_string()));
        } else {
            assert!(!binds(&vm_build, "--bind") && !binds(&vm_build, "--ro-bind"));
            assert_eq!(
                named(&vm_build),
                None,
                "a diagnostic VM bundle neither relies on a proof nor writes one"
            );
        }
        let diagnostic = workspace
            .sandboxed_focused_vm_test_helper_command(Path::new("/usr/bin/true"), &[], 74)
            .unwrap();
        assert!(!binds(&diagnostic, "--bind") && !binds(&diagnostic, "--ro-bind"));
        assert_eq!(
            named(&diagnostic),
            None,
            "a diagnostic build is told of no {directory}, whatever its launcher inherited"
        );

        let fresh_install = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/python3"),
                &[
                    "tools/fresh-install/fresh_install.py".into(),
                    "--cache".into(),
                    workspace
                        .path
                        .join("fresh-cache")
                        .to_string_lossy()
                        .into_owned(),
                    "control".into(),
                ],
                74,
                BuildSandboxResources::FRESH_INSTALL_DIAGNOSTIC,
                None,
                None,
            )
            .unwrap();
        assert!(!binds(&fresh_install, "--bind") && !binds(&fresh_install, "--ro-bind"));
        assert_eq!(
            named(&fresh_install),
            None,
            "fresh-install receives no proof or component store"
        );

        let focused = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/bin/sh"),
                &["-c".to_owned(), "true".to_owned()],
                74,
                BuildSandboxResources::FOCUSED_COMMAND,
                None,
                None,
            )
            .unwrap();
        assert!(
            binds(&focused, "--ro-bind"),
            "a focused command reads {directory}"
        );
        assert!(
            !binds(&focused, "--bind"),
            "a focused command never writes to it"
        );
        assert_eq!(named(&focused), Some(store.clone().into_os_string()));
        assert!(
            !cmd_has_arg(&focused, "/dev/kvm"),
            "a focused command is shown no VM hardware, as the agent's shell has none"
        );
    }
    // Gates receive the separate non-authoritative tree-check memo cache writable
    // while `proofs/` stays read-only; agents and focused commands do not.
    let tree_cache = shared.join(seeddesk_core::gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME);
    for (command, expected_rw) in [
        (
            workspace
                .sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 74)
                .unwrap(),
            true,
        ),
        (
            workspace
                .sandboxed_flake_gate_helper_command(Path::new("/usr/bin/true"), &[], 74)
                .unwrap(),
            true,
        ),
        (
            build_helper_true_cmd(&workspace, 74, BuildSandboxResources::FOCUSED_COMMAND),
            false,
        ),
    ] {
        assert_eq!(cmd_has_bind(&command, "--bind", &tree_cache), expected_rw);
        assert_eq!(
            cmd_env(&command, seeddesk_core::gate_history::TREE_CHECK_CACHE_ENV),
            expected_rw.then(|| tree_cache.clone().into_os_string())
        );
    }
}

#[test]
fn fresh_install_diagnostic_binds_no_cache_directory_and_creates_none() {
    let (_temporary, _repository, workspace) = create_workspace(75);
    let external_parent = tempfile::tempdir().unwrap();
    let external_parent_path = fs::canonicalize(external_parent.path()).unwrap();
    let named_cache = external_parent_path.join("seeddesk-fresh-install");
    let named_cache_text = named_cache.to_string_lossy().into_owned();
    let default_cache = agent_home_directory()
        .unwrap()
        .join(".cache/seeddesk-fresh-install");
    assert!(!named_cache.exists());

    let cases: [Vec<String>; 3] = [
        vec![
            "tools/fresh-install/fresh_install.py".into(),
            "--cache".into(),
            named_cache_text.clone(),
            "control".into(),
        ],
        vec![
            "tools/fresh-install/fresh_install.py".into(),
            format!("--cache={named_cache_text}"),
            "control".into(),
        ],
        vec![
            "tools/fresh-install/fresh_install.py".into(),
            "control".into(),
        ],
    ];

    for arguments in &cases {
        let command = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/python3"),
                arguments,
                75,
                BuildSandboxResources::FRESH_INSTALL_DIAGNOSTIC,
                None,
                None,
            )
            .unwrap();
        for candidate in [&named_cache, &default_cache] {
            assert!(
                !cmd_has_bind_source(&command, "--bind", candidate),
                "fresh-install diagnostic must not --bind {}",
                candidate.display()
            );
            assert!(
                !cmd_has_bind_source(&command, "--ro-bind", candidate),
                "fresh-install diagnostic must not --ro-bind {}",
                candidate.display()
            );
        }
        assert!(
            !named_cache.exists(),
            "fresh-install diagnostic must not create {}",
            named_cache.display()
        );
    }
}

/// Build sandboxes run via the Test Worker Pool under a delegated background cgroup: once
/// delegated, the group is bound writable and the host cgroup namespace is kept (otherwise the
/// kernel refuses cgroup moves).
/// When missing or undelegated, nothing is shown and the pool reads job memory from the process
/// tree; agents never see it.
#[test]
fn build_sandboxes_are_shown_the_delegated_background_group_and_agents_are_not() {
    let (_temporary, _repository, workspace) = create_workspace(78);
    let cgroups = tempfile::tempdir().unwrap();
    let group = cgroups.path().join("seeddesk-background-work.service");
    super::sandbox::TEST_BACKGROUND_WORK_GROUP
        .with(|stand_in| *stand_in.borrow_mut() = Some(group.clone()));
    let cgroup_env = seeddesk_workflow::gate_slots::TEST_WORKER_CGROUP_ENV;
    let builds = || {
        [
            (
                "the authoritative gate",
                workspace
                    .sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 78)
                    .unwrap(),
            ),
            (
                "a VM-lab build",
                workspace
                    .sandboxed_vm_build_helper_command(Path::new("/usr/bin/true"), &[], 78)
                    .unwrap(),
            ),
            (
                "a focused VM layer",
                workspace
                    .sandboxed_focused_vm_test_helper_command(Path::new("/usr/bin/true"), &[], 78)
                    .unwrap(),
            ),
            (
                "the Full Repository diagnostic",
                build_helper_true_cmd(
                    &workspace,
                    78,
                    BuildSandboxResources::FULL_REPOSITORY_DIAGNOSTIC,
                ),
            ),
        ]
    };

    for state in ["missing", "not delegated"] {
        if state == "not delegated" {
            // The group exists, but its children have no memory accounting
            // of their own, as before the controller delegates it.
            write_file(group.join("cgroup.procs"), "");
            write_file(group.join("cgroup.subtree_control"), "cpu io\n");
        }
        for (name, command) in builds() {
            assert!(
                !cmd_has_bind(&command, "--bind", &group),
                "{name} is shown a {state} group"
            );
            assert_eq!(
                cmd_env(&command, cgroup_env),
                None,
                "{name} names a {state} group"
            );
        }
    }

    write_file(group.join("cgroup.subtree_control"), "cpu io memory\n");
    for (name, command) in builds() {
        assert!(
            cmd_has_bind(&command, "--bind", &group),
            "{name} is not shown the delegated group"
        );
        assert_eq!(
            cmd_env(&command, cgroup_env),
            Some(group.clone().into_os_string()),
            "{name}"
        );
        assert!(
            !command.get_args().any(|argument| {
                argument == "--unshare-all"
                    || argument.to_string_lossy().starts_with("--unshare-cgroup")
            }),
            "{name} gives up the host's cgroup namespace"
        );
    }

    let broker = ChatBuildBroker::start(&workspace, 78).unwrap();
    let agent = agent_true_cmd(&workspace, 78, &broker);
    assert!(
        !cmd_has_bind(&agent, "--bind", &group),
        "an agent is never shown the group"
    );
    // A build sandbox's environment starts empty, so only what it is given
    // can reach it; an agent's starts from the Mutator's own.
    assert_eq!(
        cmd_env_entry(&agent, cgroup_env),
        Some(None),
        "nor told of one, whatever the Mutator inherited"
    );
}

#[test]
fn heavy_builds_refuse_when_background_work_is_unavailable_while_light_agents_keep_running() {
    struct RestoreStatus;
    impl Drop for RestoreStatus {
        fn drop(&mut self) {
            super::sandbox::TEST_BACKGROUND_WORK_STATUS_PATH.with(|slot| *slot.borrow_mut() = None);
        }
    }

    let (_temporary, _repository, workspace) = create_workspace(78);
    let runtime_dir = tempfile::tempdir().unwrap();
    let status_path = seeddesk_core::resource_control::write_background_work_status(
        runtime_dir.path(),
        &seeddesk_core::resource_control::BackgroundWorkState::Unavailable(
            seeddesk_core::resource_control::BackgroundWorkUnavailable::new(
                "seeddesk-background-work.service missing",
            ),
        ),
    )
    .unwrap();
    super::sandbox::TEST_BACKGROUND_WORK_STATUS_PATH
        .with(|slot| *slot.borrow_mut() = Some(status_path.clone()));
    let _restore = RestoreStatus;

    for (label, result) in [
        (
            "authoritative gate",
            workspace.sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 78),
        ),
        (
            "VM build",
            workspace.sandboxed_vm_build_helper_command(Path::new("/usr/bin/true"), &[], 78),
        ),
        (
            "focused VM test",
            workspace.sandboxed_focused_vm_test_helper_command(Path::new("/usr/bin/true"), &[], 78),
        ),
        (
            "full diagnostic",
            workspace.sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/true"),
                &[],
                78,
                BuildSandboxResources::FULL_REPOSITORY_DIAGNOSTIC,
                None,
                None,
            ),
        ),
    ] {
        let error = result.expect_err(&format!("{label} must fail closed while unavailable"));
        let message = format!("{error:#}");
        assert!(
            message.contains("background work protection is unavailable"),
            "{label}: {message}"
        );
        assert!(
            message.contains("seeddesk-background-work.service missing"),
            "{label}: {message}"
        );
        assert!(message.contains("Retry"), "{label}: {message}");
    }

    // Light Mutator agent processes continue working with the nice >= 10 fallback.
    let broker = ChatBuildBroker::start(&workspace, 78).unwrap();
    let agent = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            78,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .expect("light agent must remain allowed while background work is unavailable");
    assert_eq!(
        cmd_env(
            &agent,
            seeddesk_core::gate_priority::BACKGROUND_WORK_MINIMUM_NICE_ENV
        )
        .as_deref(),
        Some(OsStr::new("10"))
    );

    seeddesk_core::resource_control::write_background_work_status(
        runtime_dir.path(),
        &seeddesk_core::resource_control::BackgroundWorkState::Available(
            seeddesk_core::resource_control::BackgroundWorkControl::available_for_test(),
        ),
    )
    .unwrap();
    workspace
        .sandboxed_build_helper_command(Path::new("/usr/bin/true"), &[], 78)
        .expect("heavy build resumes once background work is available");
}

/// The scheduler orders chats by the person's list, never by when a chat's
/// first message came in, so no sandbox names that moment.
#[test]
fn no_sandbox_names_when_its_chats_first_message_came_in() {
    let (_temporary, _repository, workspace) = create_workspace(76);
    let command = build_helper_true_cmd(&workspace, 76, BuildSandboxResources::AUTHORITATIVE_GATE);
    assert!(cmd_env_entry(&command, "SEEDDESK_TEST_WORKER_SINCE").is_none());
}

/// A sandbox replaces the shared-state directory with a tmpfs, so a gate's
/// scheduler client is told where that directory is; the old scheduler's
/// file is neither created nor bound in, and neither is its job history.
#[test]
fn brokered_builds_are_told_the_shared_state_directory_and_get_no_old_pool_file() {
    let (_temporary, _repository, workspace) = create_workspace(79);
    let command = build_helper_true_cmd(&workspace, 79, BuildSandboxResources::AUTHORITATIVE_GATE);
    let shared = shared_state(&workspace);
    assert_eq!(
        cmd_env(&command, seeddesk_workflow::gate_slots::SHARED_STATE_ENV).as_deref(),
        Some(shared.as_os_str())
    );
    assert!(cmd_env_entry(&command, "SEEDDESK_VALIDATION_GATE_LOCK").is_none());
    // The retired scheduler lock and job history are neither created nor bound into the sandbox.
    // Other files in `shared` (such as a canonical-store lock from the fixture) belong to the host,
    // not the sandbox.
    let arguments = cmd_args(&command);
    for old in [
        shared.join("acceptance-gate.lock"),
        shared.join("job-history"),
    ] {
        assert!(!old.exists(), "{} is made", old.display());
        assert!(
            !arguments
                .iter()
                .any(|argument| Path::new(argument).starts_with(&old)),
            "{} is bound: {arguments:?}",
            old.display()
        );
    }
}

/// Guards against the old separate repair sandbox bug where an empty `/run` hid the background-work
/// endpoint and read-only shared Git state broke `scripts/cargo.sh`, `make job`, and `make test-vm`
/// pre-compile.
/// Repair runs in an ordinary chat whose agent reaches its broker, sees shared state, keeps
/// `proofs/` read-only, and moves only its own branch.
#[test]
fn a_repair_chats_agent_runs_focused_work_through_the_scheduler_and_accepts_nothing() {
    let (_temporary, repository) = test_repository();
    let base = git_head(&repository);
    let workspace = ChatWorkspace::create_for_merge_repair(&repository, 81, &base).unwrap();
    let shared = shared_state(&workspace);

    let broker = ChatBuildBroker::start(&workspace, 81).unwrap();
    let agent = agent_true_cmd(&workspace, 81, &broker);
    drop(broker);
    assert_eq!(
        cmd_env(&agent, seeddesk_workflow::gate_slots::SHARED_STATE_ENV).as_deref(),
        Some(shared.as_os_str()),
        "the agent's scheduler client is told the host's one shared-state directory"
    );
    let holds = |script: &str| run_sandboxed_until_success(&workspace, "/bin/sh", &["-c", script]);
    assert!(
        holds(&format!(
            "[ -d \"${{{}}}\" ]",
            seeddesk_workflow::gate_slots::SHARED_STATE_ENV
        )),
        "the shared-state directory is where the agent is told it is"
    );
    let background = seeddesk_core::resource_control::BACKGROUND_WORK_SOCKET_ENV;
    assert!(
        holds(&format!(
            "[ -z \"${{{background}+set}}\" ] || [ -S \"${{{background}}}\" ]"
        )),
        "a job is never told to enroll through an endpoint the sandbox does not show"
    );
    assert!(
        holds(&format!(
            "[ -S \"${{{BUILD_BROKER_SOCKET_ENV}}}\" ] && [ -x \"${{{BUILD_BROKER_CLIENT_ENV}}}\" ] \
             && [ -n \"${{{BUILD_BROKER_CREDENTIAL_ENV}}}\" ]"
        )),
        "make test-vm and make check reach the chat's own broker"
    );

    let proofs = shared.join(seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME);
    assert_sandbox_test(&workspace, "-d", &proofs, true, "");
    assert_sandbox_test(
        &workspace,
        "-w",
        &proofs,
        false,
        "only the chat's gate writes a proof, never its agent",
    );
    let (own_references, own_reflogs) = chat_branch_directories(&repository, &workspace.branch);
    for own in [own_references, own_reflogs] {
        assert_sandbox_test(
            &workspace,
            "-w",
            &own,
            true,
            "the agent commits on its own branch",
        );
    }
    let git = repository.join(".git");
    for metadata in [git.clone(), git.join("refs"), git.join("refs/heads")] {
        assert_sandbox_test(
            &workspace,
            "-w",
            &metadata,
            false,
            "no other reference moves from inside the sandbox",
        );
    }
}

#[test]
fn read_only_mount_paths_expand_home_local_forms() {
    let home = agent_home_directory().unwrap();
    let mount = tempfile::TempDir::new_in(&home).unwrap();
    let relative = mount
        .path()
        .strip_prefix(&home)
        .expect("tempdir under $HOME");
    let (_temporary, repository) = test_repository();
    let store = MutatorSettingsStore::open(&repository).unwrap();
    let expected = fs::canonicalize(mount.path()).unwrap();
    let name = expected
        .file_name()
        .expect("tempdir name")
        .to_string_lossy()
        .into_owned();

    let from_tilde = validate_agent_read_only_mount(
        OsStr::new(&format!("~/{}", relative.display())),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap();
    assert_eq!(from_tilde, expected);

    let from_trailing = validate_agent_read_only_mount(
        OsStr::new(&format!("~/{}/", relative.display())),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap();
    assert_eq!(from_trailing, expected);

    let from_dot = validate_agent_read_only_mount(
        OsStr::new(&format!("~/./{}", relative.display())),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap();
    assert_eq!(from_dot, expected);

    let from_relative = validate_agent_read_only_mount(
        relative.as_os_str(),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap();
    assert_eq!(from_relative, expected);

    let with_parent_dir = validate_agent_read_only_mount(
        OsStr::new(&format!("~/{}/../{name}", relative.display())),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap_err();
    assert!(
        format!("{with_parent_dir:#}").contains("without .. in it"),
        "{with_parent_dir:#}"
    );

    let other_home = validate_agent_read_only_mount(
        OsStr::new("~someone/else"),
        &store.canonical_root,
        &store.common_git_directory,
    )
    .unwrap_err();
    assert!(format!("{other_home:#}").contains("another home directory"));

    let saved = store
        .add_read_only_mount(format!("~/{}", relative.display()))
        .unwrap();
    assert_eq!(saved, vec![expected]);
}

#[test]
fn settings_read_only_directories_bind_by_descriptor_and_refuse_links_with_startup_reason() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository, workspace) = create_workspace(1227);
    let home = fs::canonicalize(agent_home_directory().unwrap()).unwrap();
    let data = tempfile::tempdir_in(&home).unwrap();
    let data_root = fs::canonicalize(data.path()).unwrap();
    let shared = data_root.join("specs");
    let elsewhere = data_root.join("elsewhere");
    fs::create_dir_all(&shared).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();

    let settings = MutatorSettingsStore::open(&repository).unwrap();
    settings.add_read_only_mount(&shared).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1227).unwrap();
    let command = agent_true_cmd(&workspace, 1227, &broker);

    let descriptor_binds =
        assert_held_binds_are_checked(&command, &[shared.as_path()], &["/usr/bin/true"]);
    assert!(
        descriptor_binds
            .iter()
            .any(|(flag, destination, _)| flag == "--ro-bind-fd" && destination == &shared),
        "Settings read-only directory must bind with --ro-bind-fd: {descriptor_binds:?}"
    );
    let arguments = command.prepared_arguments();
    let has_by_name_bind = arguments.windows(3).any(|window| {
        window[0] == "--ro-bind"
            && Path::new(&window[1]) == shared
            && Path::new(&window[2]) == shared
    });
    assert!(
        !has_by_name_bind,
        "Settings read-only directory must not bind by name"
    );

    // Replace the configured folder with a link: starting the agent refuses
    // with ReadOnlyDirectory and a detail sentence naming the stored folder.
    fs::remove_dir(&shared).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &shared).unwrap();
    let error = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            1227,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(&shared.display().to_string()),
        "{error:#}"
    );
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::ReadOnlyDirectory)
    );
    let (reason, detail) =
        crate::ChatStartupRefusalReason::of(&error).expect("ReadOnlyDirectory startup refusal");
    assert_eq!(reason, crate::ChatStartupRefusalReason::ReadOnlyDirectory);
    let detail = detail.expect("startup refusal detail naming folder");
    assert!(detail.contains(&shared.display().to_string()), "{detail}");
    assert!(
        detail.contains("leads somewhere else through a link"),
        "{detail}"
    );
}

/// Bubblewrap refuses a command line of more than 9000 arguments, however it
/// is passed. Binding every chat-store file on its own spent three per file,
/// and a store of 2976 transcripts, activity journals and archive markers took
/// every agent launch on the host past that limit before its provider started.
/// One view keeps the command the same length whatever the store holds.
#[test]
fn an_agent_sandbox_starts_whatever_the_number_of_chats() {
    let (_temporary, _repository, workspace) = create_workspace(63);
    let shared = shared_state(&workspace);
    let store = create_or_verify_real_subdirectory(
        &shared,
        Path::new(CHAT_STORE_DIRECTORY_NAME),
        "shared Mutator chat-history store",
    )
    .unwrap();
    let transcript = store.join(format!("abcdef0123456789abcdef0123456789{CHAT_LOG_SUFFIX}"));
    write_file(&transcript, "{}\n");

    let broker = ChatBuildBroker::start(&workspace, 63).unwrap();
    let argument_count = || agent_true_cmd(&workspace, 63, &broker).get_args().count();
    let with_one_chat = argument_count();
    // Three arguments a file would put these alone at 9300.
    for index in 0..3_100_u32 {
        write_file(
            store.join(format!("{index:032x}{CHAT_ARCHIVED_SUFFIX}")),
            b"",
        );
    }
    assert_eq!(
        argument_count(),
        with_one_chat,
        "the agent sandbox command must not grow with the chat store"
    );
    drop(broker);

    assert_sandbox_test(
        &workspace,
        "-r",
        &transcript,
        true,
        "an agent must start, and read transcripts, whatever the store holds",
    );
    let last_marker = store.join(format!("{:032x}{CHAT_ARCHIVED_SUFFIX}", 3_099_u32));
    assert_sandbox_test(
        &workspace,
        "-e",
        &last_marker,
        true,
        "every archive marker must reach the agent",
    );
    // The view is reachable only where the store would be; its own path lies
    // in the shared state tree every sandbox masks.
    let view = shared.join(AGENT_CHAT_VIEW_DIRECTORY_NAME);
    assert!(view.is_dir());
    assert_sandbox_test(
        &workspace,
        "-e",
        &view,
        false,
        "the view must not be reachable by its own path",
    );
    let host_socket = store.join("i-63-review-must-not-control.sock");
    let _host_listener = std::os::unix::net::UnixListener::bind(&host_socket).unwrap();
    assert_sandbox_test(
        &workspace,
        "-e",
        &host_socket,
        false,
        "a control socket must stay out of the one mount that now carries the store",
    );
}

/// Merge-manager records are mounted as their real directory only when no socket sits among them.
/// Older managers listened there, and a read-only mount would still allow a sandboxed chat to
/// connect to the socket.
#[test]
fn merge_manager_records_are_offered_only_without_a_socket_among_them() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let records = shared.join(MERGE_MANAGER_DIRECTORY_NAME);
    assert_eq!(agent_merge_manager_directory(shared).unwrap(), None);

    fs::create_dir_all(records.join("validation")).unwrap();
    seeddesk_atomic_file::write(records.join("events.jsonl"), "{}\n").unwrap();
    assert_eq!(
        agent_merge_manager_directory(shared).unwrap(),
        Some(records.clone())
    );

    let older_socket = records.join("manager.sock");
    let listener = std::os::unix::net::UnixListener::bind(&older_socket).unwrap();
    assert_eq!(agent_merge_manager_directory(shared).unwrap(), None);
    // An older manager that crashed leaves its socket file behind.
    drop(listener);
    assert_eq!(agent_merge_manager_directory(shared).unwrap(), None);
    fs::remove_file(&older_socket).unwrap();

    let elsewhere = temporary.path().join("elsewhere");
    fs::rename(&records, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &records).unwrap();
    assert_eq!(
        agent_merge_manager_directory(shared).unwrap(),
        None,
        "a mount would follow the link to whatever it names"
    );
}

/// Only host-side build brokers and the merge manager append to check history; agents see it
/// read-only as it updates.
/// Brokered builds answer to no chat and are shown none of it.
#[test]
fn an_agent_reads_the_check_history_but_never_writes_it() {
    let (_temporary, _repository, workspace) = create_workspace(84);
    let history = shared_state(&workspace).join(seeddesk_workflow::check_history::DIRECTORY_NAME);
    let month = history.join("2026-09.jsonl");
    // The first sandbox to show the history creates its directory.
    assert_sandbox_test(&workspace, "-d", &history, true, "");
    write_file(&month, "{\"record\":\"run\"}\n");
    assert_sandbox_test(&workspace, "-s", &month, true, "");
    assert!(!run_sandboxed(
        &workspace,
        "/bin/sh",
        &["-c", &format!("echo forged >> '{}'", month.display())] // atomic-write: exempt a write the sandbox must refuse, checked after it exits
    ));
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[history.join("forged.jsonl").to_str().unwrap()]
    ));
    assert_eq!(
        fs::read_to_string(&month).unwrap(),
        "{\"record\":\"run\"}\n"
    );
    assert!(!history.join("forged.jsonl").exists());
    let build = build_helper_true_cmd(&workspace, 84, BuildSandboxResources::AUTHORITATIVE_GATE);
    assert!(
        !cmd_has_arg(&build, &history),
        "a brokered build must not be shown the check history"
    );
}

/// Only the Mutator and check supervisors write Release Gate runs; once created, agents read
/// records, output, and artifacts read-only.
/// Brokered builds answer to no chat and are shown none of it.
#[test]
fn an_agent_reads_the_release_gates_runs_but_never_writes_them() {
    let (_temporary, _repository, workspace) = create_workspace(84);
    let checks = shared_state(&workspace).join(crate::release_checks::HOME_DIRECTORY);
    // Nothing is created for a chat to see before a check ran.
    assert_sandbox_test(&workspace, "-e", &checks, false, "");
    let record = checks.join("runs/20261214T000000Z-all-tests-abcdef/run.json");
    write_file(&record, "{\"state\":\"failed\"}\n");
    assert_sandbox_test(&workspace, "-s", &record, true, "");
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[checks.join("runs/forged").to_str().unwrap()]
    ));
    assert!(!checks.join("runs/forged").exists());
    let build = build_helper_true_cmd(&workspace, 84, BuildSandboxResources::AUTHORITATIVE_GATE);
    assert!(
        !cmd_has_arg(&build, &checks),
        "a brokered build must not be shown the Release Gate's runs"
    );
}

/// Only the Mutator writes asset-repo builder state (`handed-over.json`, logs, outputs); agents see
/// the whole directory read-only so atomic renames remain visible live.
/// Brokered builds answer to no chat and are shown none of it.
#[test]
fn an_agent_reads_what_the_asset_repository_builder_keeps_but_never_writes_it() {
    let (_temporary, _repository, workspace) = create_workspace(84);
    let builds =
        shared_state(&workspace).join(crate::asset_repositories::builder::BUILDER_DIRECTORY_NAME);
    // The first sandbox to show the directory creates it, before any build.
    assert_sandbox_test(&workspace, "-d", &builds, true, "");
    let handed_over = builds.join("handed-over.json");
    let log = builds.join("logs/our-apps.log");
    let result = builds.join("outputs/our-apps/result.json");
    write_file(&handed_over, "{\"schema\":1}\n");
    write_file(&log, "Building our-apps\n");
    write_file(&result, "{}\n");
    for path in [&handed_over, &log, &result] {
        assert_sandbox_test(
            &workspace,
            "-s",
            path,
            true,
            "builder artifact is not readable",
        );
    }
    assert!(!run_sandboxed(
        &workspace,
        "/bin/sh",
        &["-c", &format!("echo forged >> '{}'", log.display())] // atomic-write: exempt a write the sandbox must refuse, checked after it exits
    ));
    for forged in [builds.join("forged.json"), builds.join("logs/forged.log")] {
        assert!(!run_sandboxed(
            &workspace,
            "/usr/bin/touch",
            &[forged.to_str().unwrap()]
        ));
        assert!(!forged.exists());
    }
    assert_eq!(fs::read_to_string(&log).unwrap(), "Building our-apps\n");
    let build = build_helper_true_cmd(&workspace, 84, BuildSandboxResources::AUTHORITATIVE_GATE);
    assert!(
        !cmd_has_arg(&build, &builds),
        "a brokered build must not be shown the builder's directory"
    );
}

#[test]
fn chat_and_build_sandboxes_share_only_the_named_compiler_store() {
    let (_temporary, repository, workspace) = create_workspace(84);
    let cache =
        seeddesk_core::sandbox::compiler_cache_directory(&workspace.common_git_directory).unwrap();
    let probe = cache.join("library-probe");
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/touch",
        &[probe.to_str().unwrap()]
    ));
    assert!(probe.is_file());
    assert_build_helper_can_remove(&workspace, 84, &probe);
    fs::remove_dir(&cache).unwrap();
    std::os::unix::fs::symlink(&repository, &cache).unwrap();
    assert!(
        seeddesk_core::sandbox::compiler_cache_directory(&workspace.common_git_directory).is_err()
    );
}

fn copy_dependency_record_client(workspace: &ChatWorkspace) -> PathBuf {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let client = workspace.path.join("dependency-record-client");
    fs::create_dir(&client).unwrap();
    for name in ["dependency_record_cache.py", "lock_context.py"] {
        fs::copy(scripts.join(name), client.join(name)).unwrap();
    }
    client
}

#[test]
fn chat_and_build_sandboxes_share_the_accounts_public_dependency_records() {
    let (_temporary, _repository, workspace) = create_workspace(84);
    let home = crate::workspace::agent_home_directory().unwrap();
    let cache = crate::workspace::dependency_record_cache_directory().unwrap();
    assert_eq!(
        cache,
        home.join(seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE)
    );
    let probe = tempfile::NamedTempFile::new_in(cache.join("v1")).unwrap();
    seeddesk_atomic_file::write(probe.path(), "shared public record").unwrap();
    let client = copy_dependency_record_client(&workspace);
    // The client a sandboxed check runs names, from the same home, the store
    // the host prepared, and finds it bound there, private and writable.
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &[
            "-I",
            "-B",
            "-c",
            "import os, stat, sys; from pathlib import Path; sys.path.insert(0, sys.argv[1]); import dependency_record_cache as c; store = c.directory_below(Path(sys.argv[2])); assert store == Path(sys.argv[3]).parent, store; assert stat.S_IMODE(os.stat(store.parent).st_mode) == 0o700; open(sys.argv[3], 'w').close()", // atomic-write: exempt a write-permission probe: truncating the host's record in place is what proves the sandbox may write the shared cache
            client.to_str().unwrap(),
            home.to_str().unwrap(),
            probe.path().to_str().unwrap(),
        ]
    ));
    assert_eq!(fs::metadata(probe.path()).unwrap().len(), 0);
    assert_build_helper_can_remove(&workspace, 84, probe.path());
}

/// A chat's sandbox reads the account's crate standing table but can neither
/// change it nor reach the rebuild lock and dump beside it: only processes
/// outside every sandbox rebuild the table every check judges crates by.
#[test]
fn chat_sandboxes_read_the_crate_standing_table_but_never_change_it() {
    use std::os::unix::fs::PermissionsExt;
    let (_temporary, _repository, workspace) = create_workspace(2043);
    let home = crate::workspace::agent_home_directory().unwrap();
    let table = crate::workspace::crate_standing_table_directory().unwrap();
    let folder = home.join(seeddesk_core::sandbox::CRATE_STANDING_RELATIVE);
    assert_eq!(table, folder.join("table"));
    for directory in [&folder, &table] {
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    seeddesk_atomic_file::write(table.join("table.json.gz"), "the published table").unwrap();
    seeddesk_atomic_file::write(folder.join("refresh.lock"), "").unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &[
            "-I",
            "-B",
            "-c",
            "import errno, os, sys; from pathlib import Path; table = Path(sys.argv[1]); assert (table / 'table.json.gz').read_text() == 'the published table'; assert not os.access(table, os.W_OK); assert not (table.parent / 'refresh.lock').exists(), 'the rebuild lock is visible'\ntry: os.mkdir(table / 'forged')\nexcept OSError as error: assert error.errno in (errno.EROFS, errno.EACCES), error\nelse: raise AssertionError('the table was writable')",
            table.to_str().unwrap(),
        ]
    ));
    assert!(!table.join("forged").exists());
    assert_eq!(
        fs::read_to_string(table.join("table.json.gz")).unwrap(),
        "the published table"
    );
}

#[test]
fn the_public_dependency_records_lie_below_the_home_never_in_a_logins_tmp() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let store = seeddesk_core::sandbox::dependency_record_cache_directory_in(home.path()).unwrap();
    assert_eq!(
        store,
        home.path()
            .join(seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE)
    );
    for directory in [store.clone(), store.join("v1")] {
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        seeddesk_core::sandbox::dependency_record_cache_directory_in(home.path()).unwrap(),
        store
    );
    // The account's own store lies below its NSS home, whatever HOME, TMPDIR
    // or XDG_CACHE_HOME name.
    let account =
        seeddesk_core::authentication::identity::by_uid(unsafe { libc::geteuid() }).unwrap();
    let path = seeddesk_core::sandbox::dependency_record_cache_path().unwrap();
    assert_eq!(
        path,
        account
            .home
            .join(seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE)
    );
    assert!(!path.starts_with("/tmp"));
    // Others may enter neither the store nor its version, nor may a link
    // stand in for either.
    for directory in [store.join("v1"), store.clone()] {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(seeddesk_core::sandbox::dependency_record_cache_directory_in(home.path()).is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::remove_dir(store.join("v1")).unwrap();
    fs::remove_dir(&store).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &store).unwrap();
    assert!(seeddesk_core::sandbox::dependency_record_cache_directory_in(home.path()).is_err());
    assert!(seeddesk_core::sandbox::dependency_record_cache_directory_in(Path::new("/")).is_err());
    assert!(
        seeddesk_core::sandbox::dependency_record_cache_directory_in(Path::new("relative"))
            .is_err()
    );
}

#[test]
fn every_dependency_record_client_names_the_store_alike() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for scripts in ["scripts", "root/scripts"] {
        let output = Command::new("/usr/bin/python3")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, sys.argv[1]); import dependency_record_cache as c; print(c.RELATIVE)",
            ])
            .arg(root.join(scripts))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{}\n", seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE),
            "{scripts}"
        );
    }
}

#[test]
fn every_crate_standing_client_names_the_table_alike() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for scripts in ["scripts", "root/scripts"] {
        let output = Command::new("/usr/bin/python3")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, sys.argv[1]); import crate_standing as c; print(c.PUBLISHED_RELATIVE)",
            ])
            .arg(root.join(scripts))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{}\n", seeddesk_core::sandbox::CRATE_STANDING_RELATIVE),
            "{scripts}"
        );
    }
    // SDScheduler binds the same table into every job, read-only.
    let scheduler = fs::read_to_string(root.join("sdscheduler/src/host.cpp")).unwrap();
    assert!(
        scheduler.contains(&format!(
            "home + \"/{}/table\"",
            seeddesk_core::sandbox::CRATE_STANDING_RELATIVE
        )),
        "sdscheduler/src/host.cpp names another crate standing table"
    );
}

#[test]
fn chat_and_build_sandboxes_share_the_accounts_build_cache() {
    let (_temporary, _repository, workspace) = create_workspace(85);
    let cache = crate::workspace::shared_build_cache_directory().unwrap();
    assert!(cache.ends_with(seeddesk_core::sandbox::SHARED_BUILD_CACHE_RELATIVE));
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&cache).unwrap().permissions())
            & 0o777,
        0o700
    );
    let probe = tempfile::NamedTempFile::new_in(&cache).unwrap();
    seeddesk_atomic_file::write(probe.path(), "shared crate archive").unwrap();
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &[
            "-I",
            "-c",
            "import sys; open(sys.argv[1], 'w').close()", // atomic-write: exempt a write-permission probe: truncating the host's entry in place is what proves the sandbox may write the shared store
            probe.path().to_str().unwrap(),
        ]
    ));
    assert_eq!(fs::metadata(probe.path()).unwrap().len(), 0);
    assert_build_helper_can_remove(&workspace, 85, probe.path());
}

#[test]
fn the_shared_build_cache_refuses_a_link_or_a_store_others_may_read() {
    let home = tempfile::tempdir().unwrap();
    let cache = seeddesk_core::sandbox::shared_build_cache_directory_in(home.path()).unwrap();
    assert_eq!(
        cache,
        home.path()
            .join(seeddesk_core::sandbox::SHARED_BUILD_CACHE_RELATIVE)
    );
    assert_eq!(
        seeddesk_core::sandbox::shared_build_cache_directory_in(home.path()).unwrap(),
        cache
    );
    fs::set_permissions(&cache, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(seeddesk_core::sandbox::shared_build_cache_directory_in(home.path()).is_err());
    fs::remove_dir(&cache).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &cache).unwrap();
    assert!(seeddesk_core::sandbox::shared_build_cache_directory_in(home.path()).is_err());
    assert!(seeddesk_core::sandbox::shared_build_cache_directory_in(Path::new("/")).is_err());
    assert!(
        seeddesk_core::sandbox::shared_build_cache_directory_in(Path::new("relative")).is_err()
    );
}

#[test]
fn merge_history_is_live_read_only_agent_evidence_and_absent_from_builds() {
    let (_temporary, _repository, workspace) = create_workspace(92);
    let history = shared_state(&workspace).join(seeddesk_workflow::merge_history::DIRECTORY_NAME);
    assert_sandbox_test(&workspace, "-d", &history, true, "");
    let record = history.join("attempts/example.json");
    write_file(&record, "{\"schema\":1}\n");
    assert_sandbox_test(&workspace, "-s", &record, true, "");
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/touch",
        &[history.join("forged.json").to_str().unwrap()]
    ));
    assert!(!run_sandboxed(
        &workspace,
        "/usr/bin/truncate",
        &["-s", "0", record.to_str().unwrap()]
    ));
    assert_eq!(fs::read_to_string(&record).unwrap(), "{\"schema\":1}\n");
    let build = build_helper_true_cmd(&workspace, 92, BuildSandboxResources::AUTHORITATIVE_GATE);
    assert!(!cmd_has_arg(&build, &history));
}

const MERGE_MANAGER_RECORDS_PROBE: &str = r#"
import json, os, pathlib, select, socket, sys
records, control_socket, ready, go, budget = sys.argv[1:6]

def read(name):
    try:
        with open(os.path.join(records, name), encoding="utf-8") as handle:
            return handle.read()
    except OSError as error:
        return f"errno {error.errno}"

def connect(path):
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        client.connect(path)
        return "connected"
    except OSError as error:
        return f"errno {error.errno}"
    finally:
        client.close()

result = {"events_at_start": read("events.jsonl")}
# `go` is a FIFO the host closes once it changed things: its end is the event.
waiting = os.open(go, os.O_RDONLY | os.O_NONBLOCK)
pathlib.Path(ready).touch()
if not select.select([waiting], [], [], float(budget))[0]:
    result["gave_up_waiting"] = True
os.close(waiting)
result["events"] = read("events.jsonl")
result["late_log"] = read("validation/late.log")
try:
    open(os.path.join(records, "written-by-agent"), "w").close()  # atomic-write: exempt a write-permission probe: opening for writing among the read-only records is what is tested
    result["write"] = "written"
except OSError as error:
    result["write"] = f"errno {error.errno}"
result["control_socket"] = connect(control_socket)
print(json.dumps(result))
"#;

/// Agents see live updates when the merge manager atomically renames its event log or adds
/// gate/repair logs, while still failing to write records or connect to the control socket (even
/// after a manager restart/rebind).
/// Brokered builds are shown none of it.
#[test]
fn an_agent_reads_the_merge_managers_current_records_but_never_its_socket() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let (_temporary, _repository, workspace) = create_workspace(83);
    let shared = shared_state(&workspace);
    let records = shared.join(MERGE_MANAGER_DIRECTORY_NAME);
    let validation = records.join("validation");
    fs::create_dir_all(&validation).unwrap();
    let events = records.join("events.jsonl");
    write_file(&events, "started\n");
    // Where the manager keeps its control socket: beside the records, in the
    // shared state tree every sandbox masks.
    let control = shared.join("merge-manager-control");
    fs::create_dir_all(&control).unwrap();
    let socket = control.join("manager.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let ready = workspace.path.join(".merge-manager-probe-ready");
    let go = workspace.path.join(".merge-manager-probe-go");
    make_fifo(&go);
    let budget = test_budget(Duration::from_secs(30));
    let arguments = [
        "-c".to_owned(),
        MERGE_MANAGER_RECORDS_PROBE.to_owned(),
        records.display().to_string(),
        socket.display().to_string(),
        ready.display().to_string(),
        go.display().to_string(),
        (2 * budget.as_secs()).to_string(),
    ];
    let broker = ChatBuildBroker::start(&workspace, 83).unwrap();
    let started = seeddesk_test_seal::hang_guard::now();
    let mut probe = loop {
        let _ = fs::remove_file(&ready);
        let mut child = ReapChildOnDrop(
            workspace
                .sandboxed_agent_command(
                    Path::new("/usr/bin/python3"),
                    &arguments,
                    83,
                    AgentModel::CodexSol,
                    broker.access(),
                    None,
                )
                .unwrap()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let appeared = seeddesk_wait::Changes::of(&workspace.path).unwrap();
        let exit = seeddesk_wait::Process::of_child(&child.0).unwrap();
        let exited = loop {
            if ready.exists() {
                break None;
            }
            if let Some(status) = child.0.try_wait().unwrap() {
                break Some(status);
            }
            assert!(
                seeddesk_test_seal::hang_guard::since(started) < budget,
                "the agent sandbox never started its probe"
            );
            seeddesk_wait::first_ready(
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
                &|| budget.checked_sub(seeddesk_test_seal::hang_guard::since(started)),
            )
            .unwrap();
            appeared.forget().unwrap();
        };
        let Some(status) = exited else {
            break child;
        };
        // Namespace creation is a bounded kernel resource the loaded suite
        // can exhaust for a moment; a launch it starves exits before its
        // command runs, so launch again until the budget says otherwise.
        let mut stderr = String::new();
        let _ = child.0.stderr.take().unwrap().read_to_string(&mut stderr);
        assert!(
            seeddesk_test_seal::hang_guard::since(started) < budget,
            "the agent sandbox exited before its probe was ready ({status}): {stderr}"
        );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the kernel refusing a namespace while many sandboxes start
        // announces nothing a retry could wait for
        thread::sleep(Duration::from_millis(100));
    };

    let replacement = records.join("events.tmp");
    seeddesk_atomic_file::write(&replacement, "started\nvalidated\n").unwrap();
    fs::rename(&replacement, &events).unwrap();
    seeddesk_atomic_file::write(validation.join("late.log"), "gate output\n").unwrap();
    drop(listener);
    fs::remove_file(&socket).unwrap();
    let _restarted = UnixListener::bind(&socket).unwrap();
    drop(fs::OpenOptions::new().write(true).open(&go).unwrap());

    let deadline = seeddesk_test_seal::hang_guard::deadline(budget);
    let status = seeddesk_wait::child_exit(&mut probe.0, &|| {
        seeddesk_test_seal::hang_guard::remaining(deadline)
    })
    .unwrap()
    .expect("the agent probe did not finish");
    let mut stdout = String::new();
    probe
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    probe
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "probe failed ({status}): {stderr}");
    let result: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(result.get("gave_up_waiting"), None, "{result}");
    assert_eq!(result["events_at_start"], "started\n", "{result}");
    assert_eq!(
        result["events"], "started\nvalidated\n",
        "a chat must read the event log the manager holds now, not the one it replaced"
    );
    assert_eq!(
        result["late_log"], "gate output\n",
        "a gate log created after the sandbox started must be readable"
    );
    assert_eq!(
        result["write"],
        format!("errno {}", libc::EROFS),
        "the records are read-only"
    );
    assert!(!records.join("written-by-agent").exists());
    assert_eq!(
        result["control_socket"],
        format!("errno {}", libc::ENOENT),
        "the control socket, even one bound after the sandbox started, is out of reach"
    );
    drop(probe);
    drop(broker);

    let build_sees_records = run_sandbox_exit_probe(false, "the build sandbox", || {
        Ok(workspace
            .sandboxed_build_helper_command(
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!(
                        "test -e \"$1\" && exit {SANDBOX_PROBE_TRUE_EXIT}; exit {SANDBOX_PROBE_FALSE_EXIT}"
                    ),
                    "probe".to_owned(),
                    events.display().to_string(),
                ],
                83,
            )?
            .stdin(Stdio::null())
            .output()?)
    });
    assert!(
        !build_sees_records,
        "a brokered build validates the worktree and is shown none of the records"
    );

    // A manager older than the separate control directory listens among its
    // records. While a socket is there, the records stay hidden rather than
    // arrive with it.
    let _older_manager = UnixListener::bind(records.join("manager.sock")).unwrap();
    assert_sandbox_test(
        &workspace,
        "-e",
        &events,
        false,
        "records beside an older manager's socket must stay hidden",
    );
}

#[test]
fn every_chat_and_diagnostic_sandbox_refuses_account_runtime_writes_and_reads_performance() {
    let (_temporary, _repository, workspace) = create_workspace(93);
    let home = tempfile::tempdir().unwrap();
    let layout = seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        home.path(),
    );
    seeddesk_core::runtime_installation::prepare_storage(&layout).unwrap();
    fs::create_dir(layout.runtime_directory()).unwrap();
    fs::set_permissions(
        layout.runtime_directory(),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let bus = layout.runtime_directory().join("legacy-bus");
    let listener = seeddesk_core::socket_end::EndOnDrop::new(UnixListener::bind(&bus).unwrap());
    write_file(
        layout
            .private_root()
            .join("root-helpers/spawner/fixture/seeddesk-spawner"),
        b"trusted helper",
    );
    write_file(
        layout
            .private_root()
            .join("root-helpers/spawner/rustup/toolchains/fixture/bin/rustc"),
        b"trusted compiler",
    );
    let performance = layout
        .resolve(seeddesk_core::locations::PERFORMANCE_DIRECTORY)
        .join("fixture.json");
    write_file(&performance, b"readable performance");
    crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
        .with(|value| *value.borrow_mut() = Some(layout.clone()));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
                .with(|value| *value.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let broker = ChatBuildBroker::start(&workspace, 93).unwrap();
    let script = "import errno, pathlib, sys; root=pathlib.Path(sys.argv[1]); perf=pathlib.Path(sys.argv[2]); runtime=pathlib.Path(sys.argv[3]); assert perf.read_bytes()==b'readable performance'; assert not (runtime/'legacy-bus').exists(); paths=[root/'injected',perf,root/'root-helpers/spawner/fixture/seeddesk-spawner',root/'root-helpers/spawner/rustup/toolchains/fixture/bin/rustc',runtime/'injected'];
for path in paths:
 try: path.parent.mkdir(parents=True,exist_ok=True); path.write_bytes(b'injected') # atomic-write: exempt negative security probe must attempt an in-place write and assert its refusal
 except OSError as e: assert e.errno==errno.EROFS, (path,e)
 else: raise AssertionError(path)
";
    let arguments = vec![
        "-c".to_owned(),
        script.to_owned(),
        layout.private_root().display().to_string(),
        performance.display().to_string(),
        layout.runtime_directory().display().to_string(),
        "--cache".to_owned(),
        workspace.path.join("fresh-cache").display().to_string(),
    ];
    let backends = offered_backend_representatives();
    for &model in &backends {
        let output = workspace
            .sandboxed_agent_command(
                Path::new("/usr/bin/python3"),
                &arguments,
                93,
                model,
                broker.access(),
                None,
            )
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let output = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/python3"),
                &arguments,
                93,
                resources,
                None,
                None,
            )
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{resources:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(fs::read(&performance).unwrap(), b"readable performance");
    assert!(!layout.private_root().join("injected").exists());
    assert!(bus.exists());
    let _connected = seeddesk_core::socket_end::EndOnDrop::new(UnixStream::connect(&bus).unwrap());
    let _accepted = seeddesk_core::socket_end::EndOnDrop::new(listener.accept().unwrap().0);
    assert!(!layout
        .private_root()
        .join("socket-directory-v1.json")
        .exists());
    assert!(seeddesk_core::runtime_installation::prepare_socket_directory(&layout).is_err());
    drop(listener);
    fs::remove_file(&bus).unwrap();

    let assert_refused = |case: &str, reason: &str| {
        for &model in &backends {
            let error = workspace
                .sandboxed_agent_command(
                    Path::new("/bin/true"),
                    &[],
                    93,
                    model,
                    broker.access(),
                    None,
                )
                .unwrap_err();
            assert!(
                format!("{error:#}").contains(reason),
                "{case}: {:?}: {error:#}",
                model.backend()
            );
        }
        for resources in ALL_BUILD_SANDBOX_RESOURCES {
            let error = workspace
                .sandboxed_build_helper_command_inner(
                    Path::new("/bin/true"),
                    &[],
                    93,
                    resources,
                    None,
                    None,
                )
                .unwrap_err();
            assert!(
                format!("{error:#}").contains(reason),
                "{case}: {resources:?}: {error:#}"
            );
        }
    };
    for mode in [0o770, 0o702] {
        fs::set_permissions(layout.runtime_directory(), fs::Permissions::from_mode(mode)).unwrap();
        assert_refused(&format!("runtime mode {mode:o}"), "no group/other writer");
    }
    fs::set_permissions(
        layout.runtime_directory(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::remove_dir(layout.runtime_directory()).unwrap();
    std::os::unix::fs::symlink(home.path(), layout.runtime_directory()).unwrap();
    assert_refused("runtime symlink", "open directory without symlinks");
    fs::remove_file(layout.runtime_directory()).unwrap();
    seeddesk_atomic_file::write(layout.runtime_directory(), b"ordinary file").unwrap();
    assert_refused("runtime ordinary file", "open directory without symlinks");
    fs::remove_file(layout.runtime_directory()).unwrap();
    fs::create_dir(layout.runtime_directory()).unwrap();
    for mode in [0o750, 0o770, 0o702] {
        fs::set_permissions(
            layout.xdg_runtime_directory(),
            fs::Permissions::from_mode(mode),
        )
        .unwrap();
        assert_refused(
            &format!("XDG parent mode {mode:o}"),
            "private account-owned directory",
        );
    }
    fs::set_permissions(
        layout.xdg_runtime_directory(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::remove_dir(layout.runtime_directory()).unwrap();
    fs::remove_dir(layout.xdg_runtime_directory()).unwrap();
    std::os::unix::fs::symlink(home.path(), layout.xdg_runtime_directory()).unwrap();
    assert_refused("XDG parent symlink", "open directory without symlinks");
    fs::remove_file(layout.xdg_runtime_directory()).unwrap();
    let foreign =
        seeddesk_core::locations::RuntimeLocations::test_account(layout.uid() + 1, home.path());
    crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
        .with(|value| *value.borrow_mut() = Some(foreign));
    assert_refused("another account's runtime", "UIDs must match its owner");
}

#[test]
fn broker_capture_mounts_preserve_exact_sources_and_hide_other_authority() {
    let (_temporary, _repository, workspace) = create_workspace(95);
    let shared = shared_state(&workspace);
    let private = shared.join("scheduler-authority");
    let capsule = private.join("diagnostic-captures/owned/capsule/source");
    let other = private.join("diagnostic-captures/other/secret");
    let credential = private.join("commands/secret");
    let outputs = private.join("consumer-outputs/owned");
    for path in [
        &capsule,
        &capsule.join(".artifacts"),
        &capsule.join("target"),
        &outputs,
        other.parent().unwrap(),
        credential.parent().unwrap(),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    seeddesk_atomic_file::write(capsule.join("source.txt"), b"frozen source").unwrap();
    seeddesk_atomic_file::write(&other, b"other capture").unwrap();
    seeddesk_atomic_file::write(&credential, b"private credential").unwrap();
    let mounts = [
        BrokerMount::directory(&capsule, &capsule, false).unwrap(),
        BrokerMount::directory(&outputs, &capsule.join(".artifacts"), true).unwrap(),
    ];
    // descriptor-path: in-process the embedded payload inspects only its own
    // descriptor table to prove broker directory capabilities did not leak.
    let code = r#"
import errno,os,pathlib,sys
root,other,credential=map(pathlib.Path,sys.argv[1:])
assert (root/'source.txt').read_bytes()==b'frozen source'
try: (root/'source.txt').open('wb')  # atomic-write: exempt negative write probe; the read-only mount must refuse this truncation
except OSError as error: assert error.errno==errno.EROFS
else: raise AssertionError('captured source is writable')
assert not other.exists() and not credential.exists()
private_inodes={(node.stat().st_dev,node.stat().st_ino) for node in (root,root/'.artifacts')}
for descriptor in os.listdir('/proc/self/fd'):  # descriptor-path: in-process the payload checks its own table
    try: found=os.fstat(int(descriptor))
    except OSError: continue
    assert (found.st_dev,found.st_ino) not in private_inodes, 'a mount directory capability reached the payload: '+os.readlink('/proc/self/fd/'+descriptor)  # descriptor-path: in-process inspect only this payload's own descriptors
stage=root/'.artifacts/result.new'; stage.write_bytes(b'consumer result'); stage.replace(root/'.artifacts/result')
"#;
    let command = workspace
        .sandboxed_build_helper_with_inputs(
            Path::new("/usr/bin/python3"),
            &[
                "-c".to_owned(),
                code.to_owned(),
                capsule.display().to_string(),
                other.display().to_string(),
                credential.display().to_string(),
            ],
            95,
            BuildSandboxResources::FOCUSED_COMMAND,
            BuildSandboxBindings {
                broker_mounts: Some(&mounts),
                ..Default::default()
            },
        )
        .unwrap();
    let prepared = command.prepared_arguments();
    let arguments = prepared
        .iter()
        .map(std::ffi::OsString::as_os_str)
        .collect::<Vec<_>>();
    let hidden = arguments
        .windows(2)
        .position(|parts| parts == [std::ffi::OsStr::new("--tmpfs"), shared.as_os_str()])
        .unwrap();
    let restored = arguments
        .windows(3)
        .position(|parts| parts[0] == "--ro-bind-fd" && parts[2] == capsule.as_os_str())
        .unwrap();
    assert!(hidden < restored);
    let mut command = command;
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(outputs.join("result")).unwrap(),
        b"consumer result"
    );
    assert_eq!(
        fs::read(capsule.join("source.txt")).unwrap(),
        b"frozen source"
    );
}

#[test]
fn broker_mount_rejects_source_replacement_before_spawn() {
    let (_temporary, _repository, workspace) = create_workspace(96);
    let source = workspace.path.join("pinned-source");
    fs::create_dir(&source).unwrap();
    let mounts = [BrokerMount::directory(&source, &source, false).unwrap()];
    let mut command = workspace
        .sandboxed_build_helper_with_inputs(
            Path::new("/usr/bin/true"),
            &[],
            96,
            BuildSandboxResources::FOCUSED_COMMAND,
            BuildSandboxBindings {
                broker_mounts: Some(&mounts),
                ..Default::default()
            },
        )
        .unwrap();
    fs::rename(&source, source.with_extension("retained-original")).unwrap();
    fs::create_dir(&source).unwrap();
    assert!(command
        .output()
        .unwrap_err()
        .to_string()
        .contains("pinned mount source was replaced"));
}

#[test]
fn capture_and_planner_sources_and_git_aliases_are_read_only() {
    seeddesk_test_seal::seal_test!();
    let fixture = crate::app_worktrees_tests::AssetRepositoryFixture::new();
    let asset = fixture.add("capture-fixture", &[("source.txt", "asset bytes\n")]);
    let (_temporary, repository) = test_repository();
    let mut workspace = opened_workspace_chat(&repository, 97);
    let request = workspace.app_worktree_request(&asset).unwrap();
    let opened = workspace
        .materialize_app_worktree(&fixture.locations, &asset, &request)
        .unwrap();
    workspace.app_worktrees.push(opened.clone());
    let parent =
        shared_state(&workspace).join("scheduler-authority/diagnostic-captures/readonly-fixture");
    fs::create_dir_all(&parent).unwrap();
    let mounts = [BrokerMount::directory(&parent, &parent, true).unwrap()];
    let mut aliases = vec![
        workspace.path.clone(),
        opened.path.clone(),
        workspace.private_git_directory.clone(),
        workspace.common_git_directory.join("objects"),
    ];
    for prefix in ["refs/heads", "logs/refs/heads"] {
        aliases.push(
            workspace
                .common_git_directory
                .join(prefix)
                .join(&workspace.branch)
                .parent()
                .unwrap()
                .to_owned(),
        );
    }
    let code = r#"
import errno,os,pathlib,subprocess,sys
output=pathlib.Path(sys.argv[1])
for name in sys.argv[2:]:
    directory=pathlib.Path(name)
    assert directory.is_dir(), name
    try: descriptor=os.open(directory/'capture-refusal',os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)  # atomic-write: exempt negative write probe; the read-only source/Git mount must refuse creation
    except OSError as error: assert error.errno==errno.EROFS,(name,error)
    else:
        os.close(descriptor)
        raise AssertionError('source/Git alias is writable: '+name)
for name in sys.argv[2:4]:
    subprocess.run(['git','-C',name,'rev-parse','HEAD^{commit}'],check=True,stdout=subprocess.DEVNULL)
stage=output/'result.new';stage.write_bytes(b'capture output');stage.replace(output/'result')
"#;
    let arguments = std::iter::once("-c".to_owned())
        .chain(std::iter::once(code.to_owned()))
        .chain(std::iter::once(parent.display().to_string()))
        .chain(aliases.iter().map(|path| path.display().to_string()))
        .collect::<Vec<_>>();
    let mut command = workspace
        .sandboxed_build_helper_with_inputs(
            Path::new("/usr/bin/python3"),
            &arguments,
            97,
            BuildSandboxResources::FOCUSED_COMMAND,
            BuildSandboxBindings {
                read_only_source: true,
                broker_mounts: Some(&mounts),
                ..Default::default()
            },
        )
        .unwrap();
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(parent.join("result")).unwrap(), b"capture output");
}

#[test]
fn pinned_planner_cache_preserves_existing_vm_and_focused_access_modes() {
    let (_temporary, _repository, workspace) = create_workspace(98);
    let source = workspace.canonical_root.join("tests/vm/cache");
    // Shown at canonical's own path, inside the sandbox's mask of canonical.
    let destination = workspace.canonical_root.join("tests/vm/cache");
    for (resources, option) in [
        (BuildSandboxResources::FOCUSED_COMMAND, "--ro-bind-fd"),
        (BuildSandboxResources::AUTHORITATIVE_GATE, "--bind-fd"),
        (BuildSandboxResources::VM_DIAGNOSTIC, "--bind-fd"),
    ] {
        let command = workspace
            .sandboxed_build_helper_with_inputs(
                Path::new("/usr/bin/true"),
                &[],
                98,
                resources,
                BuildSandboxBindings::default(),
            )
            .unwrap();
        let named = fs::metadata(&source).unwrap();
        assert_eq!(
            command
                .directory_mount_binding(&source, &destination)
                .unwrap(),
            Some((named.dev(), named.ino()))
        );
        let arguments = command.prepared_arguments();
        let mode = arguments
            .windows(3)
            .rev()
            .find(|parts| {
                parts[2] == destination.as_os_str()
                    && (parts[0] == "--bind-fd" || parts[0] == "--ro-bind-fd")
            })
            .unwrap();
        assert_eq!(mode[0], option);
    }
}

#[test]
fn dependency_approvals_are_hidden_from_chat_and_build_sandboxes() {
    let (_temporary, _repository, workspace) = create_workspace(85);
    let directory = seeddesk_core::sandbox::dependency_approvals_path_in(
        &crate::workspace::agent_home_directory().unwrap(),
    );
    let approvals = directory.join("young-release-approvals.csv");
    let probe = r#"
import pathlib, sys
path = pathlib.Path(sys.argv[1])
assert not path.exists(), f'dependency approvals file leaked into sandbox: {path}'
assert not path.parent.exists(), f'dependency approvals directory leaked into sandbox: {path.parent}'
"#;
    let arguments = ["-I", "-B", "-c", probe, approvals.to_str().unwrap()];
    assert!(run_sandboxed_until_success(
        &workspace,
        "/usr/bin/python3",
        &arguments
    ));
    let mut build = workspace
        .sandboxed_build_helper_command(
            Path::new("/usr/bin/python3"),
            &arguments
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>(),
            85,
        )
        .unwrap();
    let build_args: Vec<String> = build
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        !build_args
            .iter()
            .any(|arg| arg == &directory.to_string_lossy()),
        "build helper sandbox must not bind dependency approvals directory"
    );
    assert!(build.status().unwrap().success());
}

#[test]
fn gemini_provider_state_is_masked_in_brokered_builds() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let xdg = temporary.path().join("xdg");
    let custom_gemini = temporary.path().join("custom-gemini");
    let custom_app_data = temporary.path().join("custom-agy-data");
    for directory in [
        home.join(".gemini"),
        home.join(".config/antigravity"),
        xdg.join("antigravity"),
        custom_gemini.clone(),
        custom_app_data.clone(),
    ] {
        fs::create_dir_all(&directory).unwrap();
    }
    let environment = std::collections::BTreeMap::from([
        (OsString::from("HOME"), home.as_os_str().to_owned()),
        (
            OsString::from("XDG_CONFIG_HOME"),
            xdg.as_os_str().to_owned(),
        ),
        (
            OsString::from("ANTIGRAVITY_GEMINI_DIR"),
            custom_gemini.as_os_str().to_owned(),
        ),
        (
            OsString::from("ANTIGRAVITY_APP_DATA_DIR"),
            custom_app_data.as_os_str().to_owned(),
        ),
    ]);
    let masks = crate::gate::provider_state_masks_from_environment(&environment).unwrap();
    for expected in [
        home.join(".gemini"),
        home.join(".config/antigravity"),
        xdg.join("antigravity"),
        custom_gemini,
        custom_app_data,
    ] {
        let resolved = fs::canonicalize(&expected).unwrap();
        assert!(
            masks.iter().any(|mask| {
                mask.path == resolved && mask.kind == crate::gate::ProviderStateKind::Directory
            }),
            "missing Gemini directory mask for {}",
            resolved.display()
        );
    }
}

#[test]
fn ordinary_chat_sandbox_hides_external_asset_repository_clones_and_masks_external_builds() {
    seeddesk_test_seal::seal_test!();
    let fixture = crate::app_worktrees_tests::AssetRepositoryFixture::new();
    let co_dev = fixture.add("co-dev-sample", &[("README.md", "trusted co-dev bytes\n")]);
    let external = fixture.add_external(
        "external-sample",
        &[("README.md", "untrusted external repo bytes\n")],
    );

    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 99);

    let builds =
        shared_state(&workspace).join(crate::asset_repositories::builder::BUILDER_DIRECTORY_NAME);
    let co_dev_log = builds.join("logs/co-dev-sample.log");
    let external_target_file = builds.join("external-builds/external-sample/targets/secret.txt");
    let external_cargo_file =
        builds.join("external-builds/external-sample/cargo-homes/credentials.toml");
    write_file(&co_dev_log, "co-dev build ok\n");
    write_file(&external_target_file, "untrusted target artifact\n");
    write_file(&external_cargo_file, "untrusted cargo home\n");
    // An external repository's build log and output, where the builder
    // writes them: below the masked `external-builds`, never in `logs/` or
    // `outputs/`, which ordinary chats read.
    let builder_paths =
        crate::asset_repositories::builder::BuilderPaths::of(&workspace.common_git_directory);
    let external_name =
        seeddesk_asset_repositories::RepositoryName::parse("external-sample").unwrap();
    let external_log = builder_paths.log(
        &external_name,
        seeddesk_asset_repositories::RepositoryTrust::External,
    );
    let external_result = builder_paths
        .output(
            &external_name,
            seeddesk_asset_repositories::RepositoryTrust::External,
        )
        .join("result.json");
    for written in [&external_log, &external_result] {
        assert!(
            written.starts_with(builds.join("external-builds")),
            "{}",
            written.display()
        );
        write_file(written, "what the external build printed\n");
    }

    let broker = ChatBuildBroker::start(&workspace, 99).unwrap();
    let command = agent_true_cmd(&workspace, 99, &broker);
    assert!(
        cmd_has_bind(&command, "--ro-bind", &co_dev.clone),
        "CoDev clone must be mounted read-only in ordinary chat sandbox"
    );
    assert!(
        !cmd_has_arg(&command, &external.clone),
        "External clone must never appear in ordinary chat sandbox mounts"
    );
    assert!(
        !cmd_has_bind(&command, "--ro-bind", fixture.locations.store())
            && !cmd_has_bind(&command, "--bind", fixture.locations.store()),
        "whole app-repositories store directory must never be mounted in ordinary chat sandbox"
    );
    let external_builds_dir = builds.join("external-builds");
    assert!(
        cmd_has_tmpfs(&command, &external_builds_dir),
        "app-repository-builds/external-builds must be masked with --tmpfs"
    );
    drop(broker);

    let probe = r#"
import errno, os, pathlib, sys
co_dev_readme, external_clone, external_readme, store_dir, co_dev_log, external_builds, ext_target, ext_cargo, ext_log, ext_result = map(pathlib.Path, sys.argv[1:11])

# CoDev clone is readable and strictly read-only.
assert co_dev_readme.read_text() == "trusted co-dev bytes\n"
try:
    fd = os.open(co_dev_readme.parent / "mutated.txt", os.O_WRONLY | os.O_CREAT, 0o600)
    os.close(fd)
    raise AssertionError("CoDev clone must be read-only")
except OSError as err:
    assert err.errno in (errno.EROFS, errno.EACCES), err

# External clone is completely invisible/absent inside the ordinary chat sandbox.
assert not external_clone.exists(), f"external clone visible: {external_clone}"
assert not external_readme.exists(), f"external file visible: {external_readme}"
assert not any(p.name == external_clone.name for p in store_dir.iterdir()), "external clone listed in store"

# CoDev build logs remain readable while app-repository-builds/external-builds/ is masked empty and read-only.
assert co_dev_log.read_text() == "co-dev build ok\n"
assert external_builds.is_dir()
assert list(external_builds.iterdir()) == [], f"external-builds not masked: {list(external_builds.iterdir())}"
assert not ext_target.exists(), f"external target visible: {ext_target}"
assert not ext_cargo.exists(), f"external cargo home visible: {ext_cargo}"
assert not ext_log.exists(), f"external build log visible: {ext_log}"
assert not ext_result.exists(), f"external build output visible: {ext_result}"
try:
    fd = os.open(external_builds / "forged.txt", os.O_WRONLY | os.O_CREAT, 0o600)
    os.close(fd)
    raise AssertionError("masked external-builds must be read-only")
except OSError as err:
    assert err.errno in (errno.EROFS, errno.EACCES), err
"#;

    let co_dev_readme = co_dev.clone.join("README.md");
    let external_readme = external.clone.join("README.md");
    assert!(
        run_sandboxed_until_success(
            &workspace,
            "/usr/bin/python3",
            &[
                "-I",
                "-B",
                "-c",
                probe,
                co_dev_readme.to_str().unwrap(),
                external.clone.to_str().unwrap(),
                external_readme.to_str().unwrap(),
                fixture.locations.store().to_str().unwrap(),
                co_dev_log.to_str().unwrap(),
                external_builds_dir.to_str().unwrap(),
                external_target_file.to_str().unwrap(),
                external_cargo_file.to_str().unwrap(),
                external_log.to_str().unwrap(),
                external_result.to_str().unwrap(),
            ],
        ),
        "ordinary chat sandbox failed external asset repository or external-builds isolation probe"
    );

    // 3. Fail-closed: if external-builds is replaced with a symlink, the ordinary
    //    chat sandbox omits app-repository-builds altogether instead of following it.
    let outside = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(outside.path().join("leaked.txt"), "secret\n").unwrap();
    fs::remove_dir_all(&external_builds_dir).unwrap();
    std::os::unix::fs::symlink(outside.path(), &external_builds_dir).unwrap();
    assert!(
        !run_sandboxed(
            &workspace,
            "/usr/bin/test",
            &[
                "-e",
                external_builds_dir.join("leaked.txt").to_str().unwrap()
            ],
        ),
        "symlinked external-builds must never leak into ordinary chat sandbox"
    );
}

fn provider_file_bytes(command: &crate::gate::SandboxCommand, path: &str) -> Vec<u8> {
    let arguments = command.prepared_arguments();
    let named = arguments
        .windows(3)
        .filter(|parts| parts[0] == "--ro-bind-data" && parts[2] == path)
        .map(|parts| parts[1].clone())
        .collect::<Vec<_>>();
    assert_eq!(named.len(), 1, "{path} in {arguments:?}");
    let (options, _) = bubblewrap_options_and_payload(command);
    assert!(
        options.iter().any(|part| part == path),
        "{path} is a Bubblewrap option, not the program's"
    );
    let bound = command.inherited();
    let (descriptor, _) = bound
        .iter()
        .find(|(_, slot)| seeddesk_core::spawner::ChildValue::number(*slot).render() == named[0])
        .unwrap();
    let mut file = fs::File::from(descriptor.try_clone_to_owned().unwrap());
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    std::io::Seek::rewind(&mut file).unwrap();
    bytes
}

/// An agent's instructions and its bridge's credentials reach both kinds of
/// agent sandbox as files, whose bytes no argument repeats.
#[test]
fn provider_files_reach_agent_sandboxes_by_descriptor_and_never_on_the_command_line() {
    let (temporary, repository) = test_repository();
    let (_, branch, commit) = ChatWorkspace::canonical_base(&repository).unwrap();
    let store = crate::ChatStore::open(&repository).unwrap();
    let instructions = "instructions no argument repeats";
    let bridge = test_mcp_bridge();
    let secrets = bridge.secrets_file();
    let files = [
        ProviderFile {
            path: crate::CLAUDE_INSTRUCTIONS_PATH,
            contents: instructions.as_bytes(),
        },
        ProviderFile {
            path: vm_bridge::BRIDGE_SECRETS_PATH,
            contents: &secrets,
        },
    ];
    let socket = temporary.path().join("egress.sock");
    let _egress = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    for (identity, chat_id, quarantined) in
        [("6".repeat(32), 1101, false), ("7".repeat(32), 1102, true)]
    {
        let workspace = ChatWorkspace::create_workspace_with_identity(
            &repository,
            chat_id,
            &identity,
            &branch,
            &commit,
            None,
        )
        .unwrap();
        if quarantined {
            let record = crate::store::QuarantineRecord {
                schema: 1,
                role: crate::store::QuarantineRole::CodeReview,
                source: crate::store::QuarantineSource::GitHubPullRequest {
                    repository: "example/repo".into(),
                    number: 7,
                    url: "https://github.com/example/repo/pull/7".into(),
                    head_sha: "a".repeat(40),
                    base_sha: "b".repeat(40),
                    fetched_unix_ms: 100,
                },
                bundle_id: "8".repeat(32),
                review_group_id: None,
                model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
                created_unix_ms: 100,
            };
            store.write_quarantine_record(&identity, &record).unwrap();
        }
        let broker = ChatBuildBroker::start_fenced(&workspace, chat_id, &store).unwrap();
        let sandbox = |script: &str, files: &[ProviderFile<'_>]| {
            workspace.sandboxed_agent_command_with_provider_state_and_egress(
                Path::new("/bin/sh"),
                &["-c".to_owned(), script.to_owned()],
                chat_id,
                AgentModel::ClaudeOpus,
                broker.access(),
                None,
                None,
                quarantined.then_some(socket.as_path()),
                files,
            )
        };
        let command = sandbox("true", &files).unwrap();
        for file in &files {
            assert_eq!(provider_file_bytes(&command, file.path), file.contents);
        }
        let forbidden =
            std::iter::once(instructions).chain(bridge.secrets.values().map(String::as_str));
        for text in forbidden {
            assert!(
                command
                    .prepared_arguments()
                    .iter()
                    .all(|argument| !argument.to_string_lossy().contains(text)),
                "an argument holds {text:?}"
            );
        }
        for refused in [
            [files_at("/tmp/elsewhere"), files_at("/run/one")],
            [files_at("/run/one"), files_at("/run/one")],
        ] {
            assert!(sandbox("true", &refused).is_err());
        }
        if quarantined {
            continue;
        }
        let script = format!(
            "test \"$(cat {path})\" = '{instructions}' && ! ( : >> {path} ) 2>/dev/null; if [ $? -eq 0 ]; then exit {SANDBOX_PROBE_TRUE_EXIT}; else exit {SANDBOX_PROBE_FALSE_EXIT}; fi",
            path = crate::CLAUDE_INSTRUCTIONS_PATH,
        );
        let shown = run_sandbox_exit_probe(true, "the agent sandbox", || {
            Ok(sandbox(&script, &files)?.output()?)
        });
        assert!(shown, "the sandbox shows the file read-only with its bytes");
    }
}

fn files_at(path: &'static str) -> ProviderFile<'static> {
    ProviderFile {
        path,
        contents: b"contents",
    }
}

const HELD_PLACES_CHECK: &str =
    include_str!("../../../../seeddesk-tool-sandbox/src/held_places_check.sh");

fn bubblewrap_options_and_payload(
    command: &crate::gate::SandboxCommand,
) -> (Vec<OsString>, Vec<OsString>) {
    let arguments = command.prepared_arguments();
    let bwrap = arguments
        .iter()
        .position(|argument| argument == "/usr/bin/bwrap")
        .map_or(0, |index| index + 1);
    let separator = bwrap
        + arguments[bwrap..]
            .iter()
            .position(|argument| argument == "--")
            .unwrap();
    (
        arguments[bwrap..separator].to_vec(),
        arguments[separator + 1..].to_vec(),
    )
}

/// The chat-sandbox assembly's plan in the launch's arguments: every mount it
/// makes before Bubblewrap runs. A Quarantine sandbox, built apart from the
/// chat's own, has none.
pub(super) fn assembly_plan(
    command: &crate::gate::SandboxCommand,
) -> Vec<super::assembly::AssemblyEntry> {
    let arguments = command.prepared_arguments();
    let Some(start) = arguments
        .iter()
        .position(|argument| argument == super::assembly::CHAT_SANDBOX_ASSEMBLY_ARGUMENT)
    else {
        return Vec::new();
    };
    let parsed = super::assembly::parse_chat_sandbox_assembly(&arguments[start + 1..]).unwrap();
    assert_eq!(parsed.program, "/usr/bin/bwrap");
    parsed.entries
}

/// The `device:inode` the assembly requires of the object it mounts.
fn assembled_identity(entry: &super::assembly::AssemblyEntry) -> String {
    entry.identity.to_argument()
}

/// `device:inode` of the descriptor the launch names `number`: a descriptor
/// handed over at a slot, or one this process holds open for the launch.
fn identity_of_bound(command: &crate::gate::SandboxCommand, number: &OsStr) -> String {
    let inherited = command.inherited();
    let metadata = match inherited
        .iter()
        .find(|(_, slot)| seeddesk_core::spawner::ChildValue::number(*slot).render() == number)
    {
        Some((descriptor, _)) => fs::File::from(descriptor.try_clone_to_owned().unwrap())
            .metadata()
            .unwrap(),
        // descriptor-path: in-process names this test's own copy of the bound descriptor
        None => fs::metadata(format!("/proc/self/fd/{}", number.to_str().unwrap())).unwrap(),
    };
    format!("{}:{}", metadata.dev(), metadata.ino())
}

/// Asserts no named binds appear strictly below `below`, and that `HELD_PLACES_CHECK` runs right
/// after `--` checking every descriptor bind and assembly mount against its `device:inode`.
/// Returns `(flag, destination, device:inode)` for every descriptor bind.
#[track_caller]
pub(super) fn assert_held_binds_are_checked(
    command: &crate::gate::SandboxCommand,
    below: &[&Path],
    program: &[&str],
) -> Vec<(String, PathBuf, String)> {
    let (options, payload) = bubblewrap_options_and_payload(command);
    let mut descriptor_binds = Vec::new();
    let mut index = 0;
    while index < options.len() {
        match options[index].to_str() {
            Some("--bind" | "--ro-bind" | "--dev-bind") => {
                let source = Path::new(&options[index + 1]);
                for root in below {
                    assert!(
                        source == *root || !source.starts_with(root),
                        "{} is bound by name below {}",
                        source.display(),
                        root.display()
                    );
                }
                index += 3;
            }
            Some(flag @ ("--bind-fd" | "--ro-bind-fd")) => {
                descriptor_binds.push((
                    flag.to_owned(),
                    PathBuf::from(&options[index + 2]),
                    identity_of_bound(command, &options[index + 1]),
                ));
                index += 3;
            }
            _ => index += 1,
        }
    }
    let mut expected: Vec<(PathBuf, String)> = Vec::new();
    for (_, destination, identity) in &descriptor_binds {
        expected.retain(|(earlier, _)| !earlier.starts_with(destination));
        expected.push((destination.clone(), identity.clone()));
    }
    assert_eq!(payload[0], "/usr/bin/sh", "{payload:?}");
    assert_eq!(payload[1], "-c");
    assert_eq!(payload[2], HELD_PLACES_CHECK);
    assert_eq!(payload[3], "check");
    let count: usize = payload[4].to_str().unwrap().parse().unwrap();
    let checked = payload[5..5 + 2 * count]
        .chunks(2)
        .map(|place| {
            (
                PathBuf::from(&place[0]),
                place[1].to_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    let sorted = |mut places: Vec<(PathBuf, String)>| {
        places.sort();
        places
    };
    let assembled = assembly_plan(command)
        .iter()
        .map(assembled_identity)
        .collect::<Vec<_>>();
    let (checked, checked_assembled): (Vec<_>, Vec<_>) = checked
        .into_iter()
        .partition(|place| expected.contains(place) || !assembled.contains(&place.1));
    let all_checked: Vec<&(PathBuf, String)> = checked.iter().chain(&checked_assembled).collect();
    for identity in &assembled {
        assert!(
            all_checked.iter().any(|(_, checked)| checked == identity),
            "the assembly mounts {identity}, which the check never compares"
        );
    }
    assert_eq!(sorted(checked), sorted(expected));
    assert_eq!(
        payload[5 + 2 * count..]
            .iter()
            .map(|argument| argument.to_str().unwrap())
            .collect::<Vec<_>>(),
        program
    );
    descriptor_binds
}

/// Agent, build and Quarantine sandboxes bind nothing below a chat's folders
/// by name, and check every place they bind from a descriptor before their
/// program starts.
#[test]
fn every_chat_sandbox_binds_the_chats_folders_by_descriptor_and_checks_them() {
    let (_temporary, repository) = test_repository();
    let workspace = opened_workspace_chat(&repository, 1201);
    let store = crate::ChatStore::open(&repository).unwrap();
    let broker = ChatBuildBroker::start_fenced(&workspace, 1201, &store).unwrap();
    let below = [
        workspace.directory.as_path(),
        workspace.path.as_path(),
        workspace.private_git_directory.as_path(),
    ];
    let commondir = workspace.private_git_directory.join("commondir");
    let gitdir = workspace.private_git_directory.join("gitdir");
    let agent = agent_true_cmd(&workspace, 1201, &broker);
    let build = build_helper_true_cmd(&workspace, 1201, BuildSandboxResources::AUTHORITATIVE_GATE);
    for command in [&agent, &build] {
        let binds = assert_held_binds_are_checked(command, &below, &["/usr/bin/true"]);
        let plan = assembly_plan(command);
        for pointer in [&commondir, &gitdir] {
            assert!(
                !binds
                    .iter()
                    .any(|(_, destination, _)| destination == pointer),
                "{} is handed to Bubblewrap: {binds:?}",
                pointer.display()
            );
            let identity = fs::metadata(pointer).unwrap();
            let folder = fs::canonicalize(pointer.parent().unwrap()).unwrap();
            let place = PathBuf::from(pointer.file_name().unwrap());
            assert!(
                plan.contains(&super::assembly::AssemblyEntry {
                    kind: seeddesk_core::mount_assembly::Kind::File,
                    writable: false,
                    source: folder.join(&place),
                    identity: seeddesk_core::mount_assembly::Identity {
                        device: identity.dev(),
                        inode: identity.ino(),
                    },
                    folder,
                    place,
                }),
                "{} is not mounted by the assembly: {plan:?}",
                pointer.display()
            );
        }
    }
    drop(broker);

    let (temporary, repository) = test_repository();
    let (_, branch, commit) = ChatWorkspace::canonical_base(&repository).unwrap();
    let store = crate::ChatStore::open(&repository).unwrap();
    let identity = "9".repeat(32);
    let workspace = ChatWorkspace::create_workspace_with_identity(
        &repository,
        1202,
        &identity,
        &branch,
        &commit,
        None,
    )
    .unwrap();
    let record = crate::store::QuarantineRecord {
        schema: 1,
        role: crate::store::QuarantineRole::CodeReview,
        source: crate::store::QuarantineSource::GitHubPullRequest {
            repository: "example/repo".into(),
            number: 7,
            url: "https://github.com/example/repo/pull/7".into(),
            head_sha: "a".repeat(40),
            base_sha: "b".repeat(40),
            fetched_unix_ms: 100,
        },
        bundle_id: "8".repeat(32),
        review_group_id: None,
        model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
        created_unix_ms: 100,
    };
    store.write_quarantine_record(&identity, &record).unwrap();
    let broker = ChatBuildBroker::start_fenced(&workspace, 1202, &store).unwrap();
    let socket = temporary.path().join("egress.sock");
    let _egress = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let profile = temporary.path().join("profile");
    fs::create_dir(&profile).unwrap();
    let storage = crate::store::quarantine_storage_directory(&repository).unwrap();
    let cell = crate::store::quarantine_cell_directory(&storage, &identity).unwrap();
    let state = crate::agents::ProviderState::prepare_quarantine(
        AgentModel::ClaudeOpus,
        &profile,
        &cell,
        None,
    )
    .unwrap();
    let command = workspace
        .sandboxed_agent_command_with_provider_state_and_egress(
            Path::new("/bin/sh"),
            &[],
            1202,
            AgentModel::ClaudeOpus,
            broker.access(),
            None,
            Some(&state),
            Some(socket.as_path()),
            &[],
        )
        .unwrap();
    let program = [
        vm_bridge::QUARANTINE_PINNED_BIN_PATH,
        crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT,
        vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH,
        "--port",
        "3128",
        "--",
        "/bin/sh",
    ];
    let binds = assert_held_binds_are_checked(&command, &[cell.as_path()], &program);
    let prepared = command.prepared_arguments();
    let (options, _) = bubblewrap_options_and_payload(&command);
    assert!(
        options.windows(2).any(|pair| pair
            == [
                std::ffi::OsStr::new("--hostname"),
                std::ffi::OsStr::new("localhost")
            ]),
        "missing --hostname localhost: {options:?}"
    );
    assert!(
        options.contains(&std::ffi::OsString::from("--unshare-cgroup")),
        "missing --unshare-cgroup: {options:?}"
    );
    assert!(
        !options.windows(3).any(|triple| {
            triple
                == [
                    std::ffi::OsStr::new("--ro-bind"),
                    std::ffi::OsStr::new("/"),
                    std::ffi::OsStr::new("/"),
                ]
        }),
        "Quarantine sandbox must not bind /: {options:?}"
    );
    let places = mount_destinations(&prepared);
    assert_eq!(
        places.last(),
        Some(&("--remount-ro".to_owned(), PathBuf::from("/"))),
        "last mount option must remount / read-only: {places:?}"
    );
    for (option, destination) in &places {
        if option.contains("bind") {
            assert_ne!(
                destination.parent(),
                Some(Path::new("/bin")),
                "bind targets /bin directly: {option} {}",
                destination.display()
            );
        }
    }
    for name in ["passwd", "group", "nsswitch.conf", "hosts"] {
        let expected = Path::new("/etc").join(name);
        assert!(
            binds
                .iter()
                .any(|(flag, destination, _)| flag == "--ro-bind-fd" && *destination == expected),
            "{} is not bound from a descriptor: {binds:?}",
            expected.display()
        );
    }
    let held_state = fs::metadata(
        cell.join(".provider-state")
            .join(AgentModel::ClaudeOpus.context_key()),
    )
    .unwrap();
    let state_binds = binds
        .iter()
        .filter(|(_, destination, _)| destination == &profile)
        .collect::<Vec<_>>();
    assert_eq!(
        state_binds,
        [&(
            "--bind-fd".to_owned(),
            profile.clone(),
            format!("{}:{}", held_state.dev(), held_state.ino())
        )]
    );
}

#[test]
fn a_link_in_place_of_a_tool_folder_refuses_the_sandbox() {
    let (temporary, repository) = test_repository();
    let workspace = opened_workspace_chat(&repository, 1203);
    let elsewhere = temporary.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let state = workspace.directory.join(".sandbox");
    fs::create_dir_all(&state).unwrap();
    let _ = fs::remove_dir(state.join("cargo"));
    std::os::unix::fs::symlink(&elsewhere, state.join("cargo")).unwrap();
    let error = workspace
        .sandboxed_build_helper_command_inner(
            Path::new("/usr/bin/true"),
            &[],
            1203,
            BuildSandboxResources::AUTHORITATIVE_GATE,
            None,
            None,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(&format!(
            "{} is in the way: remove it",
            state.join("cargo").display()
        )),
        "{error:#}"
    );
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// Bubblewrap 0.9.0 follows a symlink named as the kernel names a removed object and mounts
/// whatever it points to.
/// Removing a descriptor-bound path and placing such a link beside it verifies the in-sandbox check
/// aborts before the program runs.
#[test]
fn a_held_place_replaced_before_the_start_keeps_the_program_from_running() {
    let (temporary, repository) = test_repository();
    let workspace = opened_workspace_chat(&repository, 1204);
    let ran = workspace.path.join("program-ran");
    for case in ["cargo", "identity"] {
        let marker = temporary.path().join(format!("marker-{case}"));
        let marker_text = format!("marker text of {case}");
        let script = match case {
            "cargo" => format!("cat \"$CARGO_HOME/marker\"; touch {}", ran.display()),
            _ => format!("cat /etc/passwd; touch {}", ran.display()),
        };
        let mut command = workspace
            .sandboxed_build_helper_command_inner(
                Path::new("/bin/sh"),
                &["-c".to_owned(), script],
                1204,
                BuildSandboxResources::AUTHORITATIVE_GATE,
                None,
                None,
            )
            .unwrap();
        if case == "cargo" {
            fs::create_dir(&marker).unwrap();
            write_file(marker.join("marker"), &marker_text);
            let cargo = workspace.directory.join(".sandbox/cargo");
            fs::remove_dir_all(&cargo).unwrap();
            std::os::unix::fs::symlink(
                &marker,
                workspace.directory.join(".sandbox/cargo (deleted)"),
            )
            .unwrap();
        } else {
            write_file(&marker, &marker_text);
            let (options, _) = bubblewrap_options_and_payload(&command);
            let number = options
                .windows(3)
                .find(|bind| bind[0] == "--ro-bind-fd" && bind[2] == "/etc/passwd")
                .map(|bind| bind[1].clone())
                .unwrap();
            // descriptor-path: in-process names this test's own copy of the bound file
            let published =
                fs::read_link(format!("/proc/self/fd/{}", number.to_str().unwrap())).unwrap();
            fs::remove_file(&published).unwrap();
            let mut deleted = published.into_os_string();
            deleted.push(" (deleted)");
            std::os::unix::fs::symlink(&marker, &deleted).unwrap();
        }
        let output = command.output().unwrap();
        assert!(!output.status.success(), "{case}: the sandbox started");
        assert!(!ran.exists(), "{case}: the program ran");
        for stream in [&output.stdout, &output.stderr] {
            assert!(
                !String::from_utf8_lossy(stream).contains(&marker_text),
                "{case}: the marker was mounted"
            );
        }
    }
}

/// Chat sandboxes mount only the worktree's Git pointer below the worktree (via assembly pre-bwrap)
/// and show the shared VM cache at canonical's path inside its ro canonical mask.
/// Any unintended new mount below a worktree fails this allowlist check.
#[test]
fn no_chat_sandbox_mounts_below_its_worktree_but_the_git_pointer() {
    let (_worktree_temporary, _worktree_repository, worktree_chat) = create_workspace(1211);
    let (_temporary, repository) = test_repository();
    let workspace_layout_chat = opened_workspace_chat(&repository, 1212);
    for (chat_id, workspace) in [(1211, &worktree_chat), (1212, &workspace_layout_chat)] {
        let cache = workspace.canonical_root.join("tests/vm/cache");
        let worktree = fs::canonicalize(&workspace.path).unwrap();
        let broker = ChatBuildBroker::start(workspace, chat_id).unwrap();
        let agent = agent_true_cmd(workspace, chat_id, &broker);
        let builds = [
            (BuildSandboxResources::AUTHORITATIVE_GATE, "--bind-fd", true),
            (BuildSandboxResources::VM_DIAGNOSTIC, "--bind-fd", true),
            (
                BuildSandboxResources::FOCUSED_COMMAND,
                "--ro-bind-fd",
                false,
            ),
        ]
        .map(|(resources, option, boots_guests)| {
            (
                build_helper_true_cmd(workspace, chat_id, resources),
                option,
                boots_guests,
            )
        });
        let sandboxes = [(&agent, "--ro-bind", false)].into_iter().chain(
            builds
                .iter()
                .map(|(command, option, boots)| (command, *option, *boots)),
        );
        let tool_state_folders: Vec<PathBuf> = if workspace.layout == WorkspaceLayout::Worktree {
            ["cargo", "npm", "rustup"]
                .into_iter()
                .map(|name| worktree.join(workspace.sandbox_state_relative()).join(name))
                .collect()
        } else {
            Vec::new()
        };
        for (command, cache_option, boots_guests) in sandboxes {
            let places = mount_destinations(&command.prepared_arguments());
            // Bubblewrap's places and the assembly's together. In the legacy
            // `Worktree` layout the chat's private tool-state folders live in
            // `<worktree>/.artifacts/agent-sandbox/{cargo,npm,rustup}`, so the
            // assembly mounts tool inputs into those folders before Bubblewrap
            // binds them to `$HOME`.
            let below = places
                .iter()
                .map(|(_, place)| place.clone())
                .chain(assembly_plan(command).into_iter().filter_map(|entry| {
                    (!tool_state_folders.contains(&entry.folder))
                        .then(|| entry.folder.join(entry.place))
                }))
                .filter(|place| {
                    (place != &workspace.path && place.starts_with(&workspace.path))
                        || (place != &worktree && place.starts_with(&worktree))
                })
                .map(|place| {
                    place
                        .strip_prefix(&worktree)
                        .or_else(|_| place.strip_prefix(&workspace.path))
                        .unwrap()
                        .to_owned()
                })
                .collect::<Vec<_>>();
            assert_eq!(
                below,
                [PathBuf::from(".git")],
                "the only place below the worktree is its Git pointer, which the assembly mounts"
            );
            assert!(
                !places.iter().any(|(_, place)| {
                    (place != &workspace.path && place.starts_with(&workspace.path))
                        || (place != &worktree && place.starts_with(&worktree))
                }),
                "Bubblewrap is handed nothing below the worktree: {places:?}"
            );
            assert!(
                places.contains(&(cache_option.to_owned(), cache.clone())),
                "the cache is bound with {cache_option}: {places:?}"
            );
            let position =
                |entry: &(String, PathBuf)| places.iter().position(|place| place == entry);
            let mount_point = position(&("--dir".to_owned(), cache.clone())).unwrap();
            let read_only =
                position(&("--remount-ro".to_owned(), workspace.canonical_root.clone())).unwrap();
            assert!(mount_point < read_only, "{places:?}");
            assert_eq!(
                cmd_env(command, super::environment::SHARED_VM_CACHE_ENV),
                Some(cache.clone().into_os_string())
            );
            assert_eq!(
                cmd_env(command, super::environment::VALIDATION_VM_CACHE_ENV),
                boots_guests.then(|| cache.clone().into_os_string())
            );
        }
        assert!(!workspace.path.join("tests/vm/cache").exists());
    }
}

/// No chat sandbox hands Bubblewrap any destination-taking option strictly
/// below a chat-writable root or a person-shared folder: every bind below any
/// of them — files and folders, read-only and writable — goes through the
/// chat-sandbox assembly in enclosing-first order.
#[test]
fn every_bind_below_a_chat_writable_or_shared_folder_is_the_assemblys() {
    use super::app_worktrees::test_fixtures::AssetRepositoryFixture;
    use super::assembly::AssemblyEntry;
    use seeddesk_core::mount_assembly::Kind;
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let (temporary, repository) = test_repository();
    let mut workspace = opened_workspace_chat(&repository, 1221);
    let record = workspace.app_worktree_request(&apps).unwrap();
    let app = workspace
        .materialize_app_worktree(&fixture.locations, &apps, &record)
        .unwrap();
    workspace.app_worktrees.push(app.clone());
    let store = crate::ChatStore::open(&repository).unwrap();
    let broker = ChatBuildBroker::start_fenced(&workspace, 1221, &store).unwrap();

    let home = super::environment::agent_home_directory().unwrap();

    // Cargo inputs (including a symlinked `bin`), plus a file grant below `~/.cargo`.
    let cargo_home = home.join(".cargo");
    let cargo_registry_src = cargo_home.join("registry/src");
    fs::create_dir_all(&cargo_registry_src).unwrap();
    let linked_cargo_bin = home.join("linked-cargo-bin");
    fs::create_dir_all(&linked_cargo_bin).unwrap();
    let _ = fs::remove_dir_all(cargo_home.join("bin"));
    let _ = fs::remove_file(cargo_home.join("bin"));
    std::os::unix::fs::symlink(&linked_cargo_bin, cargo_home.join("bin")).unwrap();
    let cargo_config = cargo_home.join("config.toml");
    write_file(&cargo_config, "[build]\n");

    // Rustup's `settings.toml` and one toolchain.
    let rustup_home = home.join(".rustup");
    let rustup_settings = rustup_home.join("settings.toml");
    write_file(&rustup_settings, "default_toolchain = \"stable\"\n");
    let rustup_toolchain = rustup_home.join("toolchains/stable-x86_64-unknown-linux-gnu");
    fs::create_dir_all(&rustup_toolchain).unwrap();

    // Shared folders below `~/.cache` and nested shared folders.
    let cache_grant = home.join(".cache/huggingface");
    let cache_settings_dir = home.join(".cache/settings-ref");
    let ro_outer = home.join("shared/ro-outer");
    let rw_inner = ro_outer.join("rw-inner");
    let rw_outer = home.join("shared/rw-outer");
    let ro_inner = rw_outer.join("ro-inner");
    let settings_outer = home.join("shared/settings-outer");
    let grant_in_settings = settings_outer.join("grant-inner");
    let settings_plain = home.join("shared/settings-plain");
    let grant_outer = home.join("shared/grant-outer");
    let settings_in_grant = grant_outer.join("settings-inner");
    for folder in [
        &cache_grant,
        &cache_settings_dir,
        &rw_inner,
        &ro_inner,
        &grant_in_settings,
        &settings_plain,
        &settings_in_grant,
    ] {
        fs::create_dir_all(folder).unwrap();
    }

    let settings = MutatorSettingsStore::open(&repository).unwrap();
    settings
        .set_read_only_mounts(&[
            fs::canonicalize(&cache_settings_dir).unwrap(),
            fs::canonicalize(&settings_outer).unwrap(),
            fs::canonicalize(&settings_plain).unwrap(),
            fs::canonicalize(&settings_in_grant).unwrap(),
        ])
        .unwrap();

    // Put nested grants in reverse order (inner before outer) to verify that
    // enclosing-first sorting puts the outer folder first.
    let grant = |path: &Path, kind, access| crate::PathGrant {
        path: fs::canonicalize(path).unwrap(),
        kind,
        access,
        granted_by: crate::PathGrantSetter::Person,
    };
    store
        .write_path_access(
            &workspace.identity,
            &crate::ChatPathAccess {
                grants: vec![
                    grant(
                        &cargo_config,
                        crate::PathKind::File,
                        crate::PathAccess::Read,
                    ),
                    grant(
                        &cache_grant,
                        crate::PathKind::Directory,
                        crate::PathAccess::Read,
                    ),
                    grant(
                        &rw_inner,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                    grant(
                        &ro_outer,
                        crate::PathKind::Directory,
                        crate::PathAccess::Read,
                    ),
                    grant(
                        &ro_inner,
                        crate::PathKind::Directory,
                        crate::PathAccess::Read,
                    ),
                    grant(
                        &rw_outer,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                    grant(
                        &grant_in_settings,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                    grant(
                        &grant_outer,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                ],
            },
        )
        .unwrap();

    // A provider state shown at the provider's home, which holds a file and a
    // folder the provider reads and the account's own instructions file.
    let provider_home = home.join(".claude");
    write_file(provider_home.join("CLAUDE.md"), "instructions\n");
    write_file(provider_home.join("skills/one/SKILL.md"), "skill\n");
    write_file(provider_home.join("plugins/installed_plugins.json"), "{}\n");
    let state_root = temporary.path().join("provider-state");
    fs::create_dir(&state_root).unwrap();
    let mut state = crate::agents::ProviderState::for_test_root(state_root.clone());
    state.mounts = vec![(state_root.clone(), provider_home.clone())];
    state.read_only_mounts = ["CLAUDE.md", "skills", "plugins/installed_plugins.json"]
        .into_iter()
        .map(|name| (provider_home.join(name), provider_home.join(name)))
        .collect();

    let agent = workspace
        .sandboxed_agent_command_with_provider_state_and_egress(
            Path::new("/usr/bin/true"),
            &[],
            1221,
            AgentModel::ClaudeOpus,
            broker.access(),
            None,
            Some(&state),
            None,
            &[],
        )
        .unwrap();
    let build = build_helper_true_cmd(&workspace, 1221, BuildSandboxResources::AUTHORITATIVE_GATE);

    let shared_destinations: Vec<PathBuf> = [
        &cargo_config,
        &cache_grant,
        &cache_settings_dir,
        &ro_outer,
        &rw_inner,
        &rw_outer,
        &ro_inner,
        &settings_outer,
        &grant_in_settings,
        &settings_plain,
        &grant_outer,
        &settings_in_grant,
    ]
    .into_iter()
    .map(|path| fs::canonicalize(path).unwrap())
    .collect();

    let assert_no_bwrap_destination_below_root =
        |label: &str, command: &crate::gate::SandboxCommand, shared: &[PathBuf]| {
            let places = mount_destinations(&command.prepared_arguments());
            let mut roots: Vec<PathBuf> = Vec::new();
            for (option, place) in &places {
                for root in &roots {
                    assert!(
                        place == root || !place.starts_with(root),
                        "{label}: Bubblewrap's {option} names {} below earlier root {}",
                        place.display(),
                        root.display()
                    );
                }
                let is_writable_bind = matches!(
                    option.as_str(),
                    "--bind" | "--bind-try" | "--dev-bind" | "--dev-bind-try" | "--bind-fd"
                );
                let is_shared = shared.iter().any(|path| path == place);
                if is_writable_bind || is_shared {
                    roots.retain(|earlier| !earlier.starts_with(place));
                    roots.push(place.clone());
                }
            }
        };

    let private = fs::canonicalize(&workspace.private_git_directory).unwrap();
    let agent_cache = fs::canonicalize(
        workspace
            .private_store(
                seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::AgentCache,
            )
            .unwrap()
            .join(&workspace.identity),
    )
    .unwrap();
    let cargo_state = fs::canonicalize(workspace.directory.join(".sandbox/cargo")).unwrap();
    let rustup_state = fs::canonicalize(workspace.directory.join(".sandbox/rustup")).unwrap();
    let dependency_records =
        fs::canonicalize(super::environment::dependency_record_cache_directory().unwrap()).unwrap();
    let shared_build_cache =
        fs::canonicalize(super::environment::shared_build_cache_directory().unwrap()).unwrap();
    let crate_standing_table =
        fs::canonicalize(super::environment::crate_standing_table_directory().unwrap()).unwrap();

    let in_place = |folder: &Path, name: &str| {
        let folder = fs::canonicalize(folder).unwrap();
        let metadata = fs::metadata(folder.join(name)).unwrap();
        AssemblyEntry {
            kind: Kind::File,
            writable: false,
            source: folder.join(name),
            identity: seeddesk_core::mount_assembly::Identity {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            folder,
            place: PathBuf::from(name),
        }
    };
    let find_entry = |plan: &[AssemblyEntry],
                      kind: Kind,
                      writable: bool,
                      source: Option<&Path>,
                      folder: &Path,
                      place: &str|
     -> Option<usize> {
        plan.iter().position(|entry| {
            entry.kind == kind
                && entry.writable == writable
                && source.is_none_or(|expected| entry.source == expected)
                && entry.folder == folder
                && entry.place == Path::new(place)
        })
    };

    for (label, command) in [("agent", &agent), ("build", &build)] {
        assert_no_bwrap_destination_below_root(
            label,
            command,
            if label == "agent" {
                &shared_destinations
            } else {
                &[]
            },
        );
        let plan = assembly_plan(command);
        for (folder, name) in [
            (&workspace.path, ".git"),
            (&workspace.private_git_directory, "commondir"),
            (&workspace.private_git_directory, "gitdir"),
        ] {
            assert!(
                plan.contains(&in_place(folder, name)),
                "{label}: {name} is not the assembly's: {plan:?}"
            );
        }
        assert!(
            find_entry(&plan, Kind::File, false, None, &private, "b-client").is_some(),
            "{label}: {plan:?}"
        );
        // Cargo inputs (including the symlinked `bin`), each mounted once.
        let linked_bin_real = fs::canonicalize(&linked_cargo_bin).unwrap();
        let cargo_reg_real = fs::canonicalize(&cargo_registry_src).unwrap();
        assert_eq!(
            plan.iter()
                .filter(|entry| entry.folder == cargo_state && entry.place == Path::new("bin"))
                .count(),
            1,
            "{label}: cargo/bin must be mounted once: {plan:?}"
        );
        assert!(
            find_entry(
                &plan,
                Kind::Folder,
                false,
                Some(&linked_bin_real),
                &cargo_state,
                "bin"
            )
            .is_some(),
            "{label}: cargo/bin missing: {plan:?}"
        );
        assert_eq!(
            plan.iter()
                .filter(
                    |entry| entry.folder == cargo_state && entry.place == Path::new("registry/src")
                )
                .count(),
            1,
            "{label}: cargo/registry/src must be mounted once: {plan:?}"
        );
        assert!(
            find_entry(
                &plan,
                Kind::Folder,
                false,
                Some(&cargo_reg_real),
                &cargo_state,
                "registry/src"
            )
            .is_some(),
            "{label}: cargo/registry/src missing: {plan:?}"
        );
        // Rustup's `settings.toml` from a snapshot, toolchain live.
        let settings_idx = find_entry(
            &plan,
            Kind::File,
            false,
            None,
            &rustup_state,
            "settings.toml",
        )
        .unwrap_or_else(|| panic!("{label}: rustup settings.toml missing: {plan:?}"));
        let snapshots_dir =
            fs::canonicalize(workspace.directory.join(".sandbox/input-snapshots")).unwrap();
        assert!(
            plan[settings_idx].source.starts_with(&snapshots_dir),
            "{label}: rustup settings.toml must use a published snapshot, got {:?}",
            plan[settings_idx].source
        );
        let toolchain_real = fs::canonicalize(&rustup_toolchain).unwrap();
        assert!(
            find_entry(
                &plan,
                Kind::Folder,
                false,
                Some(&toolchain_real),
                &rustup_state,
                "toolchains/stable-x86_64-unknown-linux-gnu"
            )
            .is_some(),
            "{label}: rustup toolchain missing: {plan:?}"
        );
        // The three account stores below the agent cache.
        for (source, place, writable) in [
            (&dependency_records, "seeddesk/dependency-records", true),
            (&shared_build_cache, "seeddesk/shared-build-cache", true),
            (
                &crate_standing_table,
                "seeddesk/crate-standing/table",
                false,
            ),
        ] {
            assert!(
                find_entry(
                    &plan,
                    Kind::Folder,
                    writable,
                    Some(source),
                    &agent_cache,
                    place
                )
                .is_some(),
                "{label}: store {place} missing: {plan:?}"
            );
        }

        if label == "build" {
            assert!(
                plan.contains(&in_place(&app.path, ".git")),
                "{label}: the app worktree's pointer is not the assembly's: {plan:?}"
            );
            assert!(
                find_entry(&plan, Kind::File, false, None, &private, "b-source").is_some(),
                "{plan:?}"
            );
        } else {
            let root = fs::canonicalize(&state_root).unwrap();
            for (place, kind) in [
                ("CLAUDE.md", Kind::File),
                ("skills", Kind::Folder),
                ("plugins/installed_plugins.json", Kind::File),
            ] {
                assert!(
                    find_entry(&plan, kind, false, None, &root, place).is_some(),
                    "{place} is not the assembly's: {plan:?}"
                );
            }
            // Its places were made in the provider state, without a link.
            assert!(state_root.join("plugins/installed_plugins.json").is_file());
            assert!(state_root.join("skills").is_dir());

            // File grant below `~/.cargo`, folder grant and Settings dir below `~/.cache`.
            let cargo_config_real = fs::canonicalize(&cargo_config).unwrap();
            assert!(
                find_entry(
                    &plan,
                    Kind::File,
                    false,
                    Some(&cargo_config_real),
                    &cargo_state,
                    "config.toml"
                )
                .is_some(),
                "cargo file grant missing: {plan:?}"
            );
            let cache_grant_real = fs::canonicalize(&cache_grant).unwrap();
            assert!(
                find_entry(
                    &plan,
                    Kind::Folder,
                    false,
                    Some(&cache_grant_real),
                    &agent_cache,
                    "huggingface"
                )
                .is_some(),
                "cache folder grant missing: {plan:?}"
            );
            let cache_settings_real = fs::canonicalize(&cache_settings_dir).unwrap();
            assert!(
                find_entry(
                    &plan,
                    Kind::Folder,
                    false,
                    Some(&cache_settings_real),
                    &agent_cache,
                    "settings-ref"
                )
                .is_some(),
                "cache settings directory missing: {plan:?}"
            );

            // Read-only grant enclosing a writable grant: outer self-mounted RO
            // before inner RW, and outer bound writable (`--bind-fd`) by Bubblewrap.
            let ro_outer_real = fs::canonicalize(&ro_outer).unwrap();
            let rw_inner_real = fs::canonicalize(&rw_inner).unwrap();
            let ro_outer_self = find_entry(
                &plan,
                Kind::Folder,
                false,
                Some(&ro_outer_real),
                ro_outer_real.parent().unwrap(),
                "ro-outer",
            )
            .expect("ro-outer must be self-mounted read-only by the assembly");
            let rw_inner_idx = find_entry(
                &plan,
                Kind::Folder,
                true,
                Some(&rw_inner_real),
                &ro_outer_real,
                "rw-inner",
            )
            .expect("rw-inner must be mounted writable by the assembly");
            assert!(
                ro_outer_self < rw_inner_idx,
                "outer must precede inner: {plan:?}"
            );

            // Settings directory enclosing a writable grant: same rule.
            let settings_outer_real = fs::canonicalize(&settings_outer).unwrap();
            let grant_in_settings_real = fs::canonicalize(&grant_in_settings).unwrap();
            let settings_outer_self = find_entry(
                &plan,
                Kind::Folder,
                false,
                Some(&settings_outer_real),
                settings_outer_real.parent().unwrap(),
                "settings-outer",
            )
            .expect("settings-outer must be self-mounted read-only by the assembly");
            let grant_in_settings_idx = find_entry(
                &plan,
                Kind::Folder,
                true,
                Some(&grant_in_settings_real),
                &settings_outer_real,
                "grant-inner",
            )
            .expect("grant-inner must be mounted writable by the assembly");
            assert!(
                settings_outer_self < grant_in_settings_idx,
                "settings-outer must precede grant-inner: {plan:?}"
            );

            // Read-only grant inside a writable grant.
            let rw_outer_real = fs::canonicalize(&rw_outer).unwrap();
            let ro_inner_real = fs::canonicalize(&ro_inner).unwrap();
            assert!(
                find_entry(
                    &plan,
                    Kind::Folder,
                    false,
                    Some(&ro_inner_real),
                    &rw_outer_real,
                    "ro-inner"
                )
                .is_some(),
                "ro-inner missing: {plan:?}"
            );

            let bwrap_places = mount_destinations(&command.prepared_arguments());
            // Outer read-only folders enclosing writable grants are bound `--bind-fd`.
            for enclosing in [&ro_outer_real, &settings_outer_real] {
                assert!(
                    bwrap_places.contains(&("--bind-fd".to_owned(), enclosing.clone())),
                    "{} must be bound writable by Bubblewrap: {bwrap_places:?}",
                    enclosing.display()
                );
            }
            // A writable outer grant is bound `--bind-fd` without a self-mount.
            assert!(
                bwrap_places.contains(&("--bind-fd".to_owned(), rw_outer_real.clone())),
                "rw-outer must be bound --bind-fd: {bwrap_places:?}"
            );
            assert!(
                !plan.iter().any(|entry| entry.source == rw_outer_real),
                "rw-outer needs no self-mount: {plan:?}"
            );
            // A read-only folder without a writable grant inside stays `--ro-bind-fd`
            // and is not self-mounted by the assembly.
            let settings_plain_real = fs::canonicalize(&settings_plain).unwrap();
            assert!(
                bwrap_places.contains(&("--ro-bind-fd".to_owned(), settings_plain_real.clone())),
                "settings-plain must stay --ro-bind-fd: {bwrap_places:?}"
            );
            assert!(
                !plan.iter().any(|entry| entry.source == settings_plain_real),
                "settings-plain needs no assembly entry: {plan:?}"
            );
            // A Settings directory inside a writable grant is in neither list.
            let settings_in_grant_real = fs::canonicalize(&settings_in_grant).unwrap();
            assert!(
                !bwrap_places
                    .iter()
                    .any(|(_, place)| place == &settings_in_grant_real),
                "settings-in-grant must not be in Bubblewrap's list: {bwrap_places:?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|entry| entry.source == settings_in_grant_real
                        || entry.folder.join(&entry.place) == settings_in_grant_real),
                "settings-in-grant must not be in the assembly plan: {plan:?}"
            );
        }
    }

    // Sub-case A: `CARGO_HOME` inside `~/.cache` (agent and build).
    let prev_cargo_home = std::env::var_os("CARGO_HOME");
    let nested_cargo = home.join(".cache/custom-cargo");
    fs::create_dir_all(nested_cargo.join("registry/src")).unwrap();
    std::env::set_var("CARGO_HOME", &nested_cargo);
    let nested_cargo_agent = workspace
        .sandboxed_agent_command_with_provider_state_and_egress(
            Path::new("/usr/bin/true"),
            &[],
            1221,
            AgentModel::ClaudeOpus,
            broker.access(),
            None,
            None,
            None,
            &[],
        )
        .unwrap();
    let nested_cargo_build =
        build_helper_true_cmd(&workspace, 1221, BuildSandboxResources::AUTHORITATIVE_GATE);
    if let Some(prev) = prev_cargo_home {
        std::env::set_var("CARGO_HOME", prev);
    } else {
        std::env::remove_var("CARGO_HOME");
    }
    let nested_reg_real = fs::canonicalize(nested_cargo.join("registry/src")).unwrap();
    for (label, command) in [
        ("nested-cargo-agent", &nested_cargo_agent),
        ("nested-cargo-build", &nested_cargo_build),
    ] {
        assert_no_bwrap_destination_below_root(
            label,
            command,
            if label == "nested-cargo-agent" {
                &shared_destinations
            } else {
                &[]
            },
        );
        let plan = assembly_plan(command);
        let tool_idx = find_entry(
            &plan,
            Kind::Folder,
            true,
            Some(&cargo_state),
            &agent_cache,
            "custom-cargo",
        )
        .unwrap_or_else(|| panic!("{label}: nested cargo tool state missing: {plan:?}"));
        let input_idx = find_entry(
            &plan,
            Kind::Folder,
            false,
            Some(&nested_reg_real),
            &agent_cache,
            "custom-cargo/registry/src",
        )
        .unwrap_or_else(|| panic!("{label}: nested cargo registry/src missing: {plan:?}"));
        assert!(
            tool_idx < input_idx,
            "{label}: tool state must precede input"
        );
        assert!(
            cargo_state.join("registry/src").is_dir(),
            "{label}: input place must be prepared in cargo tool state"
        );
        assert!(
            !agent_cache.join("custom-cargo/registry").exists(),
            "{label}: input place must not be prepared in agent cache"
        );
    }

    // Sub-case B: a provider home moved inside `~/.cache` (agent and build).
    let prev_codex_home = std::env::var_os("CODEX_HOME");
    let nested_codex = home.join(".cache/moved-codex");
    write_file(nested_codex.join("AGENTS.md"), "codex instructions\n");
    write_file(nested_codex.join("skills/one/SKILL.md"), "codex skill\n");
    std::env::set_var("CODEX_HOME", &nested_codex);
    let codex_state_root = temporary.path().join("codex-provider-state");
    fs::create_dir(&codex_state_root).unwrap();
    let mut codex_state = crate::agents::ProviderState::for_test_root(codex_state_root.clone());
    codex_state.mounts = vec![(codex_state_root.clone(), nested_codex.clone())];
    codex_state.read_only_mounts = ["AGENTS.md", "skills"]
        .into_iter()
        .map(|name| (nested_codex.join(name), nested_codex.join(name)))
        .collect();
    let nested_provider_agent = workspace
        .sandboxed_agent_command_with_provider_state_and_egress(
            Path::new("/usr/bin/true"),
            &[],
            1221,
            AgentModel::CodexSol,
            broker.access(),
            None,
            Some(&codex_state),
            None,
            &[],
        )
        .unwrap();
    let nested_provider_build =
        build_helper_true_cmd(&workspace, 1221, BuildSandboxResources::AUTHORITATIVE_GATE);
    if let Some(prev) = prev_codex_home {
        std::env::set_var("CODEX_HOME", prev);
    } else {
        std::env::remove_var("CODEX_HOME");
    }
    assert_no_bwrap_destination_below_root(
        "nested-provider-agent",
        &nested_provider_agent,
        &shared_destinations,
    );
    assert_no_bwrap_destination_below_root("nested-provider-build", &nested_provider_build, &[]);
    let codex_plan = assembly_plan(&nested_provider_agent);
    let codex_state_real = fs::canonicalize(&codex_state_root).unwrap();
    let codex_root_idx = find_entry(
        &codex_plan,
        Kind::Folder,
        true,
        Some(&codex_state_real),
        &agent_cache,
        "moved-codex",
    )
    .unwrap_or_else(|| panic!("moved provider state missing: {codex_plan:?}"));
    let codex_agents_idx = find_entry(
        &codex_plan,
        Kind::File,
        false,
        None,
        &agent_cache,
        "moved-codex/AGENTS.md",
    )
    .unwrap_or_else(|| panic!("moved provider AGENTS.md missing: {codex_plan:?}"));
    let snapshots_dir =
        fs::canonicalize(workspace.directory.join(".sandbox/input-snapshots")).unwrap();
    assert!(
        codex_plan[codex_agents_idx]
            .source
            .starts_with(&snapshots_dir),
        "moved provider AGENTS.md must use a published snapshot: {:?}",
        codex_plan[codex_agents_idx]
    );
    assert!(codex_root_idx < codex_agents_idx, "{codex_plan:?}");
    let codex_skills_idx = find_entry(
        &codex_plan,
        Kind::Folder,
        false,
        Some(&fs::canonicalize(nested_codex.join("skills")).unwrap()),
        &agent_cache,
        "moved-codex/skills",
    )
    .unwrap_or_else(|| panic!("moved provider skills missing: {codex_plan:?}"));
    assert!(codex_root_idx < codex_skills_idx, "{codex_plan:?}");
    assert!(codex_state_root.join("skills").is_dir());

    // Directly verify the build mask filter with a non-`/tmp` home (in a
    // sealed test `$HOME` lies below `/tmp`, which the `/tmp` filter also drops),
    // including when `$HOME` resolves through a symlink.
    let non_tmp_masks = vec![
        crate::gate::ProviderStateMask {
            path: PathBuf::from("/var/home/person/.cache/codex"),
            kind: crate::gate::ProviderStateKind::Directory,
        },
        crate::gate::ProviderStateMask {
            path: PathBuf::from("/var/home/person/.cargo/codex"),
            kind: crate::gate::ProviderStateKind::Directory,
        },
        crate::gate::ProviderStateMask {
            path: PathBuf::from("/var/home/person/.codex"),
            kind: crate::gate::ProviderStateKind::Directory,
        },
    ];
    let kept = super::sandbox::provider_state_masks_to_append(
        &non_tmp_masks,
        Path::new("/home/person/.cache"),
        &[
            PathBuf::from("/home/person/.cargo"),
            PathBuf::from("/home/person/.npm"),
            PathBuf::from("/home/person/.rustup"),
        ],
        Some((Path::new("/home/person"), Path::new("/var/home/person"))),
    );
    assert_eq!(
        kept.iter()
            .map(|mask| mask.path.as_path())
            .collect::<Vec<_>>(),
        [Path::new("/var/home/person/.codex")]
    );
}

/// Real starts of a chat sandbox given all of `~/.rustup` read-only, and of a
/// chat sandbox given all of `~/.cargo` read-only whose `~/.cargo/bin` is a
/// symlink: covering earlier tool inputs drops them from the held-places check
/// so each agent starts and reads from the shared folder.
#[test]
fn real_agent_starts_succeed_with_whole_rustup_or_cargo_folder_shared() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository) = test_repository();
    let home = super::environment::agent_home_directory().unwrap();

    // Case 1: whole `~/.rustup` shared read-only.
    let rustup = home.join(".rustup");
    write_file(
        rustup.join("settings.toml"),
        "default_toolchain = \"stable\"\n",
    );
    fs::create_dir_all(rustup.join("toolchains/stable")).unwrap();
    write_file(rustup.join("shared-note.txt"), "rustup-ok\n");
    let rustup_chat = opened_workspace_chat(&repository, 1222);
    let store = crate::ChatStore::open(&repository).unwrap();
    store
        .write_path_access(
            &rustup_chat.identity,
            &crate::ChatPathAccess {
                grants: vec![crate::PathGrant {
                    path: fs::canonicalize(&rustup).unwrap(),
                    kind: crate::PathKind::Directory,
                    access: crate::PathAccess::Read,
                    granted_by: crate::PathGrantSetter::Person,
                }],
            },
        )
        .unwrap();
    assert!(
        run_sandboxed_until_success(
            &rustup_chat,
            "/bin/sh",
            &[
                "-c",
                &format!(
                    "test \"$(cat '{}')\" = rustup-ok",
                    rustup.join("shared-note.txt").display()
                ),
            ]
        ),
        "agent with all of ~/.rustup shared read-only must start and read from it"
    );

    // Case 2: whole `~/.cargo` shared read-only with `~/.cargo/bin` a symlink.
    let cargo = home.join(".cargo");
    fs::create_dir_all(&cargo).unwrap();
    let linked_bin = home.join("real-cargo-bin");
    fs::create_dir_all(&linked_bin).unwrap();
    write_file(linked_bin.join("tool"), "bin-ok\n");
    let _ = fs::remove_dir_all(cargo.join("bin"));
    let _ = fs::remove_file(cargo.join("bin"));
    std::os::unix::fs::symlink(&linked_bin, cargo.join("bin")).unwrap();
    write_file(cargo.join("shared-note.txt"), "cargo-ok\n");
    let cargo_chat = opened_workspace_chat(&repository, 1223);
    store
        .write_path_access(
            &cargo_chat.identity,
            &crate::ChatPathAccess {
                grants: vec![crate::PathGrant {
                    path: fs::canonicalize(&cargo).unwrap(),
                    kind: crate::PathKind::Directory,
                    access: crate::PathAccess::Read,
                    granted_by: crate::PathGrantSetter::Person,
                }],
            },
        )
        .unwrap();
    assert!(
        run_sandboxed_until_success(
            &cargo_chat,
            "/bin/sh",
            &[
                "-c",
                &format!(
                    "test \"$(cat '{}')\" = cargo-ok && test \"$(cat '{}')\" = bin-ok",
                    cargo.join("shared-note.txt").display(),
                    cargo.join("bin/tool").display()
                ),
            ]
        ),
        "agent with all of ~/.cargo shared read-only (and linked bin) must start and read from it"
    );

    // Case 3: a symlinked provider executable inside `~/.cargo/bin` (which the
    // assembly already mounts read-only) must leave the alias inside the
    // mounted bin directory and restore its target without trying to mount
    // onto the symlink itself (which would fail with ELOOP).
    let real_bin = cargo.join("bin");
    fs::remove_file(&real_bin).unwrap();
    fs::create_dir_all(&real_bin).unwrap();
    let tool_dir = home.join("installed-tool");
    fs::create_dir_all(&tool_dir).unwrap();
    let tool_target = tool_dir.join("fake-agent");
    write_file(&tool_target, "#!/bin/sh\necho symlinked-provider-ok\n");
    fs::set_permissions(&tool_target, fs::Permissions::from_mode(0o755)).unwrap();
    let linked_provider = real_bin.join("fake-agent");
    std::os::unix::fs::symlink(&tool_target, &linked_provider).unwrap();
    let provider_chat = opened_workspace_chat(&repository, 1224);
    let provider_broker = ChatBuildBroker::start_fenced(&provider_chat, 1224, &store).unwrap();
    let mut provider_cmd = provider_chat
        .sandboxed_agent_command(
            &linked_provider,
            &[],
            1224,
            AgentModel::CodexSol,
            provider_broker.access(),
            None,
        )
        .unwrap();
    let provider_plan = assembly_plan(&provider_cmd);
    assert!(
        !provider_plan
            .iter()
            .any(|entry| entry.place == Path::new("bin/fake-agent")),
        "symlink inside already-mounted ~/.cargo/bin must not be assembled over itself: {provider_plan:?}"
    );
    let output = provider_cmd.output().unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("symlinked-provider-ok"),
        "sandbox must run symlinked provider inside assembled ~/.cargo/bin: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Case 4: end-to-end agent sandbox with a read-only grant enclosing a
    // writable grant (`--bind-fd` + assembly read-only self-mount).
    let nested_outer = home.join("nested-ro-outer");
    let nested_inner = nested_outer.join("rw-inner");
    fs::create_dir_all(&nested_inner).unwrap();
    write_file(nested_outer.join("outer.txt"), "outer-read\n");
    let nested_chat = opened_workspace_chat(&repository, 1225);
    store
        .write_path_access(
            &nested_chat.identity,
            &crate::ChatPathAccess {
                grants: vec![
                    crate::PathGrant {
                        path: fs::canonicalize(&nested_inner).unwrap(),
                        kind: crate::PathKind::Directory,
                        access: crate::PathAccess::ReadWrite,
                        granted_by: crate::PathGrantSetter::Person,
                    },
                    crate::PathGrant {
                        path: fs::canonicalize(&nested_outer).unwrap(),
                        kind: crate::PathKind::Directory,
                        access: crate::PathAccess::Read,
                        granted_by: crate::PathGrantSetter::Person,
                    },
                ],
            },
        )
        .unwrap();
    let nested_script = format!(
        "set -u; \
         [ \"$(cat '{outer}/outer.txt')\" = outer-read ] || exit 70; \
         if (echo x > '{outer}/blocked') 2>/dev/null; then exit 71; fi; \
         echo ok > '{inner}/wrote.new' && mv -- '{inner}/wrote.new' '{inner}/wrote'", // atomic-write: exempt a write the read-only mount must refuse
        outer = nested_outer.display(),
        inner = nested_inner.display(),
    );
    assert!(
        run_sandboxed_until_success(&nested_chat, "/bin/sh", &["-c", &nested_script]),
        "nested read-only outer / writable inner grant must enforce each folder's access"
    );
    assert!(!nested_outer.join("blocked").exists());
    assert_eq!(fs::read(nested_inner.join("wrote")).unwrap(), b"ok\n");

    // Case 5: symlinked `$HOME` — canonicalized grants below `<resolved>/.cache`
    // still route through the assembly below `agent_cache`, and sharing all of
    // `<resolved>/.cargo` drops `<named>/.cargo/*` from the held-places check.
    let symlink_temp = tempfile::tempdir().unwrap();
    let real_home = fs::canonicalize(symlink_temp.path())
        .unwrap()
        .join("real-home");
    let link_home = fs::canonicalize(symlink_temp.path())
        .unwrap()
        .join("link-home");
    fs::create_dir_all(real_home.join(".cache/hf")).unwrap();
    fs::create_dir_all(real_home.join(".cargo/registry/src")).unwrap();
    std::os::unix::fs::symlink(&real_home, &link_home).unwrap();
    let prev_home = std::env::var_os("HOME");
    let prev_cargo = std::env::var_os("CARGO_HOME");
    let prev_rustup = std::env::var_os("RUSTUP_HOME");
    let real_layout = seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        &real_home,
    );
    crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
        .with(|value| *value.borrow_mut() = Some(real_layout));
    struct SymlinkHomeGuard {
        prev_home: Option<std::ffi::OsString>,
        prev_cargo: Option<std::ffi::OsString>,
        prev_rustup: Option<std::ffi::OsString>,
    }
    impl Drop for SymlinkHomeGuard {
        fn drop(&mut self) {
            crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
                .with(|value| *value.borrow_mut() = None);
            if let Some(prev) = self.prev_home.take() {
                std::env::set_var("HOME", prev);
            }
            if let Some(prev) = self.prev_cargo.take() {
                std::env::set_var("CARGO_HOME", prev);
            } else {
                std::env::remove_var("CARGO_HOME");
            }
            if let Some(prev) = self.prev_rustup.take() {
                std::env::set_var("RUSTUP_HOME", prev);
            } else {
                std::env::remove_var("RUSTUP_HOME");
            }
        }
    }
    let _symlink_home_guard = SymlinkHomeGuard {
        prev_home,
        prev_cargo,
        prev_rustup,
    };
    std::env::set_var("HOME", &link_home);
    std::env::set_var("CARGO_HOME", link_home.join(".cargo"));
    std::env::set_var("RUSTUP_HOME", link_home.join(".rustup"));
    let symlink_chat = opened_workspace_chat(&repository, 1226);
    store
        .write_path_access(
            &symlink_chat.identity,
            &crate::ChatPathAccess {
                grants: vec![
                    crate::PathGrant {
                        path: real_home.join(".cache/hf"),
                        kind: crate::PathKind::Directory,
                        access: crate::PathAccess::Read,
                        granted_by: crate::PathGrantSetter::Person,
                    },
                    crate::PathGrant {
                        path: real_home.join(".cargo"),
                        kind: crate::PathKind::Directory,
                        access: crate::PathAccess::Read,
                        granted_by: crate::PathGrantSetter::Person,
                    },
                ],
            },
        )
        .unwrap();
    let symlink_broker = ChatBuildBroker::start_fenced(&symlink_chat, 1226, &store).unwrap();
    let symlink_cmd = symlink_chat
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            1226,
            AgentModel::CodexSol,
            symlink_broker.access(),
            None,
        )
        .unwrap();
    drop(_symlink_home_guard);
    let symlink_bwrap = mount_destinations(&symlink_cmd.prepared_arguments());
    assert!(
        !symlink_bwrap
            .iter()
            .any(|(_, place)| place == &real_home.join(".cache/hf")),
        "grant below symlinked HOME's ~/.cache must not be handed to Bubblewrap: {symlink_bwrap:?}"
    );
    let symlink_plan = assembly_plan(&symlink_cmd);
    let symlink_agent_cache = fs::canonicalize(
        symlink_chat
            .private_store(
                seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::AgentCache,
            )
            .unwrap()
            .join(&symlink_chat.identity),
    )
    .unwrap();
    assert!(
        symlink_plan.iter().any(|entry| {
            entry.folder == symlink_agent_cache
                && entry.place == Path::new("hf")
                && entry.source == real_home.join(".cache/hf")
        }),
        "grant below symlinked HOME's ~/.cache must be in the assembly plan: {symlink_plan:?}"
    );
    let (_, symlink_payload) = bubblewrap_options_and_payload(&symlink_cmd);
    let checked_count: usize = symlink_payload[4].to_str().unwrap().parse().unwrap();
    let checked_places: Vec<PathBuf> = symlink_payload[5..5 + 2 * checked_count]
        .chunks(2)
        .map(|pair| PathBuf::from(&pair[0]))
        .collect();
    assert!(
        !checked_places
            .iter()
            .any(|place| place == &link_home.join(".cargo/registry/src")),
        "sharing resolved ~/.cargo must drop named ~/.cargo/registry/src from checked places: {checked_places:?}"
    );
    assert!(
        checked_places.contains(&real_home.join(".cargo")),
        "shared resolved ~/.cargo must be checked: {checked_places:?}"
    );
}

const SHARED_FONT_LOADER_PROBE_ENV: &str = "SEEDDESK_TEST_SHARED_FONT_PROBE";

struct SharedFontDirectoryGuard;

impl SharedFontDirectoryGuard {
    fn set(value: Option<PathBuf>) -> Self {
        crate::workspace::sandbox::TEST_SHARED_FONT_DIRECTORY
            .with(|slot| *slot.borrow_mut() = Some(value));
        Self
    }
}

impl Drop for SharedFontDirectoryGuard {
    fn drop(&mut self) {
        crate::workspace::sandbox::TEST_SHARED_FONT_DIRECTORY
            .with(|slot| *slot.borrow_mut() = None);
    }
}

/// Child entry point re-exec'd inside `sandboxed_agent_command` to prove
/// `seeddesk_ui::text_layout::fonts` loads the shared CJK face from inherited
/// `SEEDDESK_FONT_DIRECTORY` without custom env overrides or debug checkout fallback.
#[test]
fn shared_font_loader_probe_inside_agent_sandbox() {
    use seeddesk_ui::text_layout::{fonts, shape_line, Direction, FaceId, FontFace};
    if std::env::var_os(SHARED_FONT_LOADER_PROBE_ENV).is_none() {
        assert_eq!(
            super::sandbox::SANDBOX_SHARED_FONTS_PATH,
            "/run/seeddesk/fonts"
        );
        return;
    }
    assert_eq!(
        std::env::var_os(fonts::FONT_DIRECTORY_ENV),
        Some(std::ffi::OsString::from(
            super::sandbox::SANDBOX_SHARED_FONTS_PATH
        ))
    );
    assert!(
        std::env::var_os(fonts::WITHOUT_SEEDDESK_TEST_ENV).is_some(),
        "probe must disable the checked-test checkout fallback"
    );
    let cjk = fonts::face(fonts::CJK).expect("shared CJK face loads from agent sandbox mount");
    assert_eq!(cjk.id, fonts::CJK);
    let mut faces = vec![FontFace::from_bytes(FaceId(1), fonts::sans_bytes(), 0).unwrap()];
    faces.extend(fonts::fallbacks());
    let line = shape_line("紅白", &faces, 24.0, Direction::Auto, None);
    assert_eq!(line.glyphs.len(), 2);
    assert!(
        line.glyphs
            .iter()
            .all(|glyph| glyph.face == fonts::CJK && glyph.glyph != 0),
        "CJK characters must shape through the mounted shared face: {:?}",
        line.glyphs
    );
}

#[test]
fn agent_sandbox_binds_shared_fonts_read_only_and_loads_real_cjk_face() {
    use seeddesk_ui::text_layout::fonts;

    let (_temporary, _repository, workspace) = create_workspace(1210);
    let home = tempfile::tempdir().unwrap();
    let layout = seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        home.path(),
    );
    seeddesk_core::runtime_installation::prepare_storage(&layout).unwrap();
    let host_fonts = layout
        .resolve(seeddesk_core::locations::ARTIFACT_DIRECTORY)
        .join(fonts::FONT_DIRECTORY);
    fs::create_dir_all(&host_fonts).unwrap();
    let source_cjk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../seeddesk-text/fonts/NotoSansCJKsc-Regular.otf");
    let host_cjk = host_fonts.join(fonts::CJK_INSTALLED);
    fs::copy(&source_cjk, &host_cjk).unwrap();
    let expected_cjk_len = fs::metadata(&host_cjk).unwrap().len();
    write_file(
        host_fonts.join(fonts::LOCALE_CATALOGS_INSTALLED),
        b"SeedDesk shared catalogs 2\n",
    );

    crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
        .with(|value| *value.borrow_mut() = Some(layout.clone()));
    struct RuntimeReset;
    impl Drop for RuntimeReset {
        fn drop(&mut self) {
            crate::workspace::sandbox::TEST_ACCOUNT_RUNTIME
                .with(|value| *value.borrow_mut() = None);
        }
    }
    let _runtime_reset = RuntimeReset;
    let _font_guard = SharedFontDirectoryGuard::set(Some(host_fonts.clone()));
    let broker = ChatBuildBroker::start(&workspace, 1210).unwrap();

    // The descriptor bind of the shared font directory must be verified inside
    // the sandbox just like every other descriptor-bound directory.
    let checked_cmd = agent_true_cmd(&workspace, 1210, &broker);
    let below = [
        workspace.directory.as_path(),
        workspace.path.as_path(),
        workspace.private_git_directory.as_path(),
    ];
    let descriptor_binds = assert_held_binds_are_checked(&checked_cmd, &below, &["/usr/bin/true"]);
    assert!(
        descriptor_binds.iter().any(|(flag, destination, _)| {
            flag == "--ro-bind-fd"
                && destination == Path::new(super::sandbox::SANDBOX_SHARED_FONTS_PATH)
        }),
        "agent sandbox must bind shared fonts read-only by descriptor: {descriptor_binds:?}"
    );
    assert_eq!(
        cmd_env(&checked_cmd, fonts::FONT_DIRECTORY_ENV).as_deref(),
        Some(std::ffi::OsStr::new(
            super::sandbox::SANDBOX_SHARED_FONTS_PATH
        ))
    );

    let probe_script = r#"import errno, os, pathlib, sys
host_fonts = pathlib.Path(sys.argv[1])
expected_len = int(sys.argv[2])
font_dir = pathlib.Path(os.environ['SEEDDESK_FONT_DIRECTORY'])
assert font_dir.as_posix() == '/run/seeddesk/fonts', font_dir
assert not host_fonts.exists(), f'host runtime fonts leaked: {host_fonts}'
cjk = font_dir / 'cjk.otf'
assert not cjk.is_symlink() and cjk.is_file(), cjk
assert cjk.stat().st_size == expected_len, (cjk.stat().st_size, expected_len)
assert (font_dir / 'catalogs.json').read_bytes().startswith(b'SeedDesk shared catalogs 2\n')
for target in (font_dir / 'injected', cjk):
    try:
        target.write_bytes(b'injected') # atomic-write: exempt negative security probe must attempt an in-place write and assert its refusal
    except OSError as error:
        assert error.errno == errno.EROFS, (target, error)
    else:
        raise AssertionError(target)
"#;
    let probe_args = vec![
        "-c".to_owned(),
        probe_script.to_owned(),
        host_fonts.display().to_string(),
        expected_cjk_len.to_string(),
    ];
    for model in offered_backend_representatives() {
        let output = workspace
            .sandboxed_agent_command(
                Path::new("/usr/bin/python3"),
                &probe_args,
                1210,
                model,
                broker.access(),
                None,
            )
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{:?}: {}",
            model.backend(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let loader_args = vec![
        "--exact".to_owned(),
        "workspace::sandbox_tests::shared_font_loader_probe_inside_agent_sandbox".to_owned(),
        "--nocapture".to_owned(),
        "--test-threads=1".to_owned(),
    ];
    let mut loader_cmd = workspace
        .sandboxed_agent_command(
            &broker.access().client_path,
            &loader_args,
            1210,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap();
    loader_cmd
        .env(SHARED_FONT_LOADER_PROBE_ENV, "1")
        .env(fonts::WITHOUT_SEEDDESK_TEST_ENV, "1");
    let loader_output = loader_cmd.output().unwrap();
    assert!(
        loader_output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&loader_output.stdout),
        String::from_utf8_lossy(&loader_output.stderr)
    );

    // Replacing cjk.otf with a regular file of the wrong size must still be
    // rejected by fonts.rs's length/fingerprint checks inside the sandbox.
    write_file(&host_cjk, b"truncated-cjk-bytes");
    let mut damaged_cmd = workspace
        .sandboxed_agent_command(
            &broker.access().client_path,
            &loader_args,
            1210,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap();
    damaged_cmd
        .env(SHARED_FONT_LOADER_PROBE_ENV, "1")
        .env(fonts::WITHOUT_SEEDDESK_TEST_ENV, "1");
    let damaged_output = damaged_cmd.output().unwrap();
    assert!(
        !damaged_output.status.success(),
        "damaged cjk.otf must still fail fonts.rs validation inside the sandbox"
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&damaged_output.stdout),
        String::from_utf8_lossy(&damaged_output.stderr)
    );
    assert!(
        combined.contains("The shared CJK font is missing or damaged")
            && combined.contains("/run/seeddesk/fonts/cjk.otf"),
        "expected fonts.rs regular-file/length failure on /run/seeddesk/fonts/cjk.otf: {combined}"
    );
}

#[test]
fn agent_sandbox_removes_missing_or_invalid_shared_fonts_and_builds_never_inherit_them() {
    use seeddesk_ui::text_layout::fonts;

    let (_temporary, repository, workspace) = create_workspace(1211);
    let fixtures = tempfile::tempdir().unwrap();
    let valid_fonts = fixtures.path().join("valid-fonts");
    write_file(valid_fonts.join(fonts::CJK_INSTALLED), b"fixture-cjk");
    let missing_fonts = fixtures.path().join("absent-fonts");
    let empty_fonts = fixtures.path().join("empty-fonts");
    fs::create_dir_all(&empty_fonts).unwrap();
    let symlink_cjk_dir = fixtures.path().join("symlink-cjk-fonts");
    fs::create_dir_all(&symlink_cjk_dir).unwrap();
    std::os::unix::fs::symlink(
        valid_fonts.join(fonts::CJK_INSTALLED),
        symlink_cjk_dir.join(fonts::CJK_INSTALLED),
    )
    .unwrap();
    let symlink_fonts_dir = fixtures.path().join("symlink-fonts-dir");
    std::os::unix::fs::symlink(&valid_fonts, &symlink_fonts_dir).unwrap();

    let broker = ChatBuildBroker::start(&workspace, 1211).unwrap();
    let absent_probe = vec![
        "-c".to_owned(),
        "import os, pathlib; assert 'SEEDDESK_FONT_DIRECTORY' not in os.environ; assert not pathlib.Path('/run/seeddesk/fonts').exists()".to_owned(),
    ];

    for (label, host_value, expect_open_err) in [
        ("unset", None, false),
        ("missing directory", Some(missing_fonts), true),
        ("directory without cjk.otf", Some(empty_fonts), true),
        ("symlink cjk.otf", Some(symlink_cjk_dir), true),
        ("symlink directory", Some(symlink_fonts_dir), true),
    ] {
        let _guard = SharedFontDirectoryGuard::set(host_value);
        assert_eq!(
            super::sandbox::open_shared_fonts_directory().is_err(),
            expect_open_err,
            "{label}"
        );
        let mut command = workspace
            .sandboxed_agent_command(
                Path::new("/usr/bin/python3"),
                &absent_probe,
                1211,
                AgentModel::CodexSol,
                broker.access(),
                None,
            )
            .unwrap();
        assert_eq!(
            cmd_env_entry(&command, fonts::FONT_DIRECTORY_ENV),
            Some(None),
            "{label}: agent sandbox must explicitly clear SEEDDESK_FONT_DIRECTORY"
        );
        assert!(
            !cmd_has_arg(
                &command,
                Path::new(super::sandbox::SANDBOX_SHARED_FONTS_PATH)
            ),
            "{label}: agent sandbox must not mount /run/seeddesk/fonts"
        );
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Brokered builds, gates, diagnostics and Quarantine sandboxes never
    // receive the host's shared font mount even when it is valid.
    let _valid_guard = SharedFontDirectoryGuard::set(Some(valid_fonts));
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let command = build_helper_true_cmd(&workspace, 1211, resources);
        assert!(
            cmd_env(&command, fonts::FONT_DIRECTORY_ENV).is_none(),
            "{resources:?} must not set SEEDDESK_FONT_DIRECTORY"
        );
        assert!(
            !cmd_has_arg(
                &command,
                Path::new(super::sandbox::SANDBOX_SHARED_FONTS_PATH)
            ),
            "{resources:?} must not mount /run/seeddesk/fonts"
        );
    }

    let (_, branch, commit) = ChatWorkspace::canonical_base(&repository).unwrap();
    let store = crate::ChatStore::open(&repository).unwrap();
    let quarantine_id = "8".repeat(32);
    let quarantine_ws = ChatWorkspace::create_workspace_with_identity(
        &repository,
        1212,
        &quarantine_id,
        &branch,
        &commit,
        None,
    )
    .unwrap();
    store
        .write_quarantine_record(
            &quarantine_id,
            &crate::store::QuarantineRecord {
                schema: 1,
                role: crate::store::QuarantineRole::CodeReview,
                source: crate::store::QuarantineSource::GitHubPullRequest {
                    repository: "example/repo".into(),
                    number: 9,
                    url: "https://github.com/example/repo/pull/9".into(),
                    head_sha: "c".repeat(40),
                    base_sha: "d".repeat(40),
                    fetched_unix_ms: 100,
                },
                bundle_id: "5".repeat(32),
                review_group_id: None,
                model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
                created_unix_ms: 100,
            },
        )
        .unwrap();
    let quarantine_broker = ChatBuildBroker::start(&quarantine_ws, 1212).unwrap();
    let egress_socket = fixtures.path().join("quarantine-egress.sock");
    let _egress = std::os::unix::net::UnixListener::bind(&egress_socket).unwrap();
    let quarantine_cmd = quarantine_ws
        .sandboxed_agent_command_with_provider_state_and_egress(
            Path::new("/usr/bin/true"),
            &[],
            1212,
            AgentModel::CodexSol,
            quarantine_broker.access(),
            None,
            None,
            Some(egress_socket.as_path()),
            &[],
        )
        .unwrap();
    assert!(
        cmd_env(&quarantine_cmd, fonts::FONT_DIRECTORY_ENV).is_none(),
        "Quarantine sandbox must not set SEEDDESK_FONT_DIRECTORY"
    );
    assert!(
        !cmd_has_arg(
            &quarantine_cmd,
            Path::new(super::sandbox::SANDBOX_SHARED_FONTS_PATH)
        ),
        "Quarantine sandbox must not mount /run/seeddesk/fonts"
    );
}

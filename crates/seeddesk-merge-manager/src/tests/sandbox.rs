use super::*;
use seeddesk_core::rust_toolchain_selector::{select_rustup, selector_candidates, RUSTUP_SELECTOR};

#[test]
fn trusted_cargo_ignores_project_configuration_and_selectors() {
    let project = setup_plain_cargo_project(
        "[package]\nname = \"seeddesk-config-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    let cargo_configuration = project.path().join(".cargo");
    fs::create_dir_all(&cargo_configuration).unwrap();
    let trusted_cargo = project.path().join("scripts/cargo.sh");

    let wrapper_marker = project.path().join("wrapper-ran");
    let runner_marker = project.path().join("runner-ran");
    let wrapper = project.path().join("project-rustc-wrapper");
    let runner = project.path().join("project-runner");
    for (program, marker) in [(&wrapper, &wrapper_marker), (&runner, &runner_marker)] {
        assert!(!marker.as_os_str().as_bytes().contains(&b'\''));
        write_executable_script(
            program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' invoked >> '{}'\nexec \"$@\"\n", // atomic-write: exempt only its absence is tested, after cargo exited
                marker.display()
            ),
            0o700,
        );
    }

    let wrapper_toml =
        serde_json::to_string(wrapper.to_str().expect("temporary path is UTF-8")).unwrap();
    let runner_toml =
        serde_json::to_string(runner.to_str().expect("temporary path is UTF-8")).unwrap();
    seeddesk_atomic_file::write(
        cargo_configuration.join("config.toml"),
        format!(
            "[build]\nrustc-wrapper = {wrapper_toml}\n\
             [target.'cfg(unix)']\nrunner = [{runner_toml}]\n"
        ),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        project.path().join("src/lib.rs"),
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn probe() {}\n}\n",
    )
    .unwrap();

    // A channel instead of an exact release would let the compiler change
    // without the commit changing, so the wrapper refuses to build at all.
    seeddesk_atomic_file::write(
        project.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"nightly\"\n",
    )
    .unwrap();
    let refused = Command::new("/bin/sh")
        .arg(&trusted_cargo)
        .arg("version")
        .current_dir(project.path())
        .env("CARGO_HOME", &cargo_configuration)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("names no exact Rust release"),
        "a channel pin was not refused: {}",
        String::from_utf8_lossy(&refused.stderr)
    );

    let pin = fs::read_to_string(repository_root().join("rust-toolchain.toml")).unwrap();
    let release = pin
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .expect("the repository pins one exact release")
        .to_owned();
    seeddesk_atomic_file::write(project.path().join("rust-toolchain.toml"), &pin).unwrap();
    // The same selection the manager makes; the protected walk itself is
    // tested beside the selector, and this sandbox's `/` is not root's.
    let pinned_version = select_rustup(&selector_candidates(RUSTUP_SELECTOR).unwrap(), |_| Ok(()))
        .unwrap()
        .command()
        .args(["run", &release, "cargo", "--version"])
        .current_dir("/")
        .output()
        .unwrap();
    assert!(pinned_version.status.success());
    let helper_version = Command::new("/bin/sh")
        .arg(&trusted_cargo)
        .arg("version")
        .current_dir(project.path())
        .env("CARGO_HOME", &cargo_configuration)
        .env("RUSTUP_TOOLCHAIN", "nightly")
        .output()
        .unwrap();
    assert_eq!(
        helper_version.stdout,
        pinned_version.stdout,
        "the helper did not select the release the checkout pins: {}",
        String::from_utf8_lossy(&helper_version.stderr)
    );

    let output = Command::new("/bin/sh")
        .arg(&trusted_cargo)
        .args(["test", "--quiet"])
        .current_dir(project.path())
        .env("CARGO_HOME", &cargo_configuration)
        .env("RUSTUP_TOOLCHAIN", "nightly")
        .env("RUSTC_WRAPPER", &wrapper)
        .env("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER", &runner)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "trusted Cargo failed: stdout={}; stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !wrapper_marker.exists(),
        "repository or environment rustc-wrapper executed"
    );
    assert!(
        !runner_marker.exists(),
        "repository or environment runner executed"
    );
}

#[test]
fn plain_cargo_fixture_carries_new_script_dependencies_and_their_data() {
    let source = TempDir::new().unwrap();
    let copied = TempDir::new().unwrap();
    let package = source.path().join("fixture_package");
    fs::create_dir(&package).unwrap();
    seeddesk_atomic_file::write(package.join("__init__.py"), "").unwrap();
    seeddesk_atomic_file::write(
        source.path().join("fixture_entry.py"),
        "from fixture_package.future_helper import message\nprint(message())\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        package.join("future_helper.py"),
        "from pathlib import Path\ndef message():\n    return Path(__file__).with_name('value.txt').read_text()\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(package.join("value.txt"), "copied helper and data").unwrap();
    copy_plain_cargo_script_bundle(source.path(), copied.path());

    let output = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-B",
            "-c",
            "import sys; sys.path.insert(0, sys.argv[1]); import fixture_entry",
        ])
        .arg(copied.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"copied helper and data\n");
}

#[test]
fn gates_do_not_bypass_the_trusted_cargo_wrapper() {
    let root = repository_root();
    let mut paths = vec![root.join("Makefile")];
    for entry in fs::read_dir(root.join("scripts")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension() == Some(OsStr::new("sh"))
            && path.file_name() != Some(OsStr::new("cargo.sh"))
        {
            paths.push(path);
        }
    }
    for path in paths {
        let source = fs::read_to_string(&path).unwrap();
        for (index, line) in source.lines().enumerate() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for word in line.split_ascii_whitespace() {
                let command = word.trim_matches(|character: char| {
                    !character.is_ascii_alphanumeric()
                        && !matches!(character, '-' | '_' | '/' | '.')
                });
                assert!(
                    command != "cargo"
                        && !command.ends_with("/cargo")
                        && command != "rustup"
                        && !command.ends_with("/rustup"),
                    "{}:{} bypasses scripts/cargo.sh with {command}",
                    path.display(),
                    index + 1
                );
            }
        }
    }
}

#[test]
fn managed_controller_commands_receive_the_verified_project_mask_root() {
    let fixture = TestManagerFixture::new();

    let output = run_managed_command(
        &fixture.shared,
        fixture.repo(),
        Path::new("/usr/bin/env"),
        Vec::<OsString>::new(),
        "managed environment probe",
    )
    .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.lines().any(|line| {
        line == format!(
            "SEEDDESK_PROJECT_ROOT={}",
            fixture.paths().repository_root.display()
        )
    }));
    assert!(output
        .stdout
        .lines()
        .any(|line| line == "HOME=/nonexistent"));
}

#[test]
fn validation_sandbox_exposes_only_the_exact_vm_lock_as_writable_git_metadata() {
    require_bwrap();
    let (repository, _base_oid, paths) = scratch_paths_fixture();
    fs::create_dir_all(paths.scratch_worktree.join("tests/vm/cache")).unwrap();
    fs::create_dir_all(repository.path().join("tests/vm/cache")).unwrap();
    let vm_lock = ensure_vm_acceptance_lock(&paths).unwrap();
    seeddesk_atomic_file::write(&vm_lock, "must be truncated through the sandbox\n").unwrap();
    let proof_store = ensure_proof_store(&paths).unwrap();
    let proof_probe = proof_store.join("proof-probe");
    seeddesk_atomic_file::write(&proof_probe, "a proof only SDScheduler may write\n").unwrap();
    let tree_check_cache = ensure_tree_check_cache(&paths).unwrap();
    let tree_check_probe = tree_check_cache.join("memo-probe");
    seeddesk_atomic_file::write(&tree_check_probe, "a tree-check memo cache entry\n").unwrap();
    let cache =
        seeddesk_core::sandbox::compiler_cache_directory(&paths.git_common_directory).unwrap();
    let cache_probe = cache.join("library-probe");
    seeddesk_atomic_file::write(&cache_probe, "must be shared by the validation sandbox\n")
        .unwrap();

    let public_cache = crate::sandbox::dependency_record_cache_directory().unwrap();
    let public_probe = tempfile::NamedTempFile::new_in(public_cache).unwrap();
    seeddesk_atomic_file::write(public_probe.path(), "shared public record").unwrap();
    let build_cache = crate::sandbox::shared_build_cache_directory().unwrap();
    let build_cache_probe = tempfile::NamedTempFile::new_in(build_cache).unwrap();
    seeddesk_atomic_file::write(build_cache_probe.path(), "shared crate archive").unwrap();

    let mut command = validation_bwrap_command(&paths, Some(&vm_lock), &proof_store);
    // Plain files stand in for SDScheduler's two sockets after the sandbox was
    // configured: the admin socket stays hidden, while a main socket that
    // appears in the sandbox socket folder later is found at the usual path.
    let admin_socket =
        seeddesk_workflow::sdscheduler_ipc::repo_admin_socket_path(&paths.shared_state_directory);
    let main_socket =
        seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&paths.shared_state_directory);
    let sandbox_socket =
        seeddesk_workflow::sdscheduler_ipc::repo_sandbox_socket_path(&paths.shared_state_directory);
    for socket in [&admin_socket, &sandbox_socket] {
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(socket, "a socket's stand-in").unwrap();
    }
    let arguments = command_args(&command);
    assert!(has_arg_sequence(
        &arguments,
        &[OsStr::new("--dev"), OsStr::new("/dev")]
    ));
    assert!(has_arg_sequence(
        &arguments,
        &[
            OsStr::new("--setenv"),
            OsStr::new("SEEDDESK_COMPILER_CACHE"),
            cache.as_os_str(),
        ]
    ));
    assert!(bwrap_binds(
        &arguments,
        "--ro-bind",
        &proof_store,
        &proof_store
    ));
    assert!(bwrap_binds(
        &arguments,
        "--bind",
        &tree_check_cache,
        &tree_check_cache
    ));
    assert!(!bwrap_binds(
        &arguments,
        "--dev-bind",
        Path::new("/dev"),
        Path::new("/dev")
    ));
    if fs::symlink_metadata("/dev/kvm").is_ok_and(|metadata| metadata.file_type().is_char_device())
    {
        assert!(bwrap_binds(
            &arguments,
            "--dev-bind",
            Path::new("/dev/kvm"),
            Path::new("/dev/kvm")
        ));
    }
    command
        .arg("--")
        .arg("/bin/sh")
        .args([
            "-c",
            "test -e \"$1\" && exit 41; test -e \"$2\" || exit 43; shift 2; exec /usr/bin/truncate --size 0 \"$@\"",
            "probe",
        ])
        .arg(&admin_socket)
        .arg(&main_socket)
        .arg(&vm_lock)
        .arg(&cache_probe)
        .arg(public_probe.path())
        .arg(build_cache_probe.path())
        .arg(&tree_check_probe)
        .stdin(Stdio::null());
    let status = command.status().unwrap();
    assert_eq!(
        status.code(),
        Some(0),
        "41: candidate code sees SDScheduler's admin socket; 43: a main socket appearing in the sandbox folder after configuration is not found at the usual path"
    );
    assert_eq!(fs::metadata(&vm_lock).unwrap().len(), 0);
    assert_eq!(fs::metadata(&cache_probe).unwrap().len(), 0);
    assert_eq!(fs::metadata(public_probe.path()).unwrap().len(), 0);
    assert_eq!(fs::metadata(build_cache_probe.path()).unwrap().len(), 0);
    assert_eq!(fs::metadata(&tree_check_probe).unwrap().len(), 0);

    // Proof store must be read-only inside the validation sandbox: writes fail
    // with EROFS and leave host proofs untouched.
    let mut ro_check = validation_bwrap_command(&paths, Some(&vm_lock), &proof_store);
    let ro_status = ro_check
        .arg("--")
        .arg("/usr/bin/truncate")
        .args(["--size", "0"])
        .arg(&proof_probe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(
        !ro_status.success(),
        "proof store must reject writes in validation sandbox"
    );
    assert_eq!(
        fs::read_to_string(&proof_probe).unwrap(),
        "a proof only SDScheduler may write\n"
    );
}

/// Validation exposes the delegated background cgroup writable only once delegated (otherwise the
/// pool reads process-tree memory).
/// It always keeps the host's cgroup namespace, without which the kernel refuses to move a job into
/// its cgroup.
#[test]
fn a_validation_is_shown_the_delegated_background_group_and_keeps_the_hosts_cgroup_namespace() {
    let fixture = TestManagerFixture::builder().scratch().build();
    let cgroups = TempDir::new().unwrap();
    let group = cgroups.path().join("seeddesk-background-work.service");
    TEST_BACKGROUND_WORK_GROUP.with(|stand_in| *stand_in.borrow_mut() = Some(group.clone()));
    struct ResetBackgroundGroup;
    impl Drop for ResetBackgroundGroup {
        fn drop(&mut self) {
            TEST_BACKGROUND_WORK_GROUP.with(|stand_in| *stand_in.borrow_mut() = None);
        }
    }
    let _reset = ResetBackgroundGroup;
    let validation = || {
        configured_validation_command(
            &fixture.shared,
            None,
            &ValidationRepositories::prepare(fixture.paths(), &[]),
            &fixture.base_oid,
            Path::new("/bin/true"),
            &[],
        )
        .unwrap()
    };
    let binds = |command: &Command| bwrap_binds(&command_args(command), "--bind", &group, &group);
    let named = |command: &Command| {
        command_env_value(command, TEST_WORKER_CGROUP_ENV).map(OsStr::to_os_string)
    };
    let keeps_the_hosts_cgroup_namespace = |command: &Command| {
        let arguments = command_args(command);
        !arguments.iter().any(|argument| {
            argument == "--unshare-all"
                || argument.to_string_lossy().starts_with("--unshare-cgroup")
        }) && UNSHARE_ALL_BUT_CGROUP
            .iter()
            .chain(&["--share-net"])
            .all(|namespace| arguments.iter().any(|argument| argument == namespace))
    };

    for state in ["missing", "not delegated"] {
        if state == "not delegated" {
            // The group exists, but its children have no memory accounting
            // of their own, as before the controller delegates it.
            fs::create_dir(&group).unwrap();
            seeddesk_atomic_file::write(group.join("cgroup.procs"), "").unwrap();
            seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu io\n").unwrap();
        }
        let command = validation();
        assert!(!binds(&command), "a {state} group is shown");
        assert_eq!(named(&command), None, "a {state} group is named");
        assert!(keeps_the_hosts_cgroup_namespace(&command), "{state}");
    }

    seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu io memory\n").unwrap();
    let command = validation();
    assert!(binds(&command));
    assert_eq!(named(&command), Some(group.clone().into_os_string()));
    assert!(keeps_the_hosts_cgroup_namespace(&command));
}

/// Keeping the cgroup namespace is the one thing a validation's sandbox gives
/// up less than `--unshare-all`: every other namespace it shares with its
/// launcher exactly when `--unshare-all` would, the network one included.
#[test]
fn a_validation_unshares_everything_unshare_all_does_but_the_cgroup_namespace() {
    require_bwrap();
    const NAMESPACES: [&str; 7] = ["cgroup", "ipc", "mnt", "net", "pid", "user", "uts"];
    let shared_with_launcher = |keep_cgroup_namespace: bool| {
        let mut command = Command::new(BWRAP_PATH);
        configure_bwrap_base(&mut command, true, false, keep_cgroup_namespace).unwrap();
        let output = command
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg("for namespace in \"$@\"; do readlink \"/proc/self/ns/$namespace\"; done")
            .arg("namespaces")
            .args(NAMESPACES)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let inside = String::from_utf8(output.stdout).unwrap();
        let inside = inside.lines().collect::<Vec<_>>();
        assert_eq!(inside.len(), NAMESPACES.len(), "{inside:?}");
        NAMESPACES
            .iter()
            .zip(inside)
            .map(|(namespace, identity)| {
                let launcher = fs::read_link(format!("/proc/self/ns/{namespace}")).unwrap();
                (*namespace, launcher == Path::new(identity))
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let everything = shared_with_launcher(false);
    let validation = shared_with_launcher(true);
    assert!(
        validation["cgroup"],
        "a validation keeps its launcher's cgroup namespace"
    );
    for namespace in NAMESPACES
        .into_iter()
        .filter(|namespace| *namespace != "cgroup")
    {
        assert_eq!(
            validation[namespace], everything[namespace],
            "the {namespace} namespace"
        );
    }
    assert!(validation["net"], "both keep the network");
    assert!(!validation["pid"] && !validation["ipc"] && !validation["uts"]);
}

/// Hides SDScheduler's entire admin folder (pre-created by the manager after exposing binds): bwrap
/// cannot mount tmpfs on a missing path under a read-only view,
/// and masking only the socket file would miss fresh rebinds on SDScheduler restart.
#[test]
fn a_validation_hides_sdschedulers_admin_folder() {
    use seeddesk_workflow::sdscheduler_ipc::{
        repo_admin_socket_path, repo_socket_path, ADMIN_SOCKET_NAME, ADMIN_SUBDIRECTORY,
    };
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    let shared = &paths.shared_state_directory;
    assert_eq!(
        repo_admin_socket_path(shared),
        repo_socket_path(shared)
            .parent()
            .unwrap()
            .join(ADMIN_SUBDIRECTORY)
            .join(ADMIN_SOCKET_NAME),
        "the mask hides the folder SDScheduler binds its admin socket in"
    );
    let admin = repo_admin_socket_path(shared)
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(!admin.exists());
    let proof_store = ensure_proof_store(&paths).unwrap();

    let command = validation_bwrap_command(&paths, None, &proof_store);
    let metadata = fs::symlink_metadata(&admin).unwrap();
    assert!(metadata.file_type().is_dir(), "a real folder");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    let arguments = command_args(&command);
    let shown = bwrap_bind_position(
        &arguments,
        "--ro-bind",
        &paths.git_common_directory,
        &paths.git_common_directory,
    )
    .expect("the fixture repository lies below the test's home");
    let hidden = arguments
        .windows(2)
        .position(|pair| pair[0] == OsStr::new("--tmpfs") && pair[1] == admin.as_os_str())
        .expect("the admin folder is hidden");
    assert!(
        hidden > shown,
        "the mask comes after the bind that shows the folder: {arguments:?}"
    );

    // A folder that exists already is taken as it is.
    validation_bwrap_command(&paths, None, &proof_store);
}

#[test]
fn a_validation_hides_the_whole_shared_state() {
    use seeddesk_workflow::sdscheduler_ipc::{
        repo_admin_socket_path, repo_sandbox_socket_path, state_dir,
    };
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    let shared = &paths.shared_state_directory;
    let proof_store = ensure_proof_store(&paths).unwrap();
    let command = validation_bwrap_command(&paths, None, &proof_store);
    let arguments = command_args(&command);

    let common_shown = bwrap_bind_position(
        &arguments,
        "--ro-bind",
        &paths.git_common_directory,
        &paths.git_common_directory,
    )
    .expect("the fixture repository lies below the test's home");
    let shared_hidden = arguments
        .windows(2)
        .position(|pair| pair[0] == OsStr::new("--tmpfs") && pair[1] == shared.as_os_str())
        .expect("the whole shared state folder is hidden");
    assert!(
        shared_hidden > common_shown,
        "the shared state mask comes after the Git common directory bind: {arguments:?}"
    );

    let gate_history = shared.join(seeddesk_core::gate_history::RECORD_FILE_NAME);
    let tree_check_cache =
        shared.join(seeddesk_core::gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME);
    let compiler_cache =
        seeddesk_core::sandbox::compiler_cache_directory(&paths.git_common_directory).unwrap();
    let admin = repo_admin_socket_path(shared)
        .parent()
        .unwrap()
        .to_path_buf();
    let admin_hidden = arguments
        .windows(2)
        .position(|pair| pair[0] == OsStr::new("--tmpfs") && pair[1] == admin.as_os_str())
        .expect("the admin folder is hidden");
    for (label, position) in [
        (
            "scratch worktree",
            bwrap_bind_position(
                &arguments,
                "--bind",
                &paths.scratch_worktree,
                &paths.scratch_worktree,
            ),
        ),
        (
            "gate-history record",
            bwrap_bind_position(&arguments, "--bind", &gate_history, &gate_history),
        ),
        (
            "proof store",
            bwrap_bind_position(&arguments, "--ro-bind", &proof_store, &proof_store),
        ),
        (
            "tree-check cache",
            bwrap_bind_position(&arguments, "--bind", &tree_check_cache, &tree_check_cache),
        ),
        (
            "compiler cache",
            bwrap_bind_position(&arguments, "--bind", &compiler_cache, &compiler_cache),
        ),
        ("admin folder mask", Some(admin_hidden)),
    ] {
        let position = position.unwrap_or_else(|| panic!("missing {label}: {arguments:?}"));
        assert!(
            shared_hidden < position,
            "the shared state mask must precede {label}: {arguments:?}"
        );
    }

    let sandbox_dir = repo_sandbox_socket_path(shared)
        .parent()
        .unwrap()
        .to_path_buf();
    let sdscheduler_dir = state_dir(shared);
    let sandbox_bound =
        bwrap_bind_position(&arguments, "--ro-bind", &sandbox_dir, &sdscheduler_dir)
            .expect("SDScheduler's sandbox socket folder is bound at its state path");
    assert!(
        sandbox_bound > admin_hidden,
        "the sandbox socket folder bind must follow the admin mask: {arguments:?}"
    );

    let mutator_chats = shared.join("mutator-chats");
    let mut index = shared_hidden + 2;
    while index < arguments.len() {
        let arg = arguments[index].as_os_str();
        if arg == OsStr::new("--") {
            break;
        }
        if matches!(
            arg.to_str(),
            Some("--bind" | "--ro-bind" | "--bind-try" | "--ro-bind-try")
        ) {
            let source = Path::new(&arguments[index + 1]);
            let destination = Path::new(&arguments[index + 2]);
            assert_ne!(
                destination, shared,
                "nothing re-binds the shared state root after masking it: {arguments:?}"
            );
            assert!(
                !destination.starts_with(&mutator_chats),
                "nothing binds the chat store after masking shared state: {arguments:?}"
            );
            assert_ne!(
                source, sdscheduler_dir,
                "SDScheduler's full state folder is not bound in the normal case: {arguments:?}"
            );
            index += 3;
        } else {
            index += 1;
        }
    }
}

/// Every manager sandbox hides the control socket's whole directory; a mask over the socket file
/// itself would fall away as soon as a restarted manager unlinked it to bind a new one.
#[test]
fn every_manager_sandbox_hides_the_control_socket_as_a_directory() {
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    let proof_store = ensure_proof_store(&paths).unwrap();
    let _listener = UnixListener::bind(&paths.socket_path).unwrap();
    let chat_store_probe = paths
        .shared_state_directory
        .join("mutator-chats")
        .join("probe.owner");
    fs::create_dir_all(chat_store_probe.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&chat_store_probe, "host owner record").unwrap();

    let mut validation = validation_bwrap_command(&paths, None, &proof_store);
    let arguments = command_args(&validation);
    assert!(
        has_arg_sequence(
            &arguments,
            &[OsStr::new("--tmpfs"), paths.control_directory.as_os_str()]
        ),
        "the control directory is hidden whole: {arguments:?}"
    );
    assert!(
        !arguments
            .iter()
            .any(|argument| argument == paths.socket_path.as_os_str()),
        "no per-file mask stands in for the hidden directory: {arguments:?}"
    );

    require_bwrap();
    validation
        .arg("--")
        .arg("/bin/sh")
        .args([
            "-c",
            "test -e \"$1\" && exit 41; test -e \"$2\" && exit 43; test -e \"$3\" || exit 44; exit 42",
            "probe",
        ])
        .arg(&paths.socket_path)
        .arg(&chat_store_probe)
        .arg(&proof_store)
        .stdin(Stdio::null());
    let answer = retry_bwrap_namespace(|| match validation.status().unwrap().code() {
        Some(code @ 41..=44) => Some(code),
        _ => None,
    })
    .expect("the validation sandbox never reached its probe");
    assert_eq!(
        answer, 42,
        "41: candidate code sees the manager's control socket; 43: candidate code sees mutator-chats inside the hidden shared state; 44: candidate code does not see the bound-back proof store"
    );
}

/// Candidate builds and tests in the validation sandbox must neither read nor change the manager's
/// state folder
/// (its crates.io index records and date file), and must see the crate standing table only
/// read-only.
#[test]
fn the_validation_sandbox_neither_shows_nor_changes_the_managers_state() {
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    let proof_store = ensure_proof_store(&paths).unwrap();
    let records = paths.state_directory.join("dependency-records");
    fs::create_dir_all(&records).unwrap();
    fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = records.join("marker");
    let dates = paths.state_directory.join("dependency-dates.json");
    seeddesk_atomic_file::write(&marker, b"the judge's own index record").unwrap();
    seeddesk_atomic_file::write(&dates, b"{\"schema\":2}").unwrap();
    let table = crate::sandbox::crate_standing_table_directory().unwrap();

    let mut validation = validation_bwrap_command(&paths, None, &proof_store);
    let arguments = command_args(&validation);
    let hidden = arguments
        .windows(2)
        .position(|pair| {
            pair[0] == OsStr::new("--tmpfs") && pair[1] == paths.state_directory.as_os_str()
        })
        .expect("the manager's state folder is hidden under a tmpfs");
    for argument in &arguments[hidden + 2..] {
        let argument = Path::new(argument);
        assert_ne!(argument, dates, "{arguments:?}");
        assert!(!argument.starts_with(&records), "{arguments:?}");
        if argument.starts_with(&paths.state_directory) {
            assert!(
                argument.starts_with(&paths.scratch_worktree),
                "only the candidate's own checkout comes back into view: {argument:?} in {arguments:?}"
            );
        }
    }
    let bound = arguments
        .windows(3)
        .position(|triple| {
            triple[0] == OsStr::new("--ro-bind")
                && triple[1] == table.as_os_str()
                && triple[2] == table.as_os_str()
        })
        .expect("the crate standing table is bound read-only");
    assert!(bound > hidden, "{arguments:?}");

    require_bwrap();
    validation
        .arg("--")
        .arg("/bin/sh")
        .args([
            "-c",
            "for p in \"$1/dependency-records/marker\" \"$1/dependency-dates.json\"; do test -e \"$p\" && exit 41; done; \
             mkdir -p \"$1/dependency-records\" && touch \"$1/dependency-records/written-by-candidate\"; \
             rm -f \"$1/dependency-dates.json\"; \
             touch \"$2/written-by-candidate\" && exit 43; exit 42",
            "probe",
        ])
        .arg(&paths.state_directory)
        .arg(&table)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let answer = retry_bwrap_namespace(|| match validation.status().unwrap().code() {
        Some(code @ (41..=43)) => Some(code),
        _ => None,
    })
    .expect("the validation sandbox never reached its probe");
    assert_ne!(
        answer, 41,
        "candidate code must not see the judge's records"
    );
    assert_ne!(
        answer, 43,
        "candidate code must not write the crate standing table"
    );
    assert_eq!(answer, 42);

    assert_eq!(fs::read(&marker).unwrap(), b"the judge's own index record");
    assert_eq!(fs::read(&dates).unwrap(), b"{\"schema\":2}");
    assert!(!records.join("written-by-candidate").exists());
    assert!(!table.join("written-by-candidate").exists());
}

#[test]
fn manager_validation_refuses_account_runtime_writes_and_reads_performance() {
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    let home = tempfile::tempdir().unwrap();
    let (layout, _reset) = fixture_account_runtime(home.path());
    for relative in [
        "root-helpers/spawner/fixture",
        "root-helpers/spawner/rustup/toolchains/fixture/bin",
    ] {
        fs::create_dir_all(layout.private_root().join(relative)).unwrap();
    }
    seeddesk_atomic_file::write(
        layout
            .private_root()
            .join("root-helpers/spawner/fixture/seeddesk-spawner"),
        b"trusted helper",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        layout
            .private_root()
            .join("root-helpers/spawner/rustup/toolchains/fixture/bin/rustc"),
        b"trusted compiler",
    )
    .unwrap();
    let performance = layout
        .resolve(seeddesk_core::locations::PERFORMANCE_DIRECTORY)
        .join("fixture.json");
    seeddesk_atomic_file::write(&performance, b"readable performance").unwrap();
    let proofs = ensure_proof_store(&paths).unwrap();
    let mut command = validation_bwrap_command(&paths, None, &proofs);
    let output = command.args(["--", "/usr/bin/python3", "-c", "import errno,pathlib,sys; root=pathlib.Path(sys.argv[1]); perf=pathlib.Path(sys.argv[2]); assert perf.read_bytes()==b'readable performance'
for p in [root/'injected',perf,root/'root-helpers/spawner/fixture/seeddesk-spawner',root/'root-helpers/spawner/rustup/toolchains/fixture/bin/rustc']:
 try: p.parent.mkdir(parents=True,exist_ok=True); p.write_bytes(b'injected') # atomic-write: exempt negative security probe must attempt an in-place write and assert its refusal
 except OSError as e: assert e.errno==errno.EROFS, e
 else: raise AssertionError(p)"]).arg(layout.private_root()).arg(&performance).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&performance).unwrap(), b"readable performance");
    assert!(!layout.private_root().join("injected").exists());
}

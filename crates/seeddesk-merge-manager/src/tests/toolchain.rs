use super::*;
use seeddesk_core::rust_toolchain_selector::{
    select_rustup, selector_candidates, SelectorCandidate, RUSTUP_SELECTOR,
};
use seeddesk_core::system_executables::resolve_system_executable_candidates;

fn fixture() -> (tempfile::TempDir, ManagerPaths, ToolchainPin) {
    let (repository, _base, paths) = scratch_paths_fixture();
    let pin = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    (repository, paths, pin)
}

#[track_caller]
fn env_value(command: &Command, name: &str) -> OsString {
    command_env_value(command, name).unwrap().to_os_string()
}

#[test]
fn only_the_protected_toolchain_is_named_and_bound_read_only() {
    let (_repository, paths, pin) = fixture();
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    let mut command = Command::new("/usr/bin/bwrap");
    command.env_clear();
    configure_protected_toolchain(&mut command, &tools).unwrap();
    assert_eq!(
        env_value(&command, "RUSTUP_HOME"),
        tools.root.join("rustup")
    );
    assert_eq!(env_value(&command, "CARGO_HOME"), tools.root.join("cargo"));
    assert_eq!(env_value(&command, "RUSTUP_AUTO_INSTALL"), "0");
    assert_eq!(
        env_value(&command, "RUSTUP_TOOLCHAIN"),
        pin.channel.as_str()
    );
    let path = env::split_paths(&env_value(&command, "PATH")).collect::<Vec<_>>();
    assert_eq!(path[0], tools.bin);
    assert_eq!(
        &path[1..],
        env::split_paths(SYSTEM_PATH).collect::<Vec<_>>()
    );
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            OsStr::new("--ro-bind"),
            tools.root.as_os_str(),
            tools.root.as_os_str()
        ]
    );
    let mut home = Command::new("/usr/bin/bwrap");
    configure_validation_home(&mut home, &paths).unwrap();
    let args = command_args(&home);
    assert!(!args
        .iter()
        .any(|a| a.to_string_lossy().contains(".rustup")
            || a.to_string_lossy().contains(".cargo/bin")));
}

#[test]
fn missing_or_failed_install_never_returns_the_account_or_previous_compiler() {
    let (_repository, paths, mut pin) = fixture();
    assert!(selected_toolchain(&paths).is_err());
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    pin.channel = "100.0.0".into();
    let error = prepare_toolchain_with(&paths, &pin, |_, root| {
        fs::create_dir_all(root.join("rustup/toolchains/partial"))?;
        bail!("checksum failed")
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("checksum failed"));
    assert!(
        tools.bin.join("rustc").is_file(),
        "failed preparation preserves the previous install"
    );
    assert!(installed_toolchain(
        &pin_directory(&toolchain_store(&paths), &pin).unwrap(),
        &pin
    )
    .is_err());
    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"100.0.0\"\n",
    )
    .unwrap();
    let error = selected_toolchain(&paths).unwrap_err();
    assert!(format!("{error:#}").contains("no account toolchain is used"));
    assert_eq!(fs::read_dir(toolchain_store(&paths)).unwrap().count(), 1);
}

/// The candidate writes its pin, and every stage after its gate reads it
/// again: a pipe there fails the read at once instead of waiting for a writer
/// that never comes.
#[test]
fn a_pin_that_is_no_regular_file_is_refused_without_waiting() {
    let (_repository, paths, _pin) = fixture();
    let pin = paths.scratch_worktree.join("rust-toolchain.toml");
    fs::remove_file(&pin).unwrap();
    make_named_pipe(&pin);
    assert!(read_toolchain_pin(&paths.scratch_worktree).is_err());
    assert!(selected_toolchain(&paths).is_err());
}

#[test]
fn unchanged_pin_installs_once_and_changed_pin_keeps_only_itself() {
    let (_repository, paths, mut pin) = fixture();
    let original = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    prepare_toolchain_with(&paths, &pin, |_, _| {
        panic!("an unchanged pin must do no installation")
    })
    .unwrap();
    pin.channel = "100.0.0".into();
    let newest = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    assert!(!original.root.exists());
    assert!(newest.bin.join("rustc").is_file());
    let entries = fs::read_dir(toolchain_store(&paths))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(entries, [newest.root]);
}

#[test]
fn installer_uses_system_rustup_https_and_separate_homes() {
    let (_repository, paths, pin) = fixture();
    let root = toolchain_store(&paths).join("installation");
    let rustup = RustupSelector {
        path: "/usr/bin/rustup".into(),
        argv0: "/usr/bin/rustup".into(),
    };
    let command = toolchain_install_command(&rustup, &pin, &root);
    assert_eq!(command.get_program(), "/usr/bin/rustup");
    assert_eq!(env_value(&command, "HOME"), root);
    assert_eq!(env_value(&command, "RUSTUP_HOME"), root.join("rustup"));
    assert_eq!(env_value(&command, "CARGO_HOME"), root.join("cargo"));
    assert_eq!(
        env_value(&command, "RUSTUP_DIST_SERVER"),
        "https://static.rust-lang.org"
    );
    assert!(command_env_entry(&command, "LD_PRELOAD").is_none());
    let args = command_args(&command);
    assert!(args.iter().any(|arg| arg == "--no-self-update"));
    for component in ["clippy", "rustfmt", "llvm-tools"] {
        assert!(has_arg_sequence(
            &args,
            &[OsStr::new("--component"), OsStr::new(component)]
        ));
    }
}

fn candidate(path: impl AsRef<Path>, argv0: Option<&str>) -> SelectorCandidate {
    SelectorCandidate {
        path: path.as_ref().to_str().unwrap().to_owned(),
        argv0: argv0.map(str::to_owned),
    }
}

#[test]
fn the_compiled_in_selector_list_is_rustup_then_rustup_init_named_rustup() {
    assert_eq!(
        selector_candidates(RUSTUP_SELECTOR).unwrap(),
        [
            candidate("/usr/bin/rustup", None),
            candidate("/usr/bin/rustup-init", Some("rustup")),
        ]
    );
}

#[test]
fn a_selector_list_never_runs_a_candidate_under_another_name() {
    for text in [
        r#"{"schema":1,"candidates":[{"path":"/usr/bin/rustup-init"}]}"#,
        r#"{"schema":1,"candidates":[{"path":"/usr/bin/rustup-init","argv0":"rustup-init"}]}"#,
        r#"{"schema":1,"candidates":[{"path":"/usr/bin/../bin/rustup"}]}"#,
        r#"{"schema":1,"candidates":[{"path":"rustup"}]}"#,
        r#"{"schema":1,"candidates":[]}"#,
        r#"{"schema":2,"candidates":[{"path":"/usr/bin/rustup"}]}"#,
    ] {
        assert!(selector_candidates(text).is_err(), "{text} was accepted");
    }
}

#[test]
fn selection_takes_the_first_present_candidate_and_never_passes_an_unsafe_one() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("rustup");
    let second = directory.path().join("rustup-init");
    seeddesk_atomic_file::write(&second, "").unwrap();
    let candidates = [candidate(&first, None), candidate(&second, Some("rustup"))];
    assert_eq!(
        select_rustup(&candidates, |_| Ok(())).unwrap(),
        RustupSelector {
            path: second.clone(),
            argv0: "rustup".into()
        }
    );
    seeddesk_atomic_file::write(&first, "").unwrap();
    assert_eq!(
        select_rustup(&candidates, |_| Ok(())).unwrap(),
        RustupSelector {
            path: first.clone(),
            argv0: first.to_str().unwrap().into()
        }
    );
    let mut verified = Vec::new();
    assert!(select_rustup(&candidates, |path| {
        verified.push(path.to_path_buf());
        ensure!(path != first, "unsafe");
        Ok(())
    })
    .is_err());
    assert_eq!(
        verified,
        std::slice::from_ref(&first),
        "an unsafe first candidate refuses"
    );
    fs::remove_file(&first).unwrap();
    fs::remove_file(&second).unwrap();
    assert!(select_rustup(&candidates, |_| Ok(())).is_err());
}

#[test]
fn an_account_owned_selector_is_refused_by_the_system_walk() {
    // Everything below the temporary directory belongs to the account running
    // the test, which is never immutable root.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rustup");
    write_executable_script(&path, "#!/bin/sh\n", 0o755);
    assert!(select_rustup(&[candidate(&path, None)], |path| {
        resolve_system_executable_candidates(&[path.to_str().unwrap()], "Rust toolchain selector")
            .map(drop)
    })
    .is_err());
}

#[test]
fn a_selector_runs_under_its_argv0_never_its_own_name() {
    // `sh -c` with no further arguments reports its argv[0] as `$0`, so it
    // shows the name a multi-call rustup-init would dispatch on.
    let selector = RustupSelector {
        path: "/bin/sh".into(),
        argv0: "rustup".into(),
    };
    let output = selector
        .command()
        .args(["-c", r#"printf %s "$0""#])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"rustup");
}

#[test]
fn protected_toolchain_rejects_linked_or_incomplete_installations() {
    let (_repository, paths, pin) = fixture();
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    fs::remove_file(tools.bin.join("rustc")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/rustc", tools.bin.join("rustc")).unwrap();
    assert!(selected_toolchain(&paths).is_err());
    assert!(prepare_toolchain_with(&paths, &pin, |_, _| bail!("offline")).is_err());
}

#[test]
fn validation_cannot_write_the_compiler_or_reach_the_account_toolchain() {
    let (_repository, paths, pin) = fixture();
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    let proofs = ensure_proof_store(&paths).unwrap();
    let mut command = validation_bwrap_command(&paths, None, &proofs);
    command.env_clear();
    configure_protected_toolchain(&mut command, &tools).unwrap();
    command
        .args([
            "--",
            "/usr/bin/python3",
            "-I",
            "-c",
            r#"
import errno, os, pathlib, sys
compiler = pathlib.Path(sys.argv[1])
assert compiler.read_bytes()
try:
    descriptor = os.open(compiler, os.O_WRONLY | os.O_CLOEXEC)
except OSError as error:
    assert error.errno == errno.EROFS, error
else:
    os.close(descriptor)
    raise AssertionError('compiler was writable')
home = pathlib.Path(sys.argv[2])
assert not (home / '.rustup/toolchains').exists()
assert not (home / '.cargo/bin').exists()
"#,
        ])
        .arg(tools.bin.join("rustc"))
        .arg(env::var_os("HOME").unwrap());
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_cargo_wrapper_refuses_a_missing_protected_install() {
    let project = tempfile::TempDir::new().unwrap();
    fs::create_dir(project.path().join("scripts")).unwrap();
    fs::copy(
        repository_root().join("scripts/cargo.sh"),
        project.path().join("scripts/cargo.sh"),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        project.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        project.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\n",
    )
    .unwrap();
    let output = Command::new("/bin/sh")
        .arg(project.path().join("scripts/cargo.sh"))
        .arg("version")
        .env(
            "SEEDDESK_MERGE_TOOLCHAIN_ROOT",
            project.path().join("missing"),
        )
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("refusing to use the account toolchain"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_cargo_wrapper_keeps_the_protected_compiler_after_clearing_environment() {
    let (_repository, paths, pin) = fixture();
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    let host = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
    write_executable_script(
        &tools.bin.join("rustc"),
        format!(
            "#!/bin/sh\nprintf 'rustc {}\\nbinary: rustc\\ncommit-hash: fixture\\nhost: {}\\n'\n",
            pin.channel, host
        ),
        0o700,
    );
    write_executable_script(
        &tools.bin.join("cargo"),
        "#!/bin/sh\nprintf 'protected compiler home=%s marker=%s\\n' \"$RUSTUP_HOME\" \"$SEEDDESK_MERGE_TOOLCHAIN_ROOT\"\n",
        0o700,
    );
    let project = setup_plain_cargo_project("[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n");
    seeddesk_atomic_file::write(
        project.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\n",
    )
    .unwrap();
    let output = Command::new("/bin/sh")
        .arg(project.path().join("scripts/cargo.sh"))
        .arg("version")
        .env("SEEDDESK_MERGE_TOOLCHAIN_ROOT", &tools.root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!(
            "protected compiler home={} marker={}",
            tools.root.join("rustup").display(),
            tools.root.display()
        )
    );
}

#[test]
fn optional_targets_are_parsed_validated_sorted_and_deduplicated() {
    let (_repository, paths, pin) = fixture();
    assert!(pin.targets.is_empty());

    let write_and_read = |content: &str| {
        seeddesk_atomic_file::write(paths.scratch_worktree.join("rust-toolchain.toml"), content)
            .unwrap();
        read_toolchain_pin(&paths.scratch_worktree)
    };

    let empty = write_and_read(
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = []\n",
    )
    .unwrap();
    assert!(empty.targets.is_empty());

    let single = write_and_read(
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [\"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    assert_eq!(single.targets, ["wasm32-unknown-unknown"]);

    let multi = write_and_read(
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [\"wasm32-unknown-unknown\", \"x86_64-unknown-linux-gnu\", \"aarch64-unknown-linux-gnu\", \"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    assert_eq!(
        multi.targets,
        [
            "aarch64-unknown-linux-gnu",
            "wasm32-unknown-unknown",
            "x86_64-unknown-linux-gnu",
        ]
    );

    let max_len = "a".repeat(64);
    let boundary = write_and_read(&format!(
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [\"{max_len}\"]\n"
    ))
    .unwrap();
    assert_eq!(boundary.targets, [max_len]);

    let too_long = "a".repeat(65);
    for invalid in [
        "",
        "..",
        "-wasm32-unknown-unknown",
        "_wasm32-unknown-unknown",
        "Wasm32-unknown-unknown",
        "wasm32.unknown",
        "wasm32/unknown",
        "wasm32\\unknown",
        "wasm32\u{0000}unknown",
        "w\u{00e4}sm32-unknown-unknown",
        "wasm32 unknown",
        "all",
        too_long.as_str(),
    ] {
        let encoded = serde_json::to_string(invalid).unwrap();
        let error = write_and_read(&format!(
            "[toolchain]\nchannel = \"1.99.0\"\ntargets = [{encoded}]\n"
        ))
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("invalid target"),
            "unexpected error for {invalid:?}: {error:#}"
        );
    }

    for malformed in [
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = \"wasm32-unknown-unknown\"\n",
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [123]\n",
    ] {
        assert!(
            write_and_read(malformed).is_err(),
            "{malformed:?} was accepted"
        );
    }
}

#[test]
fn empty_targets_preserve_exact_pin_serialization_digest_and_legacy_receipt() {
    let (_repository, paths, pin_absent) = fixture();
    let store = toolchain_store(&paths);

    // Byte-for-byte identical serialization to pins from before `targets` existed.
    let legacy_json =
        br#"{"channel":"1.99.0","profile":"minimal","components":["clippy","llvm-tools","rustfmt"]}"#;
    assert_eq!(serde_json::to_vec(&pin_absent).unwrap(), legacy_json);
    let expected_dir = store.join(seeddesk_core::digest::hex(Sha256::digest(legacy_json)));
    assert_eq!(pin_directory(&store, &pin_absent).unwrap(), expected_dir);

    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = []\n",
    )
    .unwrap();
    let pin_empty = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    assert_eq!(pin_empty, pin_absent);
    assert_eq!(pin_directory(&store, &pin_empty).unwrap(), expected_dir);

    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = [\"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    let pin_wasm = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    let wasm_dir = pin_directory(&store, &pin_wasm).unwrap();
    assert_ne!(wasm_dir, expected_dir);

    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = [\"x86_64-unknown-linux-gnu\", \"wasm32-unknown-unknown\", \"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    let pin_unsorted = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = [\"wasm32-unknown-unknown\", \"x86_64-unknown-linux-gnu\"]\n",
    )
    .unwrap();
    let pin_sorted = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    assert_eq!(
        pin_directory(&store, &pin_unsorted).unwrap(),
        pin_directory(&store, &pin_sorted).unwrap()
    );

    // An existing installation receipt written without a `targets` field remains valid
    // for an empty-targets pin and is rejected for a pin requesting a target.
    let tools = prepare_toolchain_with(&paths, &pin_absent, fixture_toolchain_install).unwrap();
    let receipt_bytes = fs::read_to_string(tools.root.join("ready.json")).unwrap();
    assert!(!receipt_bytes.contains("\"targets\""));
    let legacy_receipt = format!(
        r#"{{"schema":1,"pin":{},"name":"1.99.0-{}-unknown-linux-gnu"}}"#,
        std::str::from_utf8(legacy_json).unwrap(),
        std::env::consts::ARCH
    );
    seeddesk_atomic_file::write(tools.root.join("ready.json"), legacy_receipt).unwrap();
    assert!(installed_toolchain(&tools.root, &pin_absent).is_ok());
    assert!(installed_toolchain(&tools.root, &pin_wasm).is_err());
}

#[test]
fn installer_and_protected_toolchain_handle_pinned_targets() {
    let (_repository, paths, pin_without_targets) = fixture();
    let root = toolchain_store(&paths).join("installation");
    let rustup = RustupSelector {
        path: "/usr/bin/rustup".into(),
        argv0: "/usr/bin/rustup".into(),
    };

    let command_no_targets = toolchain_install_command(&rustup, &pin_without_targets, &root);
    let args_no_targets = command_args(&command_no_targets);
    assert!(!args_no_targets.iter().any(|arg| arg == "--target"));

    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = [\"wasm32-unknown-unknown\", \"aarch64-unknown-linux-gnu\"]\n",
    )
    .unwrap();
    let pin_with_targets = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    let command = toolchain_install_command(&rustup, &pin_with_targets, &root);
    let args = command_args(&command);
    for target in ["aarch64-unknown-linux-gnu", "wasm32-unknown-unknown"] {
        assert!(has_arg_sequence(
            &args,
            &[OsStr::new("--target"), OsStr::new(target)]
        ));
    }

    let original =
        prepare_toolchain_with(&paths, &pin_without_targets, fixture_toolchain_install).unwrap();
    let upgraded =
        prepare_toolchain_with(&paths, &pin_with_targets, fixture_toolchain_install).unwrap();
    assert_ne!(upgraded.root, original.root);
    assert!(!original.root.exists());
    let receipt = fs::read_to_string(upgraded.root.join("ready.json")).unwrap();
    assert!(
        receipt.contains("\"targets\":[\"aarch64-unknown-linux-gnu\",\"wasm32-unknown-unknown\"]")
    );
    assert!(selected_toolchain(&paths).is_ok());

    // Removing or symlinking a pinned target's library, target, or rustlib directory invalidates the install.
    let toolchain_dir = upgraded.bin.parent().unwrap();
    let rustlib = toolchain_dir.join("lib/rustlib");
    let target_dir = rustlib.join("wasm32-unknown-unknown");
    let target_lib = target_dir.join("lib");
    let external = tempfile::tempdir().unwrap();
    fs::create_dir_all(external.path().join("wasm32-unknown-unknown/lib")).unwrap();
    fs::create_dir_all(external.path().join("aarch64-unknown-linux-gnu/lib")).unwrap();

    fs::remove_dir_all(&target_lib).unwrap();
    assert!(installed_toolchain(&upgraded.root, &pin_with_targets).is_err());
    std::os::unix::fs::symlink(
        external.path().join("wasm32-unknown-unknown/lib"),
        &target_lib,
    )
    .unwrap();
    assert!(installed_toolchain(&upgraded.root, &pin_with_targets).is_err());

    fs::remove_dir_all(&target_dir).unwrap();
    std::os::unix::fs::symlink(external.path().join("wasm32-unknown-unknown"), &target_dir)
        .unwrap();
    assert!(installed_toolchain(&upgraded.root, &pin_with_targets).is_err());

    fs::remove_file(&target_dir).unwrap();
    fs::create_dir_all(&target_lib).unwrap();
    assert!(installed_toolchain(&upgraded.root, &pin_with_targets).is_ok());

    fs::remove_dir_all(&rustlib).unwrap();
    std::os::unix::fs::symlink(external.path(), &rustlib).unwrap();
    assert!(installed_toolchain(&upgraded.root, &pin_with_targets).is_err());
}

#[test]
fn the_cargo_wrapper_checks_pinned_targets_in_protected_installs() {
    let (_repository, paths, _pin) = fixture();
    seeddesk_atomic_file::write(
        paths.scratch_worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\ntargets = [\"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    let pin = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    let tools = prepare_toolchain_with(&paths, &pin, fixture_toolchain_install).unwrap();
    let host = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
    write_executable_script(
        &tools.bin.join("rustc"),
        format!(
            "#!/bin/sh\nprintf 'rustc {}\\nbinary: rustc\\ncommit-hash: fixture\\nhost: {}\\n'\n",
            pin.channel, host
        ),
        0o700,
    );
    write_executable_script(
        &tools.bin.join("cargo"),
        "#!/bin/sh\nprintf 'cargo 1.99.0 (protected)\\n'\n",
        0o700,
    );
    let project = setup_plain_cargo_project("[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n");
    seeddesk_atomic_file::write(
        project.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [\"wasm32-unknown-unknown\"]\n",
    )
    .unwrap();
    let ok = Command::new("/bin/sh")
        .arg(project.path().join("scripts/cargo.sh"))
        .arg("version")
        .env("SEEDDESK_MERGE_TOOLCHAIN_ROOT", &tools.root)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    seeddesk_atomic_file::write(
        project.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.99.0\"\ntargets = [\"nonexistent-unknown-none\"]\n",
    )
    .unwrap();
    let missing = Command::new("/bin/sh")
        .arg(project.path().join("scripts/cargo.sh"))
        .arg("version")
        .env("SEEDDESK_MERGE_TOOLCHAIN_ROOT", &tools.root)
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("missing pinned target nonexistent-unknown-none"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
}

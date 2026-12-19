use crate::contract::{
    controller_compatibility_version, current_controller_compatibility_version,
    preflight_contract_version, CONTROLLER_LAUNCH_API_VERSION,
};
use crate::diagnostics::journal_access_is_denied;
use seeddesk::desktop_protocol::TRUSTED_CONTROLLER_PATH;
use seeddesk::generation_bundle::generation_bundle_contract_version;
use seeddesk_test_seal::process::{OwnedProcess, ProcessSpec};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Execute the real Makefile and scripts inside the seal's private installation
/// directory. A source-text match alone cannot prove which command make runs.
#[test]
fn operational_make_targets_execute_only_the_installed_route_without_building() {
    seeddesk_test_seal::seal_test!();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    for directory in ["scripts", "src", "target/release", "bin", "home"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    for file in [
        "Makefile",
        "scripts/account.mk",
        "scripts/stop.sh",
        "scripts/crash-report.sh",
        "src/locations.conf",
    ] {
        fs::copy(source.join(file), root.join(file)).unwrap();
    }
    let executable = |path: &Path, contents: &str| {
        seeddesk_atomic_file::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    for decoy in [
        "target/release/seeddeskctl",
        "bin/cargo",
        "bin/rustup",
        "bin/sudo",
    ] {
        executable(
            &root.join(decoy),
            "#!/bin/sh\nprintf 'decoy executed\\n' >> \"$SEEDDESK_ROUTE_DECOY\"\nexit 73\n", // atomic-write: exempt only its existence is tested, after make finished
        );
    }
    let installed = Path::new(seeddesk::locations::MAINTENANCE_CONTROLLER_PATH);
    assert!(seeddesk_test_seal::WITHHELD_HOST_DIRECTORIES
        .iter()
        .any(|directory| installed.starts_with(directory)));
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    executable(
        installed,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$SEEDDESK_INSTALLED_RECEIPT.new\" && mv -- \"$SEEDDESK_INSTALLED_RECEIPT.new\" \"$SEEDDESK_INSTALLED_RECEIPT\"\nexit 73\n",
    );
    // A leftover root artifact must not participate in maintenance selection.
    let legacy = Path::new(TRUSTED_CONTROLLER_PATH);
    assert!(seeddesk_test_seal::WITHHELD_HOST_DIRECTORIES
        .iter()
        .any(|directory| legacy.starts_with(directory)));
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    executable(
        legacy,
        "#!/bin/sh\nprintf 'legacy route executed\\n' > \"$SEEDDESK_ROUTE_DECOY.new\" && mv -- \"$SEEDDESK_ROUTE_DECOY.new\" \"$SEEDDESK_ROUTE_DECOY\"\nexit 73\n",
    );
    let decoy = root.join("decoy");
    let receipt = root.join("installed-receipt");
    let run = |target: &str| {
        let stdout = root.join("stdout");
        let stderr = root.join("stderr");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        let mut child = OwnedProcess::spawn_held(
            ProcessSpec::new("/usr/bin/make", root)
                .arg("--no-print-directory")
                .arg(target)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", root.join("bin").display()),
                )
                .env("HOME", root.join("home"))
                .env("LC_ALL", "C")
                .env("SEEDDESK_ROUTE_DECOY", &decoy)
                .env("SEEDDESK_INSTALLED_RECEIPT", &receipt)
                .stdout(fs::File::create(&stdout).unwrap().into())
                .stderr(fs::File::create(&stderr).unwrap().into()),
        )
        .unwrap();
        child.release().unwrap();
        let result = child.finish().unwrap();
        assert!(result.complete && !result.cancelled && !result.spawn_failed);
        assert!(
            !child.supervisor().exists(),
            "the command owner was not reaped"
        );
        assert!(
            !decoy.exists(),
            "make {target} executed a build or checkout decoy"
        );
        (
            result.exit_code.unwrap(),
            fs::read_to_string(stdout).unwrap(),
            fs::read_to_string(stderr).unwrap(),
        )
    };
    for target in ["stop", "crash-report"] {
        let (status, _, error) = run(target);
        assert_ne!(
            status, 0,
            "make {target} must explain the privileged operation"
        );
        assert!(error.contains(&format!("sudo {} {target}", installed.display())));
        assert!(
            !receipt.exists(),
            "an unprivileged helper ran the controller"
        );
    }
    fs::remove_file(installed).unwrap();
    for target in ["stop", "crash-report"] {
        let (status, _, error) = run(target);
        assert_ne!(
            status, 0,
            "make {target} succeeded without the installed controller"
        );
        assert!(error.contains(installed.to_str().unwrap()));
        assert!(error.contains("sudo make run-fast"));
        assert!(!receipt.exists());
    }
}

#[test]
fn checkout_operational_entrypoints_never_build_or_run_a_checkout_controller() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let makefile = fs::read_to_string(root.join("scripts/account.mk")).unwrap();
    let recipe = |target: &str| {
        let marker = format!("\n{target}:\n");
        makefile
            .split_once(&marker)
            .unwrap_or_else(|| panic!("account recipes have no {target} target"))
            .1
            .lines()
            .take_while(|line| line.starts_with('\t'))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let stop = recipe("stop");
    let logs = recipe("logs");
    let crash_report = recipe("crash-report");
    assert_eq!(stop, "\t@./scripts/stop.sh");
    assert_eq!(
        logs,
        "\t@controller=$$(/usr/bin/python3 -c 'import os,sys; sys.path.insert(0,\"scripts\"); import seeddesk_locations as locations; layout=locations.RuntimeLocations.for_uid(os.geteuid()); print(layout.resolve(\"TRUSTED_CONTROLLER_PATH\"))') && \"$$controller\" logs"
    );
    assert_eq!(crash_report, "\t@./scripts/crash-report.sh");

    let operational_sources = format!(
        "{stop}\n{logs}\n{crash_report}\n{}\n{}",
        fs::read_to_string(root.join("scripts/stop.sh")).unwrap(),
        fs::read_to_string(root.join("scripts/crash-report.sh")).unwrap()
    )
    .to_ascii_lowercase();
    for forbidden in ["target/", "cargo", "rustup"] {
        assert!(
            !operational_sources.contains(forbidden),
            "operational checkout entrypoint contains forbidden build path or tool {forbidden:?}"
        );
    }
}

#[test]
fn unprivileged_log_probe_recognizes_journal_permission_refusals() {
    assert!(journal_access_is_denied(
        b"Hint: You are currently not seeing messages from other users and the system."
    ));
    assert!(journal_access_is_denied(b"Permission denied"));
    assert!(!journal_access_is_denied(b"-- No entries --"));
}

#[test]
fn controller_compatibility_tracks_launch_generation_bundle_and_preflight_contracts() {
    let current = controller_compatibility_version(
        CONTROLLER_LAUNCH_API_VERSION,
        4,
        2,
        "bundle-a",
        "preflight-a",
    );
    assert_ne!(
        current,
        controller_compatibility_version(
            CONTROLLER_LAUNCH_API_VERSION - 1,
            4,
            2,
            "bundle-a",
            "preflight-a"
        )
    );
    assert_ne!(
        current,
        controller_compatibility_version(
            CONTROLLER_LAUNCH_API_VERSION,
            3,
            2,
            "bundle-a",
            "preflight-a"
        )
    );
    assert_ne!(
        current,
        controller_compatibility_version(
            CONTROLLER_LAUNCH_API_VERSION,
            4,
            1,
            "bundle-a",
            "preflight-a"
        )
    );
    assert_ne!(
        current,
        controller_compatibility_version(
            CONTROLLER_LAUNCH_API_VERSION,
            4,
            2,
            "bundle-b",
            "preflight-a"
        )
    );
    assert_ne!(
        current,
        controller_compatibility_version(
            CONTROLLER_LAUNCH_API_VERSION,
            4,
            2,
            "bundle-a",
            "preflight-b"
        )
    );
    assert_eq!(
        current,
        format!("{CONTROLLER_LAUNCH_API_VERSION}:4:2:bundle-a:preflight-a")
    );
}

/// The controller that names bundles differently is the one the merge manager
/// must never ask to stage a landing, so the way this controller names a
/// generation belongs inside the token it declares.
#[test]
fn the_declared_compatibility_carries_how_this_controller_names_a_generation() {
    let declared = current_controller_compatibility_version();
    let bundle_contract = generation_bundle_contract_version();
    assert!(
        declared
            .split(':')
            .any(|component| component == bundle_contract),
        "controller compatibility {declared} does not carry bundle contract {bundle_contract}"
    );
}

#[test]
fn preflight_compatibility_tracks_local_runtime_contracts_and_policy() {
    let current = preflight_contract_version(
        1,
        [
            "font-path",
            "sandbox-contract",
            "xserver-version",
            "xserver-build",
        ],
    );
    for changed in [
        preflight_contract_version(
            2,
            [
                "font-path",
                "sandbox-contract",
                "xserver-version",
                "xserver-build",
            ],
        ),
        preflight_contract_version(
            1,
            [
                "other-path",
                "sandbox-contract",
                "xserver-version",
                "xserver-build",
            ],
        ),
        preflight_contract_version(
            1,
            [
                "font-path",
                "other-version",
                "xserver-version",
                "xserver-build",
            ],
        ),
        preflight_contract_version(
            1,
            [
                "font-path",
                "sandbox-contract",
                "other-version",
                "xserver-build",
            ],
        ),
        preflight_contract_version(
            1,
            [
                "font-path",
                "sandbox-contract",
                "xserver-version",
                "other-model",
            ],
        ),
    ] {
        assert_ne!(current, changed);
    }
    assert_eq!(current.len(), 64);
    assert!(current.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn current_controller_compatibility_is_a_single_safe_probe_token() {
    let token = current_controller_compatibility_version();
    assert!(!token.is_empty());
    assert!(!token.chars().any(char::is_whitespace));
    assert_eq!(token.split(':').count(), 6);
    assert_eq!(
        token.split(':').next_back().unwrap(),
        seeddesk_desktop_contract::current().to_string()
    );
}

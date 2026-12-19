use super::*;
use std::{io::Read, os::unix::fs::PermissionsExt, process::Stdio};

#[test]
fn native_development_preflight_requires_the_complete_graphical_vm_package() {
    use seeddesk::host_profiles;
    use std::collections::BTreeSet;

    // Arch splits virtio-gpu-pci out of qemu-system-x86, so the emulator package alone fails before
    // boot.
    for (identity, complete, incomplete) in [
        (
            "ID=ubuntu\nVERSION_ID=24.04\n",
            "qemu-system-x86",
            "qemu-utils",
        ),
        ("ID=arch\n", "qemu-desktop", "qemu-system-x86"),
    ] {
        let requirements = host_profiles::parse_profiles(
            include_str!("../../../config/host-requirements.json"),
            &host_profiles::parse_os_release(identity).unwrap(),
        )
        .unwrap();
        let mut installed: BTreeSet<_> = requirements
            .packages
            .iter()
            .filter(|package| package.name != complete)
            .map(|package| package.name.clone())
            .collect();
        installed.insert(incomplete.to_owned());
        let missing = host_profiles::missing(&requirements.packages, true, &installed);
        assert_eq!(missing.len(), 1, "identity {identity}");
        assert_eq!(missing[0].need_id, "acceptance-virtual-machine");
        assert_eq!(missing[0].name, complete);
        assert!(host_profiles::missing(&requirements.packages, false, &installed).is_empty());
        installed.insert(complete.to_owned());
        assert!(host_profiles::missing(&requirements.packages, true, &installed).is_empty());
    }
}

fn owner(uid: u32) -> bool {
    uid == unsafe { libc::geteuid() }
}

#[test]
fn namespace_installation_is_owned_and_recorded() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let mut installer = crate::footprint::Installer::with_owner(
        root,
        "1111111111111111111111111111111111111111",
        owner,
    )
    .unwrap();
    install(&mut installer).unwrap();
    let executable = installer
        .path(seeddesk::sandbox::USER_NAMESPACE_EXEC)
        .unwrap();
    assert_eq!(fs::read_to_string(&executable).unwrap(), EXEC_CONTENTS);
    assert_eq!(
        fs::metadata(executable).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(installer.path(crate::footprint::RECORD_PATH).unwrap()).unwrap(),
    )
    .unwrap();
    assert!(
        record["entries"].get(PROFILE_PATH).is_none(),
        "package policy never belongs to the controller's removal record"
    );
    assert_eq!(
        fs::read_to_string(installer.path(PROFILE_PATH).unwrap()).unwrap(),
        profile_contents()
    );
    assert!(!root.join("etc/sysctl.d").exists());
}

#[test]
fn namespace_policy_parses_without_loading_policy() {
    let scratch = tempfile::tempdir().unwrap();
    let mut installer = crate::footprint::Installer::with_owner(
        scratch.path(),
        "1111111111111111111111111111111111111111",
        owner,
    )
    .unwrap();
    install(&mut installer).unwrap();
    let parser = seeddesk::system_executables::resolve_system_executable_candidates(
        &[PARSER, "/usr/bin/apparmor_parser"],
        "AppArmor parser",
    )
    .unwrap();
    let output = Command::new(parser)
        .args(["--skip-kernel-load", "--skip-cache"])
        .arg(installer.path(PROFILE_PATH).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn namespace_installation_without_apparmor_leaves_shared_policy_paths_untouched() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let mut installer = crate::footprint::Installer::with_owner(
        root,
        "1111111111111111111111111111111111111111",
        owner,
    )
    .unwrap();
    install_files(&mut installer, false).unwrap();
    assert!(!root.join("etc/apparmor.d").exists());
    assert_eq!(
        fs::read_to_string(
            installer
                .path(seeddesk::sandbox::USER_NAMESPACE_EXEC)
                .unwrap()
        )
        .unwrap(),
        EXEC_CONTENTS
    );
    let parent = root.join("etc/apparmor.d");
    fs::create_dir_all(&parent).unwrap();
    crate::footprint::atomic_write(&parent.join("administrator-policy"), b"preserve", 0o644)
        .unwrap();
    install_files(&mut installer, false).unwrap();
    assert_eq!(
        fs::read(parent.join("administrator-policy")).unwrap(),
        b"preserve"
    );
    assert!(!installer.path(PROFILE_PATH).unwrap().exists());
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(installer.path(crate::footprint::RECORD_PATH).unwrap()).unwrap(),
    )
    .unwrap();
    assert!(record["entries"].get(PROFILE_PATH).is_none());
}

#[test]
fn native_claims_and_controller_share_the_kernel_capability_and_detect_changes() {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    let policy: serde_json::Value =
        serde_json::from_str(include_str!("../../../config/user-namespace-policy.json")).unwrap();
    let parameter = policy["enabled_parameter"].as_str().unwrap();
    for value in [
        None,
        Some("N\n"),
        Some("Y\n"),
        Some(" Y\r\n"),
        Some("yes\n"),
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join(parameter.trim_start_matches('/'));
        if let Some(value) = value {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::footprint::atomic_write(&path, value.as_bytes(), 0o644).unwrap();
        }
        let enabled = apparmor_enabled_at(scratch.path()).unwrap();
        let output = Command::new("/usr/bin/python3")
            .args(["-I", "-B"])
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("root/tests/check_native_claims_and_controller_share_the_kernel_capability_and_detect_changes.py"))
            .arg(checkout)
            .arg(scratch.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "value {value:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<bool>(&output.stdout).unwrap(),
            enabled
        );
    }
}

#[test]
fn explicit_setup_checks_identity_before_installed_recovery_status() {
    let output = Command::new("/usr/bin/python3")
        .args(["-I", "-B"])
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "root/tests/check_explicit_setup_checks_identity_before_installed_recovery_status.py",
        ))
        .arg(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unreadable_namespace_capability_refuses_instead_of_omitting_policy() {
    let scratch = tempfile::tempdir().unwrap();
    let policy: serde_json::Value =
        serde_json::from_str(include_str!("../../../config/user-namespace-policy.json")).unwrap();
    fs::create_dir_all(
        scratch.path().join(
            policy["enabled_parameter"]
                .as_str()
                .unwrap()
                .trim_start_matches('/'),
        ),
    )
    .unwrap();
    assert!(apparmor_enabled_at(scratch.path()).is_err());
    let output = Command::new("/usr/bin/python3")
        .args(["-B", "-c", "import sys; from pathlib import Path; root,host=map(Path,sys.argv[1:]); sys.path.insert(0,str(root/'scripts')); import host_dependency_packages as p; p.apparmor_enabled(root,host)"])
        .arg(env!("CARGO_MANIFEST_DIR"))
        .arg(scratch.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Could not prepare the host package:"),
        "{error}"
    );
    assert!(error.contains("Is a directory"), "{error}");
}

#[test]
fn native_install_script_integrity_matches_libalpm_metadata_permissions() {
    let scratch = tempfile::tempdir().unwrap();
    let output = Command::new("/usr/bin/python3")
        .args(["-I", "-B"])
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("root/tests/check_native_install_script_integrity_matches_libalpm_metadata_permissions.py"))
        .arg(env!("CARGO_MANIFEST_DIR"))
        .arg(scratch.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn native_group_holds_refuse_missing_dependencies_and_changed_repository_groups() {
    let output = Command::new("/usr/bin/python3")
        .args(["-I", "-B"])
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("root/tests/check_native_group_holds_refuse_missing_dependencies_and_changed_repository_groups.py"))
        .arg(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn namespace_entry_keeps_pid_arguments_environment_input_and_exit_status() {
    let scratch = tempfile::tempdir().unwrap();
    let helper = scratch.path().join("namespace-exec");
    crate::footprint::atomic_write(&helper, EXEC_CONTENTS.as_bytes(), 0o755).unwrap();
    let input = scratch.path().join("input");
    crate::footprint::atomic_write(&input, b"inherited input", 0o600).unwrap();
    let mut child = Command::new(helper)
        .args([
            "/bin/sh",
            "-c",
            "printf '%s\\n' \"$$\" \"$1\" \"$FIXTURE\"; cat; exit 37",
            "fixture",
            "space ' quote $ literal",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("FIXTURE", "preserved")
        .stdin(fs::File::open(input).unwrap())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut output = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(37));
    assert_eq!(
        output,
        format!("{pid}\nspace ' quote $ literal\npreserved\ninherited input")
    );
}

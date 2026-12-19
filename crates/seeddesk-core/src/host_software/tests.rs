use super::*;
use std::os::unix::{
    fs::{symlink, PermissionsExt},
    net::UnixListener,
};

fn owner() -> u32 {
    unsafe { libc::geteuid() }
}

fn write(root: &Path, path: &str, mode: u32) -> PathBuf {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&path, b"fixture").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    path
}

fn version(value: &str) -> String {
    format!("/usr/bin/wireplumber\nCompiled with libwireplumber {value}\nLinked with libwireplumber {value}\n")
}

#[test]
fn installed_wireplumber_selects_policy_without_hardware_monitors() {
    let legacy = WirePlumberPolicy::from_version_output(&version("0.4.17")).unwrap();
    assert_eq!(legacy.arguments(), ["--config-file", "policy.conf"]);
    for release in ["0.5.0", "0.5.18", "0.5.18-1", "1.0.0"] {
        let modern = WirePlumberPolicy::from_version_output(&version(release)).unwrap();
        assert_eq!(
            modern.arguments(),
            ["--config-file", "wireplumber.conf", "--profile", "policy"]
        );
    }
    for invalid in ["", "0.3.80", "0.5", "0.5.x", "0.5.18;command", "0.5.18.1"] {
        assert!(
            WirePlumberPolicy::from_version_output(&version(invalid)).is_err(),
            "{invalid}"
        );
    }
    assert!(WirePlumberPolicy::from_version_output("Linked with libwireplumber 0.5.18").is_err());
}

#[test]
fn stale_wireplumber_configuration_cannot_select_the_old_launch() {
    let root = tempfile::tempdir().unwrap();
    let legacy = write(root.path(), "usr/share/wireplumber/policy.conf", 0o644);
    assert!(WirePlumberPolicy::Profile
        .configuration_at(root.path(), owner())
        .is_err());
    let modern = write(root.path(), "usr/share/wireplumber/wireplumber.conf", 0o644);
    assert_eq!(
        WirePlumberPolicy::Legacy
            .configuration_at(root.path(), owner())
            .unwrap()
            .selected_path(),
        legacy
    );
    assert_eq!(
        WirePlumberPolicy::Profile
            .configuration_at(root.path(), owner())
            .unwrap()
            .selected_path(),
        modern
    );
    let override_path = write(root.path(), "etc/wireplumber/wireplumber.conf", 0o644);
    assert_eq!(
        WirePlumberPolicy::Profile
            .configuration_at(root.path(), owner())
            .unwrap()
            .selected_path(),
        override_path
    );
    fs::set_permissions(&override_path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(WirePlumberPolicy::Profile
        .configuration_at(root.path(), owner())
        .is_err());
    fs::remove_file(&override_path).unwrap();
    symlink(&modern, &override_path).unwrap();
    assert!(WirePlumberPolicy::Profile
        .configuration_at(root.path(), owner())
        .is_err());
}

#[test]
fn polkit_uses_a_socket_without_requiring_a_setuid_helper() {
    let root = tempfile::tempdir().unwrap();
    let helper = write(root.path(), "usr/lib/polkit-1/polkit-agent-helper-1", 0o755);
    assert!(!polkit_transports_at(root.path(), owner()).available());
    fs::create_dir_all(root.path().join("run/polkit")).unwrap();
    let socket = root.path().join("run/polkit/agent-helper.socket");
    let _listener = crate::socket_end::EndOnDrop::new(UnixListener::bind(&socket).unwrap());
    let transports = polkit_transports_at(root.path(), owner());
    assert_eq!(transports.socket, Some(socket.clone()));
    assert_eq!(transports.setuid_helper, None);
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o4755)).unwrap();
    let transports = polkit_transports_at(root.path(), owner());
    assert_eq!(transports.socket, Some(socket));
    assert_eq!(transports.setuid_helper, Some(helper));
}

#[test]
fn polkit_requires_a_protected_regular_setuid_fallback() {
    for (regular, uid, mode) in [
        (false, 0, 0o4755),
        (true, 1000, 0o4755),
        (true, 0, 0o755),
        (true, 0, 0o4744),
        (true, 0, 0o4775),
    ] {
        assert!(!valid_setuid_helper(regular, uid, mode, 0));
    }
    assert!(valid_setuid_helper(true, 0, 0o4755, 0));
    let root = tempfile::tempdir().unwrap();
    let preferred = write(
        root.path(),
        "usr/lib/polkit-1/polkit-agent-helper-1",
        0o4755,
    );
    let alternate = write(
        root.path(),
        "usr/libexec/polkit-1/polkit-agent-helper-1",
        0o4755,
    );
    assert_eq!(
        polkit_transports_at(root.path(), owner()).setuid_helper,
        Some(preferred.clone())
    );
    fs::set_permissions(&preferred, fs::Permissions::from_mode(0o4775)).unwrap();
    assert_eq!(
        polkit_transports_at(root.path(), owner()).setuid_helper,
        None
    );
    fs::remove_file(&preferred).unwrap();
    assert_eq!(
        polkit_transports_at(root.path(), owner()).setuid_helper,
        Some(alternate)
    );
    fs::set_permissions(root.path().join("usr"), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!polkit_transports_at(root.path(), owner()).available());
}

#[test]
fn polkit_rejects_socket_impostors_and_writable_parents() {
    let root = tempfile::tempdir().unwrap();
    let socket = write(root.path(), "run/polkit/agent-helper.socket", 0o666);
    assert!(!polkit_transports_at(root.path(), owner()).available());
    fs::remove_file(&socket).unwrap();
    let _listener = crate::socket_end::EndOnDrop::new(UnixListener::bind(&socket).unwrap());
    assert!(polkit_transports_at(root.path(), owner()).available());
    fs::set_permissions(socket.parent().unwrap(), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!polkit_transports_at(root.path(), owner()).available());
    fs::set_permissions(socket.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
    let actual = socket.with_file_name("actual.socket");
    fs::rename(&socket, &actual).unwrap();
    symlink(&actual, &socket).unwrap();
    assert!(!polkit_transports_at(root.path(), owner()).available());
}

#[test]
fn private_wireplumber_loads_only_verified_snapshot_layers() {
    for policy in [WirePlumberPolicy::Legacy, WirePlumberPolicy::Profile] {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            &format!("usr/share/wireplumber/{}", policy.filename()),
            0o644,
        );
        let fragment = format!("{}.d/10-fixture.conf", policy.filename());
        let system = write(
            root.path(),
            &format!("usr/share/wireplumber/{fragment}"),
            0o644,
        );
        seeddesk_atomic_file::write(&system, b"system fragment").unwrap();
        let override_path = write(root.path(), &format!("etc/wireplumber/{fragment}"), 0o644);
        seeddesk_atomic_file::write(&override_path, b"trusted override").unwrap();
        write(
            root.path(),
            "usr/share/wireplumber/scripts/fixture.lua",
            0o644,
        );
        // These search locations must neither be trusted nor loaded.
        write(
            root.path(),
            "etc/xdg/wireplumber/wireplumber.conf.d/rogue.conf",
            0o666,
        );
        write(
            root.path(),
            "usr/local/share/wireplumber/scripts/rogue.lua",
            0o666,
        );
        let verified = policy.configuration_at(root.path(), owner()).unwrap();
        // Launch consumes the verified bytes, even if originals change later.
        seeddesk_atomic_file::write(&override_path, b"later contents").unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let mut command = Command::new("unused-fixture-program");
        command
            .env("WIREPLUMBER_CONFIG_DIR", "/untrusted")
            .env("WIREPLUMBER_DATA_DIR", "/untrusted");
        verified
            .configure_command(&mut command, &runtime.path().join("configuration"))
            .unwrap();
        let environment = command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
            .collect::<BTreeMap<_, _>>();
        let directories =
            std::env::split_paths(&environment[std::ffi::OsStr::new("WIREPLUMBER_CONFIG_DIR")])
                .collect::<Vec<_>>();
        assert_eq!(
            directories.len(),
            if policy == WirePlumberPolicy::Legacy {
                1
            } else {
                2
            }
        );
        assert_eq!(
            environment[std::ffi::OsStr::new("WIREPLUMBER_DATA_DIR")],
            environment[std::ffi::OsStr::new("WIREPLUMBER_CONFIG_DIR")]
        );
        assert_eq!(
            fs::read(directories[0].join(&fragment)).unwrap(),
            b"trusted override"
        );
        let system_layer = directories.last().unwrap();
        assert!(system_layer.join(policy.filename()).is_file());
        assert!(system_layer.join("scripts/fixture.lua").is_file());
        assert!(!system_layer.join("scripts/rogue.lua").exists());
        if policy == WirePlumberPolicy::Profile {
            assert_eq!(
                fs::read(system_layer.join(&fragment)).unwrap(),
                b"system fragment"
            );
        }
    }
}

#[test]
fn wireplumber_refuses_unsafe_fragments_and_scripts() {
    for policy in [WirePlumberPolicy::Legacy, WirePlumberPolicy::Profile] {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            &format!("usr/share/wireplumber/{}", policy.filename()),
            0o644,
        );
        for relative in [
            format!("etc/wireplumber/{}.d/unsafe.conf", policy.filename()),
            "usr/share/wireplumber/scripts/unsafe.lua".into(),
        ] {
            let unsafe_file = write(root.path(), &relative, 0o666);
            assert!(policy.configuration_at(root.path(), owner()).is_err());
            fs::set_permissions(&unsafe_file, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(policy.configuration_at(root.path(), owner()).is_ok());
            fs::remove_file(&unsafe_file).unwrap();
            symlink("/unverified-config", &unsafe_file).unwrap();
            assert!(policy.configuration_at(root.path(), owner()).is_err());
            fs::remove_file(unsafe_file).unwrap();
        }
    }
}

#[test]
fn a_socket_owner_and_peer_must_both_be_literal_root() {
    assert!(polkit_socket_peer_is_root(0));
    assert!(!polkit_socket_peer_is_root(1000));
    assert!(!polkit_socket_peer_is_root(65534));
    // File trust admits an unmapped owner; socket identity deliberately does not.
    assert!(crate::system::owner_is_immutable_root_within(
        65534,
        65534,
        Some("1000 1000 1\n")
    ));
    assert!(!polkit_socket_peer_is_root(65534));
}

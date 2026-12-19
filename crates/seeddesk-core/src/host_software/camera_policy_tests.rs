use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

#[test]
fn maintained_versions_select_only_reviewed_policy_families() {
    for (value, expected) in [
        ("0.4.17", ManagedCameraPolicy::Legacy),
        ("0.4.17-1", ManagedCameraPolicy::Legacy),
        ("0.5.5", ManagedCameraPolicy::Profile),
        ("0.5.18", ManagedCameraPolicy::ProfilePermissionManager),
        ("0.5.19", ManagedCameraPolicy::ProfilePermissionManager),
    ] {
        assert_eq!(
            ManagedCameraPolicy::from_version_output(&format!(
                "Compiled with libwireplumber {value}\n"
            ))
            .unwrap(),
            expected
        );
    }
    for value in [
        "0.4.16",
        "0.5.4",
        "0.5.20",
        "1.0.0",
        "0.5",
        "0.5.18.1",
        "0.5.18;cmd",
        "0.5.19.1",
        "0.5.19;cmd",
    ] {
        assert!(ManagedCameraPolicy::from_version_output(&format!(
            "Compiled with libwireplumber {value}\n"
        ))
        .is_err());
    }
    assert!(ManagedCameraPolicy::from_version_output("Linked with libwireplumber 0.5.18").is_err());
}

#[test]
fn unrelated_configuration_is_allowed_but_access_and_loader_overrides_are_refused() {
    for value in [
        "# audio settings\nmonitor.alsa.rules = [ { matches = [ { node.name = \"~alsa.*\" } ] actions = { update-props = { api.alsa.period-size = 256 } } } ]",
        "wireplumber.settings = { bluetooth.autoswitch-to-headset-profile = false }\nmonitor.bluez.rules = []",
        "monitor.alsa.rules = [{ note = \"} access.rules = [ ] # text\" }]",
        "monitor.v4l2.rules = []\nmonitor.libcamera.rules = []",
    ] { assert!(benign_fragment(value.as_bytes()), "{value}"); }
    for value in [
        "access.rules = []",
        "override.access.rules = []",
        "access.permission-managers = []",
        "wireplumber.profiles = { main = { seeddesk.managed-client = disabled } }",
        "wireplumber.components = []",
        "monitor.alsa.rules = []\naccess.rules = []",
        "\"access.rules\" = []",
        "monitor.alsa.rules = [}",
        "monitor.alsa.rules = [",
        "monitor.alsa.rules = [\"unfinished]",
        "monitor.alsa.rules = []/*comment*/access.rules=[]",
    ] {
        assert!(!benign_fragment(value.as_bytes()), "{value}");
    }
}

#[test]
fn runtime_profile_and_configuration_are_fenced() {
    for bytes in [
        b"wireplumber\0".as_slice(),
        b"/usr/bin/wireplumber\0--profile\0main\0",
        b"wireplumber\0--profile=main\0--config-file=wireplumber.conf\0",
    ] {
        validate_arguments(bytes).unwrap();
    }
    for bytes in [
        b"wireplumber\0--profile\0video-only\0".as_slice(),
        b"wireplumber\0--config-file\0custom.conf\0",
        b"wireplumber\0--profile\0",
        b"wireplumber\0--config-file=/tmp/policy.conf\0",
    ] {
        assert!(validate_arguments(bytes).is_err());
    }
    assert_eq!(
        validate_environment(b"HOME=/home/fixture\0").unwrap(),
        vec![
            PathBuf::from("/home/fixture/.config/wireplumber"),
            PathBuf::from("/home/fixture/.local/share/wireplumber"),
            PathBuf::from("/etc/xdg/wireplumber"),
            PathBuf::from("/usr/local/share/wireplumber")
        ]
    );
    for key in [
        "WIREPLUMBER_CONFIG_DIR",
        "WIREPLUMBER_DATA_DIR",
        "LD_PRELOAD",
        "LUA_PATH",
        "GI_TYPELIB_PATH",
        "SPA_PLUGIN_DIR",
        "PIPEWIRE_CONFIG_DIR",
    ] {
        assert!(
            validate_environment(format!("HOME=/home/fixture\0{key}=/tmp/custom\0").as_bytes())
                .is_err(),
            "{key}"
        );
    }
    assert!(validate_environment(b"HOME=/home/fixture\0HOME=/other\0").is_err());
    assert!(validate_environment(b"HOME=relative\0").is_err());
    assert!(validate_environment(b"HOME=/home/fixture\0XDG_CONFIG_DIRS=relative\0").is_err());
    assert!(validate_environment(b"HOME=/home/fixture\0XDG_DATA_DIRS=:/usr/share\0").is_err());
    assert!(validate_environment(
        b"HOME=/home/fixture\0XDG_CONFIG_DIRS=/etc/xdg/xdg-cinnamon:/etc/xdg\0"
    )
    .unwrap()
    .contains(&PathBuf::from("/etc/xdg/xdg-cinnamon/wireplumber")));
}

#[test]
fn policy_artifacts_require_exact_protected_regular_bytes() {
    let root = tempfile::tempdir().unwrap();
    let owner = unsafe { libc::geteuid() };
    let path = root.path().join(LEGACY_PATH.trim_start_matches('/'));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&path, LEGACY).unwrap();
    let (bytes, _) = protected_file(root.path(), LEGACY_PATH, owner).unwrap();
    assert_eq!(bytes, LEGACY);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(protected_file(root.path(), LEGACY_PATH, owner).is_err());
    fs::remove_file(&path).unwrap();
    let outside = root.path().join("other");
    seeddesk_atomic_file::write(&outside, LEGACY).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(protected_file(root.path(), LEGACY_PATH, owner).is_err());
    assert!(verify_at(root.path(), owner, ManagedCameraPolicy::Legacy).is_err());
    assert!(!known_access_script(
        Path::new("scripts/client/apply-access.lua"),
        b"permission_manager:grant_all()"
    ));
}

#[test]
fn process_identity_and_loaded_policy_age_have_conservative_bounds() {
    let mut fields = vec!["0"; 20];
    fields[19] = "1250";
    let stat = format!("44 (wire plumb) {}", fields.join(" "));
    assert_eq!(start_ticks(&stat).unwrap(), 1250);
    assert_eq!(
        process_started(&stat, "cpu 1\nbtime 1000\n", 100).unwrap(),
        UNIX_EPOCH + Duration::from_millis(1_012_500)
    );
    assert!(process_started(&stat, "cpu 1\n", 100).is_err());
    assert!(process_started(&stat, "btime 1000\n", 0).is_err());
    assert!(start_ticks("bad").is_err());
}

#[test]
fn policy_digests_select_the_matching_access_pipeline_and_refuse_mixed_or_missing_writers() {
    // Digests are inputs to the pure ABI selector, separate from the filesystem
    // byte-integrity check; no fixture copies upstream implementation text.
    let legacy: BTreeMap<PathBuf, String> = [
        (
            "wireplumber.conf",
            "02c3994c32910cf5b69b1c006506b530b7fc92b8240dd7c3ac06eb5545112c02",
        ),
        (
            "main.lua.d/20-default-access.lua",
            "67d987f0ba46172814d950a3a68b4480de28468ae51a8f7552cb2f71aeac7ab7",
        ),
        (
            "main.lua.d/50-default-access-config.lua",
            "5c906e275e3e35661e2f8f69d9a4bfc8bf380a4e80562a52c69561dcd9e281cd",
        ),
        (
            "main.lua.d/90-enable-all.lua",
            "86888e9d3fcc952c41e778ab4edae4a0eb1f9f51b62ae0772befa9f0fdef611d",
        ),
        (
            "main.lua.d/00-functions.lua",
            "887403a1443ae33c22b7c6a1d9fc35e7104576c4f592cb7040b45f9ac998bf48",
        ),
        (
            "scripts/access/access-default.lua",
            "b3ee6f669f2459c8ac4fdde1907042052db108aad52fe2488b7a20a7aa7496a8",
        ),
    ]
    .into_iter()
    .map(|(k, v)| (PathBuf::from(k), v.to_owned()))
    .collect();
    let old: BTreeMap<PathBuf, String> = [
        (
            "wireplumber.conf",
            "9ea4983f9e12c6d279faedbac3ea0bfb15913b14bfd1ff521b7aee9293a37393",
        ),
        (
            "scripts/client/access-default.lua",
            "2cf50fe10f4fea63696a63318d37b09ae769b246d9471d8b1925911ad8bd350b",
        ),
    ]
    .into_iter()
    .map(|(k, v)| (PathBuf::from(k), v.to_owned()))
    .collect();
    let modern: BTreeMap<PathBuf, String> = [
        (
            "wireplumber.conf",
            "704605702bb4cee39d99bf0da838ebe6a4f0510d861e1e244ce7bd2c8d7d8d34",
        ),
        (
            "scripts/client/find-config-access.lua",
            "5f0c417a7ffbee59300077ade1cd914052440a09785ecb45247664bd1b07a247",
        ),
        (
            "scripts/client/find-default-access.lua",
            "7e5d859d4d4821d45d5ac72301f3d9dc464f26b4a78facf1b2d4ae772dfd28e0",
        ),
        (
            "scripts/client/apply-access.lua",
            "febc2d6aa4c2c327b78fcc6de7442992f3278f4886592f9649ee9478f393614a",
        ),
        (
            "scripts/client/select-access.lua",
            "3718d3987a46f502271a522bd7ccfb6a9d1c746fc2a5be10ac5ee43b21bc7f50",
        ),
        (
            "scripts/lib/common-utils.lua",
            "09a9b5c6875039ab93a27f9ce254a4ea767797822323d75c9930fb79a2dffb3b",
        ),
    ]
    .into_iter()
    .map(|(k, v)| (PathBuf::from(k), v.to_owned()))
    .collect();
    let mut modern_0_5_19 = modern.clone();
    modern_0_5_19.insert(
        PathBuf::from("wireplumber.conf"),
        "9a886bc8b4e7f2bced130cfd57312658ff983596b1c81c2124f46652894b3a53".to_owned(),
    );
    for (policy, files) in [
        (ManagedCameraPolicy::Legacy, legacy),
        (ManagedCameraPolicy::Profile, old),
        (ManagedCameraPolicy::ProfilePermissionManager, modern),
        (ManagedCameraPolicy::ProfilePermissionManager, modern_0_5_19),
    ] {
        verify_digests(policy, &files).unwrap();
        for key in files.keys() {
            let mut incomplete = files.clone();
            incomplete.remove(key);
            assert!(verify_digests(policy, &incomplete).is_err(), "{key:?}");
            let mut changed = files.clone();
            changed.insert(key.clone(), "unreviewed policy".to_owned());
            assert!(verify_digests(policy, &changed).is_err(), "{key:?}");
        }
    }
}

#[test]
fn absent_search_roots_cannot_distinguish_deleted_policy_from_unrelated_parent_changes() {
    let before = UNIX_EPOCH + Duration::from_secs(10);
    let started = UNIX_EPOCH + Duration::from_secs(20);
    let after = UNIX_EPOCH + Duration::from_secs(30);
    verify_absent_search_history(before, before, started).unwrap();
    // Any direct child change moves this timestamp regardless of whether it held media policy or
    // unrelated settings, so all three cases refuse; account-owned roots get a placeholder so the
    // next start checks the root itself.
    for (entry, target) in [(after, before), (before, after), (started, before)] {
        let error = verify_absent_search_history(entry, target, started).unwrap_err();
        assert!(error.to_string().contains("policy loaded at startup"));
    }
}

#[test]
fn server_launch_inputs_refuse_custom_configs_properties_and_loader_roots() {
    for value in [
        b"pipewire\0".as_slice(),
        b"/usr/bin/pipewire\0-c\0pipewire.conf\0",
        b"pipewire\0--config=pipewire.conf\0-v\0",
    ] {
        server::validate_server_arguments(value).unwrap();
    }
    for value in [
        b"fake-server\0".as_slice(),
        b"pipewire\0-c\0/tmp/custom.conf\0",
        b"pipewire\0-P\0core.name=fake\0",
        b"pipewire\0--properties=core.name=fake\0",
        b"pipewire\0-c\0",
    ] {
        assert!(server::validate_server_arguments(value).is_err());
    }
    server::validate_server_environment(
        b"HOME=/home/fixture\0PIPEWIRE_RUNTIME_DIR=/run/user/1000\0PIPEWIRE_DEBUG=3\0",
    )
    .unwrap();
    for key in [
        "PIPEWIRE_CONFIG_DIR",
        "PIPEWIRE_CONFIG_PREFIX",
        "PIPEWIRE_CONFIG_NAME",
        "PIPEWIRE_MODULE_DIR",
        "PIPEWIRE_NO_CONFIG",
        "PIPEWIRE_CORE",
        "PIPEWIRE_PROPS",
        "SPA_PLUGIN_DIR",
        "SPA_SUPPORT_LIB",
    ] {
        assert!(
            server::validate_server_environment(
                format!("HOME=/home/fixture\0{key}=/tmp/custom\0").as_bytes()
            )
            .is_err(),
            "{key}"
        );
    }
}

#[test]
fn only_exact_reviewed_server_and_runtime_library_versions_are_supported() {
    for value in ["1.0.5", "1.6.9", "1.6.10", "1.6.11", "1.6.12"] {
        let output =
            format!("Compiled with libpipewire {value}\nLinked with libpipewire {value}\n");
        assert_eq!(server::supported_server_version(&output).unwrap(), value);
    }
    for output in [
        "Compiled with libpipewire 1.0.5\n",
        "Compiled with libpipewire 1.0.5\nLinked with libpipewire 1.6.9\n",
        "Compiled with libpipewire 1.6.10\nLinked with libpipewire 1.6.9\n",
        "Compiled with libpipewire 1.6.11\nLinked with libpipewire 1.6.10\n",
        "Compiled with libpipewire 1.6.12\nLinked with libpipewire 1.6.11\n",
        "Compiled with libpipewire 1.6.13\nLinked with libpipewire 1.6.13\n",
    ] {
        assert!(server::supported_server_version(output).is_err());
    }
}

#[test]
fn server_configuration_normalization_preserves_strings_escapes_and_token_boundaries() {
    let original = b"context.properties = { name = \"space # [ ]\" value = 88 }";
    let spaced =
        b"# leading comment\n context.properties={name=\"space # [ ]\" # comment\nvalue=88}";
    let hash = server::configuration_digest(original).unwrap();
    assert_eq!(server::configuration_digest(spaced).unwrap(), hash);
    for changed in [
        b"context.properties={name=\"space#[ ]\" value=88}".as_slice(),
        b"context.properties={name=\"space # [ ]\" value=8 8}",
        b"context.properties={name=\"space # [ ]\" value=all}",
        b"context.properties={name=\"space # [ ]\" value=88}context.modules=[]",
    ] {
        assert_ne!(server::configuration_digest(changed).unwrap(), hash);
    }
    assert_ne!(
        server::configuration_digest(br#"x = "a\" # remains inside string""#).unwrap(),
        server::configuration_digest(br#"x = "a""#).unwrap()
    );
    assert!(server::configuration_digest(b"name=\"unterminated").is_err());
    assert!(server::configuration_digest(b"name=\"escape\\").is_err());
    assert!(server::configuration_digest(b"name=\0").is_err());
    assert!(server::configuration_digest(b"# hidden\0\nname=value").is_err());
    assert!(server::verify_server_configuration("1.0.5", original).is_err());
    assert!(server::verify_server_configuration("1.6.9", original).is_err());
    assert!(server::verify_server_configuration("1.6.11", original).is_err());
    assert!(server::verify_server_configuration("1.6.12", original).is_err());
}

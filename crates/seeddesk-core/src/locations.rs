//! SeedDesk's location defaults, compiled from the table shell and Python use.
//!
//! Resolution does no runtime I/O and consults no environment. Callers keep
//! their existing overrides and trust/ownership checks. The exported literal
//! macro also allows embedded guest scripts to use paths inside `concat!`
//! without allocating or maintaining a second copy.
include!(concat!(env!("OUT_DIR"), "/seeddesk_locations.rs"));

pub mod broker_mode;
mod runtime;
pub use runtime::RuntimeLocations;
pub const ACCOUNT_RECOVERY_NOTICE_NAME: &str = "account-recovery-notice.json";

#[cfg(test)]
#[path = "location_source.rs"]
mod source;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::Path, process::Command};

    #[test]
    fn rust_python_and_shell_table_resolve_identical_locations() {
        let compiled: BTreeMap<_, _> = ALL
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let text = include_str!("../../../src/locations.conf");
        assert_eq!(compiled, source::parse(text).unwrap());
        // This also checks the other language's independent parser, including
        // every entry rather than a selected list of paths.
        let output = Command::new("python3")
            .args(["-B", "scripts/seeddesk_locations.py", "--json"])
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let python: BTreeMap<String, String> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(compiled, python);
        let shell = Command::new("/bin/sh")
            .args(["-c", "set -a; . ./src/locations.conf; exec python3 -c 'import json, os, sys; print(json.dumps({key: os.environ[key] for key in sys.argv[1:]}))' \"$@\"", "locations-parity"])
            .args(compiled.keys())
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output().unwrap();
        assert!(
            shell.status.success(),
            "{}",
            String::from_utf8_lossy(&shell.stderr)
        );
        let shell: BTreeMap<String, String> = serde_json::from_slice(&shell.stdout).unwrap();
        assert_eq!(compiled, shell);
        // The independent sealing crate cannot depend on the root crate it
        // seals. Hold its one deliberately retained mirror to this table.
        assert!(seeddesk_test_seal::WITHHELD_HOST_DIRECTORIES.contains(&PRIVATE_ROOT));
        // The shared wire is compiled by the broker and independent apps.
        // Its literal mirror keeps their existing build inputs unchanged.
        assert_eq!(
            crate::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY,
            SESSION_FILESYSTEMS_DIRECTORY
        );
        // The fixed host package's power payload. Check every path it publishes.
        let power = Command::new("python3")
            .args(["-B", "-c", "import json, sys; from pathlib import Path; root = Path(sys.argv[1]); sys.path.insert(0, str(root / 'scripts')); import host_power_access as power; print(json.dumps([path for path, _ in power.files(root, power.Account('fixture', 1))]))"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output().unwrap();
        assert!(
            power.status.success(),
            "{}",
            String::from_utf8_lossy(&power.stderr)
        );
        let power: Vec<String> = serde_json::from_slice(&power.stdout).unwrap();
        assert_eq!(
            power,
            [
                HOST_POWER_CONFIGURATION_RELATIVE_PATH,
                HOST_POWER_POLKIT_RULE_RELATIVE_PATH,
                HOST_POWER_ATOMIC_FILE_RELATIVE_PATH,
                HOST_POWER_LOCK_CONTEXT_RELATIVE_PATH,
            ]
        );
        // Monitor access is another fixed host payload, with the same account.
        let ddc = Command::new("python3")
            .args(["-B", "-c", "import json, sys; from pathlib import Path; root = Path(sys.argv[1]); sys.path.insert(0, str(root / 'scripts')); import host_ddc_access; from host_power_access import Account; print(json.dumps([path for path, _ in host_ddc_access.files(root, Account('fixture', 1))]))"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).output().unwrap();
        assert!(
            ddc.status.success(),
            "{}",
            String::from_utf8_lossy(&ddc.stderr)
        );
        let ddc: Vec<String> = serde_json::from_slice(&ddc.stdout).unwrap();
        assert_eq!(
            ddc,
            [
                HOST_DDC_HELPER_RELATIVE_PATH,
                HOST_DDC_CONFIGURATION_RELATIVE_PATH,
                HOST_DDC_UDEV_RULE_RELATIVE_PATH
            ]
        );
        // The fixed console package has the same independent installed lifetime.
        let console = Command::new("python3")
            .args(["-B", "-c", "import json, sys; from pathlib import Path; root = Path(sys.argv[1]); sys.path.insert(0, str(root / 'scripts')); import host_console_login as console; from host_power_access import Account; print(json.dumps([path for path, _ in console.files(root, Account('fixture', 1))]))"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output().unwrap();
        assert!(
            console.status.success(),
            "{}",
            String::from_utf8_lossy(&console.stderr)
        );
        let console: Vec<String> = serde_json::from_slice(&console.stdout).unwrap();
        assert_eq!(
            console,
            [
                CONSOLE_LOGIN_TEMPLATE_RELATIVE_PATH,
                CONSOLE_LOGIN_ENTRY_RELATIVE_PATH,
                CONSOLE_LOGIN_POLICY_RELATIVE_PATH,
                "usr/share/wayland-sessions/seeddesk.desktop",
            ]
        );
        // The fixed root service also ships independently of the checkout.
        // Keep its package paths, socket templates and direct enrollment
        // group equal to the callers' compiled defaults.
        let privileged = Command::new("python3")
            .args(["-B", "-c", "import json, sys; from pathlib import Path; root = Path(sys.argv[1]); sys.path.insert(0, str(root / 'scripts')); import host_privileged_service as fixed; core = fixed; from host_power_access import Account; assert f'ExecStart=/usr/bin/python3 -I -B /{fixed.HELPER}' in fixed.UNIT; assert f'ListenStream={core.SOCKET_PATH}' in fixed.SOCKET_UNIT; print(json.dumps([path for path, _ in fixed.files(root, Account('fixture', 1)) if not path.startswith(fixed.MODULE_DIRECTORY + '/')] + [fixed.CENSUS_LIBRARY, fixed.MODULE_DIRECTORY, core.SOCKET_PATH, str(Path(core.SOCKET_PATH).parent), core.LOGIN_RECORD, core.LEAF]))"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output().unwrap();
        assert!(
            privileged.status.success(),
            "{}",
            String::from_utf8_lossy(&privileged.stderr)
        );
        let privileged: Vec<String> = serde_json::from_slice(&privileged.stdout).unwrap();
        let leaf = crate::resource_control::background_work_enrollment_kernel_group();
        assert_eq!(
            privileged,
            [
                PRIVILEGED_SERVICE_HELPER_RELATIVE_PATH,
                PRIVILEGED_SERVICE_CONFIGURATION_RELATIVE_PATH,
                PRIVILEGED_SERVICE_UNIT_RELATIVE_PATH,
                PRIVILEGED_SERVICE_SOCKET_UNIT_RELATIVE_PATH,
                PRIVILEGED_SERVICE_BOOT_DROP_IN_RELATIVE_PATH,
                PRIVILEGED_IO_SERVICE_UNIT_RELATIVE_PATH,
                PRIVILEGED_IO_SOCKET_UNIT_RELATIVE_PATH,
                PRIVILEGED_PRIORITY_SERVICE_UNIT_RELATIVE_PATH,
                PRIVILEGED_PRIORITY_SOCKET_UNIT_RELATIVE_PATH,
                PRIVILEGED_CENSUS_LIBRARY_RELATIVE_PATH,
                PRIVILEGED_SERVICE_MODULES_RELATIVE_DIRECTORY,
                PRIVILEGED_SERVICE_SOCKET_PATH,
                PRIVILEGED_SERVICE_RUNTIME_DIRECTORY,
                LOGIN_SESSION_PATH,
                leaf.as_str(),
            ]
        );
        let spawner = Command::new("python3")
            .args(["-B","-c","import json,sys; from pathlib import Path; root=Path(sys.argv[1]); sys.path.insert(0,str(root/'scripts')); import host_spawner; from host_power_access import Account; print(json.dumps([path for path,_ in host_spawner.files(root,Account('fixture',1))]+[host_spawner.EXECUTABLE,host_spawner.DIRECTORY]))"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).output().unwrap();
        assert!(
            spawner.status.success(),
            "{}",
            String::from_utf8_lossy(&spawner.stderr)
        );
        let fixed: Vec<String> = serde_json::from_slice(&spawner.stdout).unwrap();
        assert_eq!(
            fixed,
            [
                "usr/lib/systemd/system/user@1.service.d/60-seeddesk-io.conf",
                SPAWNER_ACCOUNT_RELATIVE_PATH,
                SPAWNER_MARKER_PATH.trim_start_matches('/'),
                SPAWNER_DISPLAY_MANAGER_ADOPTION_PATH.trim_start_matches('/'),
                BACKGROUND_WORK_VENDOR_UNIT_RELATIVE_PATH,
                HOST_RUNTIME_UNIT_RELATIVE_PATH,
                SPAWNER_GUARD_SYSUSERS_RELATIVE_PATH,
                "usr/lib/systemd/system/seeddesk-login-preparer.socket",
                "usr/lib/systemd/system/seeddesk-login-preparer@.service",
                "usr/lib/systemd/system/sockets.target.d/50-seeddesk-login-preparer.conf",
                "usr/share/seeddesk/selinux/seeddesk-login.cil",
                SPAWNER_EXECUTABLE_RELATIVE_PATH,
                SPAWNER_RELATIVE_DIRECTORY
            ]
        );
        for (_, value) in ALL {
            assert!(!value.contains(' '));
            assert!(!Path::new(value)
                .components()
                .any(|part| part == std::path::Component::ParentDir));
        }
    }

    #[test]
    fn table_rejects_shell_expansion_duplicate_keys_and_invalid_names() {
        for text in [
            "",
            "PATH=/a\nPATH=/b",
            "path=/a",
            "1PATH=/a",
            "PATH=$(id)",
            "PATH=/a;id",
            "PATH=../a b",
            "PATH=/a\n junk",
        ] {
            assert!(source::parse(text).is_err(), "{text:?}");
        }
        assert!(source::rust("PATH=/a")
            .unwrap()
            .contains("pub const PATH: &str"));
    }
}

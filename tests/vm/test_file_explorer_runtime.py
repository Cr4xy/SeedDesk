#!/usr/bin/env python3
"""Offline source contracts for File Explorer's Noble runtime complementing the full VM test:
packages are direct SeedDesk declarations and no Nemo recipe remains.
"""

from __future__ import annotations

import inspect
import re
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import host_requirements
import vm_test
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
from vm_acceptance.arch_guest import ARCH
from vm_acceptance.fedora_guest import FEDORA_44
from vm_acceptance import desktop_helpers
from vm_acceptance import xwayland


ROOT = Path(__file__).resolve().parents[2]
CONTROLLER_PREFLIGHT = ROOT / "src/bin/seeddeskctl/preflight.rs"
CONTROLLER_PREFLIGHT_HOST = ROOT / "src/bin/seeddeskctl/preflight/host.rs"
ACCOUNT_LAUNCH = ROOT / "scripts/run.sh"
DESKTOP_MANIFEST = ROOT / "crates/seeddesk-desktop/src/desktop/manifest.rs"
DEVICES = ROOT / "crates/apps/seeddesk-app-file-browser/src/devices.rs"
OPEN_FILE = ROOT / "crates/apps/seeddesk-app-services/src/open_file.rs"
ARCHIVE = ROOT / "crates/apps/seeddesk-app-file-ops/src/archive.rs"
# Every external program the toolkit runs on an untrusted file starts
# bubblewrap through the shared tool sandbox.
TOOL_SANDBOX = ROOT / "crates/seeddesk-tool-sandbox/src/lib.rs"
DESKTOP_POLKIT = ROOT / "crates/seeddesk-session-policy/src/polkit.rs"
WORKER = ROOT / "crates/apps/seeddesk-app-file-browser/src/worker.rs"

NOBLE_ARTIFACTS = {
    "sshfs": ("/usr/bin/sshfs",),
    "fuse3": ("/bin/fusermount3",),
    "openssh-client": (
        "/usr/bin/ssh",
        "/usr/bin/ssh-agent",
        "/usr/bin/ssh-add",
        "/usr/bin/ssh-keygen",
    ),
    "openssh-server": ("/usr/sbin/sshd",),
    "openssh-sftp-server": ("/usr/lib/openssh/sftp-server",),
    "udisks2": (
        "/usr/libexec/udisks2/udisksd",
        "/usr/lib/systemd/system/udisks2.service",
        "/usr/share/dbus-1/system-services/org.freedesktop.UDisks2.service",
        "/usr/share/dbus-1/system.d/org.freedesktop.UDisks2.conf",
        "/usr/share/polkit-1/actions/org.freedesktop.UDisks2.policy",
    ),
    "polkitd": (
        "/usr/lib/polkit-1/polkitd",
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/bin/pkcheck",
        "/usr/lib/systemd/system/polkit.service",
        "/usr/share/dbus-1/system-services/org.freedesktop.PolicyKit1.service",
        "/usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf",
        "/usr/lib/pam.d/polkit-1",
    ),
    "dbus-daemon": ("/usr/bin/dbus-daemon",),
    "util-linux": ("/usr/bin/lsblk",),
    "coreutils": ("/usr/bin/df",),
    "xdg-utils": ("/usr/bin/xdg-open",),
    "7zip": (
        "/usr/bin/7z",
        "/usr/lib/7zip/7z",
        "/usr/lib/7zip/7z.so",
    ),
    "dosfstools": ("/usr/sbin/mkfs.vfat",),
}


def rust_string_constant(source: Path, name: str) -> str:
    match = re.search(
        rf'const {re.escape(name)}: &str =\s*"([^"]*)";',
        source.read_text(encoding="utf-8"),
    )
    assert match is not None, f"{source} declares no {name}"
    return match.group(1)


class DirectGuestPackages(unittest.TestCase):
    def test_parented_chooser_tool_is_declared_by_each_recipe(self) -> None:
        # xev creates the same-launch parent; xwininfo exports its exact XID
        # and placement. Omitting the latter only produced a silent timeout.
        for recipe, packages in [(UBUNTU_24_04, ("x11-utils",)),
                                 (ARCH, ("xorg-xev", "xorg-xwininfo"))]:
            with self.subTest(recipe=recipe.name):
                for package in packages:
                    self.assertIn(package, recipe.guest_packages)

    def test_every_native_dependency_is_direct_and_none_is_nemo(self) -> None:
        expected = tuple(NOBLE_ARTIFACTS)
        self.assertEqual(UBUNTU_24_04.file_explorer_packages, expected)
        self.assertNotIn("nemo", UBUNTU_24_04.file_explorer_packages)
        for package in expected:
            with self.subTest(package=package):
                self.assertEqual(UBUNTU_24_04.guest_packages.count(package), 1)

    def test_no_system_file_manager_is_installed_or_declared(self) -> None:
        self.assertNotIn("nemo", UBUNTU_24_04.guest_packages)
        self.assertNotIn("/usr/bin/nemo", DESKTOP_MANIFEST.read_text(encoding="utf-8"))
        self.assertNotIn("NEMO_PATH", CONTROLLER_PREFLIGHT_HOST.read_text(encoding="utf-8"))

    def test_the_pinned_artifacts_are_mapped_to_the_direct_packages(self) -> None:
        self.assertEqual(UBUNTU_24_04.file_explorer_artifacts, NOBLE_ARTIFACTS)
        for recipe in (UBUNTU_24_04, ARCH, FEDORA_44):
            with self.subTest(recipe=recipe.name):
                self.assertIn("dosfstools", recipe.guest_packages)
                self.assertIn("dosfstools", recipe.file_explorer_packages)
                self.assertTrue(any(path.endswith("/mkfs.vfat")
                                    for path in recipe.file_explorer_artifacts["dosfstools"]))


class TransferGuestPackages(unittest.TestCase):
    NEEDS = (
        "virtual-filesystem-client", "virtual-filesystem-daemon",
        "virtual-filesystem-libraries", "virtual-filesystem-mtp",
        "virtual-filesystem-camera", "virtual-filesystem-fuse", "gio-runtime",
        "usb-device-library", "usb-library", "mtp-library", "mtp-device-rules",
        "mtp-device-probe", "camera-library", "camera-port-library",
        "userspace-filesystem-library", "userspace-filesystem", "session-services",
    )

    def test_transfer_components_are_install_requirements_in_every_guest(self):
        for recipe in (UBUNTU_24_04, ARCH):
            with self.subTest(recipe=recipe.name):
                requirements = host_requirements.load(ROOT, profile=recipe.name)
                providers = requirements.names_for_needs(self.NEEDS)
                self.assertEqual(set(recipe.transfer_device_packages), set(providers))
                self.assertEqual(set(recipe.transfer_device_artifacts), set(providers))
                self.assertEqual({package.tier for package in requirements.packages
                                  if package.need_id in self.NEEDS}, {"install"})
                self.assertTrue(all(recipe.guest_packages.count(package) == 1
                                    for package in providers))
                self.assertEqual(len(recipe.transfer_device_packages), len(providers))

    def test_transfer_artifacts_are_exact_unique_system_paths_and_keep_disk_checks_separate(self):
        for recipe in (UBUNTU_24_04, ARCH):
            with self.subTest(recipe=recipe.name):
                paths = [path for artifacts in recipe.transfer_device_artifacts.values()
                         for path in artifacts]
                self.assertEqual(len(paths), len(set(paths)))
                self.assertTrue(all(path.startswith(("/usr/", "/lib/", "/bin/"))
                                    and ".." not in Path(path).parts for path in paths))
                for leaf in ("gvfsd", "gvfsd-fuse", "gvfsd-mtp", "gvfsd-gphoto2",
                             "gvfs-mtp-volume-monitor", "gvfs-gphoto2-volume-monitor",
                             "libgvfsdbus.so", "libgioremote-volume-monitor.so",
                             "mtp-probe", "69-libmtp.rules", "69-libmtp.hwdb",
                             "70-uaccess.rules", "73-seat-late.rules"):
                    self.assertEqual(sum(Path(path).name == leaf for path in paths), 1, leaf)
                # Adding these data must not broaden the standing disk/service
                # case's old assertions into transfer-device coverage.
                disk_paths = [path for values in recipe.file_explorer_artifacts.values()
                              for path in values]
                self.assertFalse(any("gvfs" in path or "libmtp" in path for path in disk_paths))

    def test_pinned_recipe_abi_and_camera_rule_paths_remain_explicit(self):
        self.assertEqual(UBUNTU_24_04.transfer_device_artifacts["libfuse3-3"],
                         ("/lib/x86_64-linux-gnu/libfuse3.so.3",))
        self.assertIn("/usr/lib/libfuse3.so.4", ARCH.transfer_device_artifacts["fuse3"])
        self.assertIn("/usr/lib/udev/rules.d/60-libgphoto2-6t64.rules",
                      UBUNTU_24_04.transfer_device_artifacts["libgphoto2-6t64"])
        self.assertIn("/usr/lib/udev/hwdb.d/20-libgphoto2-6t64.hwdb",
                      UBUNTU_24_04.transfer_device_artifacts["libgphoto2-6t64"])
        self.assertIn("/usr/lib/udev/rules.d/40-gphoto.rules",
                      ARCH.transfer_device_artifacts["libgphoto2"])
        self.assertIn("/usr/lib/udev/hwdb.d/20-gphoto.hwdb",
                      ARCH.transfer_device_artifacts["libgphoto2"])


    def test_preflight_knows_every_recipes_seven_zip_layout(self):
        # Ubuntu's and Arch's /usr/bin/7z wraps /usr/lib/7zip/7z; Fedora's is
        # the program itself, with its codecs in /usr/libexec/7zip.
        preflight = CONTROLLER_PREFLIGHT_HOST.read_text(encoding="utf-8")
        engine = re.search(r"const SEVEN_ZIP_ENGINE: SystemExecutable = SystemExecutable \{\s*candidates: &\[([^\]]*)\]", preflight)
        plugin = re.search(r"const SEVEN_ZIP_PLUGIN: SystemRegularFile = SystemRegularFile \{\s*candidates: &\[([^\]]*)\]", preflight)
        engines = re.findall(r'"([^"]+)"', engine[1]) + (["/usr/bin/7z"] if "SEVEN_ZIP_PATH" in engine[1] else [])
        plugins = re.findall(r'"([^"]+)"', plugin[1])
        self.assertEqual(engines, ["/usr/lib/7zip/7z", "/usr/bin/7z"])
        for recipe in (UBUNTU_24_04, ARCH, FEDORA_44):
            artifacts = recipe.file_explorer_artifacts["7zip"]
            with self.subTest(recipe=recipe.name):
                self.assertEqual(artifacts[0], "/usr/bin/7z")
                # The recipe's engine is the first candidate its package installs.
                engine_path = next((path for path in artifacts[1:] if not path.endswith(".so")), "/usr/bin/7z")
                self.assertEqual(next(path for path in engines if path in artifacts), engine_path)
                codecs = [path for path in artifacts if path.endswith("/7z.so")]
                self.assertEqual(len(codecs), 1)
                self.assertEqual(next(path for path in plugins if path in artifacts), codecs[0])

    def test_preflight_knows_every_recipes_device_rules_and_hardware_database(self):
        # The controller's preflight refuses a host lacking these files, so
        # each guest recipe's own name for them must be one of its candidates:
        # Fedora names libgphoto2's 40-libgphoto2.rules and 20-gphoto2.hwdb.
        preflight = CONTROLLER_PREFLIGHT_HOST.read_text(encoding="utf-8")
        for recipe in (UBUNTU_24_04, ARCH, FEDORA_44):
            for path in (path for artifacts in recipe.transfer_device_artifacts.values() for path in artifacts
                         if path.startswith(("/usr/lib/udev/rules.d/", "/usr/lib/udev/hwdb.d/"))):
                with self.subTest(recipe=recipe.name, path=path):
                    self.assertIn(f'"{path}"', preflight)


class OneRuntimeContract(unittest.TestCase):
    def test_preflight_matches_every_executable_the_native_app_starts(self) -> None:
        # Polkit transport selection and trust are shared by the preflight and
        # agent, and exercised over filesystem fixtures in the Rust tests.
        for controller_name, app_source, app_name in [
            ("XDG_OPEN_PATH", OPEN_FILE, "XDG_OPEN"),
            ("DF_PATH", DEVICES, "DF"),
            ("SEVEN_ZIP_PATH", ARCHIVE, "SEVEN_ZIP_PATH"),
            ("BWRAP_PATH", TOOL_SANDBOX, "BUBBLEWRAP"),
        ]:
            with self.subTest(path=controller_name):
                self.assertEqual(
                    rust_string_constant(CONTROLLER_PREFLIGHT_HOST, controller_name),
                    rust_string_constant(app_source, app_name),
                )

    def test_preflight_names_the_pinned_service_artifacts(self) -> None:
        # The daemon's exact Ubuntu preference and directory fallbacks are
        # exercised over directory fixtures in system_executables_tests.rs.
        expected_constants = {
            "UDISKS_SYSTEMD_UNIT_PATH": NOBLE_ARTIFACTS["udisks2"][1],
            "UDISKS_DBUS_SERVICE_PATH": NOBLE_ARTIFACTS["udisks2"][2],
            "UDISKS_DBUS_POLICY_PATH": NOBLE_ARTIFACTS["udisks2"][3],
            "UDISKS_POLKIT_ACTIONS_PATH": NOBLE_ARTIFACTS["udisks2"][4],
            "POLKIT_DAEMON_PATH": NOBLE_ARTIFACTS["polkitd"][0],
            "POLKIT_AGENT_HELPER_PATH": NOBLE_ARTIFACTS["polkitd"][1],
            "POLKIT_CHECK_PATH": NOBLE_ARTIFACTS["polkitd"][2],
            "POLKIT_SYSTEMD_UNIT_PATH": NOBLE_ARTIFACTS["polkitd"][3],
            "POLKIT_DBUS_SERVICE_PATH": NOBLE_ARTIFACTS["polkitd"][4],
            "POLKIT_DBUS_POLICY_PATH": NOBLE_ARTIFACTS["polkitd"][5],
            "DBUS_DAEMON_PATH": NOBLE_ARTIFACTS["dbus-daemon"][0],
            "DF_PATH": NOBLE_ARTIFACTS["coreutils"][0],
            "XDG_OPEN_PATH": NOBLE_ARTIFACTS["xdg-utils"][0],
            "SEVEN_ZIP_PATH": NOBLE_ARTIFACTS["7zip"][0],
        }
        for name, expected in expected_constants.items():
            with self.subTest(name=name):
                source = CONTROLLER_PREFLIGHT_HOST
                constant = name
                if name == "POLKIT_AGENT_HELPER_PATH":
                    source = ROOT / "crates/seeddesk-core/src/host_software.rs"
                    constant = "POLKIT_AGENT_HELPER"
                    self.assertIn(
                        "use seeddesk::host_software::POLKIT_AGENT_HELPER as POLKIT_AGENT_HELPER_PATH;",
                        CONTROLLER_PREFLIGHT_HOST.read_text(encoding="utf-8"),
                    )
                self.assertEqual(rust_string_constant(source, constant), expected)

    def test_both_preflight_and_launch_refuse_an_incomplete_contract(self) -> None:
        preflight = CONTROLLER_PREFLIGHT.read_text(encoding="utf-8")
        launch = ACCOUNT_LAUNCH.read_text(encoding="utf-8")
        self.assertIn("verify_native_file_explorer_contract()", preflight)
        self.assertIn(
            '"$LAUNCH_CONTROLLER" preflight "$PREFLIGHT_MODE" --project-root "$ROOT"',
            launch,
        )

    def test_the_full_vm_exercises_packages_services_and_privilege_identity(self) -> None:
        login = inspect.getsource(xwayland.verify_the_desktop_login_session)
        self.assertIn("verify_native_file_explorer_runtime(guest)", login)
        runtime = inspect.getsource(xwayland.verify_native_file_explorer_runtime)
        self.assertIn("queries.owner", runtime)
        self.assertIn("verify_nemo_is_absent(guest)", runtime)
        self.assertIn("verify_native_polkit_helper(guest, recipe)", runtime)
        self.assertEqual([(fact.service, fact.user) for fact in UBUNTU_24_04.system_bus_services],
                         [("org.freedesktop.UDisks2", "root"), ("org.freedesktop.PolicyKit1", "polkitd")])

    def test_file_explorer_leaves_the_session_agent_to_the_desktop(self) -> None:
        worker = WORKER.read_text(encoding="utf-8")
        common_library = (
            ROOT / "crates/apps/seeddesk-app-file-browser/src/lib.rs"
        ).read_text(encoding="utf-8")
        self.assertNotIn("Agent::new", worker)
        self.assertNotIn("RegisterAuthenticationAgent", worker)
        self.assertNotIn("mod polkit", common_library)
        self.assertTrue(DESKTOP_POLKIT.is_file())
        self.assertIn("RegisterAuthenticationAgent", DESKTOP_POLKIT.read_text(encoding="utf-8"))

    def test_the_booted_guest_opens_a_directory_with_nemo_absent(self) -> None:
        absence = inspect.getsource(xwayland.verify_nemo_is_absent)
        self.assertIn("recipe.external_file_manager", absence)
        self.assertIn("recipe.package_queries.listed", absence)
        opening = inspect.getsource(
            desktop_helpers.verify_the_desktop_shows_and_opens_what_it_holds
        )
        self.assertIn("verify_nemo_is_absent(guest)", opening)
        self.assertIn('application_id="file-explorer"', opening)
        self.assertIn("arguments[1:] == [entry]", opening)


class PolkitHelperTransport(unittest.TestCase):
    def verify(self, recipe, status="0 4755\n", peer="0\n", socket_status=0):
        guest = Mock()
        guest.ssh.side_effect = [SimpleNamespace(returncode=0, stdout=status, stderr=""),
                                SimpleNamespace(returncode=socket_status, stdout=peer, stderr="fixture refusal")]
        with patch.object(xwayland, "discover_guest_executable", return_value="/usr/lib/polkit-1/polkit-agent-helper-1"):
            xwayland.verify_native_polkit_helper(guest, recipe)
        return guest

    def test_each_recipe_proves_its_own_root_transport(self):
        guest = self.verify(UBUNTU_24_04)
        self.assertEqual(guest.ssh.call_count, 1)
        self.assertEqual(UBUNTU_24_04.polkit_helper_mode_bits, 0o4001)
        guest = self.verify(ARCH, status="0 755\n")
        self.assertEqual(guest.ssh.call_count, 2)
        self.assertIn(ARCH.polkit_agent_socket, guest.ssh.call_args.args[0])
        self.assertIn("SO_PEERCRED", guest.ssh.call_args.args[0])
        for unit in ("polkit-agent-helper.socket", "polkit-agent-helper@.service"):
            self.assertIn("/usr/lib/systemd/system/" + unit,
                          ARCH.file_explorer_artifacts[ARCH.polkit_package])

    def test_setuid_recipe_refuses_an_ordinary_executable(self):
        with self.assertRaisesRegex(RuntimeError, "root-owned executable mode"):
            self.verify(UBUNTU_24_04, status="0 755\n")

    def test_both_transports_refuse_unsafe_helper_metadata(self):
        for recipe in (UBUNTU_24_04, ARCH):
            for status in ("1000 4755\n", "0 4775\n", "0 4757\n", "0 644\n", "0 invalid\n", ""):
                with self.subTest(recipe=recipe.name, status=status):
                    with self.assertRaisesRegex(RuntimeError, "root-owned executable mode"):
                        self.verify(recipe, status=status)

    def test_socket_recipe_refuses_missing_or_foreign_root_peer(self):
        for status, peer in [(1, ""), (0, "1000\n"), (0, ""), (0, "0\n1000\n"), (1, "0\n")]:
            with self.subTest(status=status, peer=peer):
                with self.assertRaisesRegex(RuntimeError, "no protected root peer"):
                    self.verify(ARCH, status="0 755\n", peer=peer, socket_status=status)

#!/usr/bin/env python3
"""The one list of what this machine needs, and everything that reads it.

`root/config/host-requirements.json` is what a person installs before the first
`sudo make run-fast`, what the launch checks before it compiles anything,
what the controller's preflight compiles in, what the job gate keys and
refuses on, and what `sudo make run-fast` installs. These
tests hold every other place that names a package to that list, so a new
dependency cannot reach one of them and not the others, and they drive the
install script against fake package tools.
"""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
import ctypes
import ctypes.util
from dataclasses import replace
import io
import json
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
from unittest.mock import patch

from gate_script_fixture import copy_gate_scripts
from root_test_fixture import (
    ROOT,
    assemblable,
    completed,
    load_module,
    parse_systemd_unit,
    seed_fake_census,
    seed_fake_spawner,
)

import atomic_file  # noqa: E402
import host_power_access  # noqa: E402
import host_ddc_access  # noqa: E402
import host_media_access  # noqa: E402
import host_requirements  # noqa: E402
import host_dependency_packages  # noqa: E402
import host_console_login  # noqa: E402
import host_privileged_service  # noqa: E402
import host_spawner  # noqa: E402
import host_unit_fixture  # noqa: E402
import host_network_service  # noqa: E402
import host_printing  # noqa: E402
import host_saved_builds  # noqa: E402

# The two login1 actions the packaged power rule grants the desktop account.
POWER_GRANTS = ("org.freedesktop.login1.power-off", "org.freedesktop.login1.reboot")


FIXTURE_RELEASE = "ubuntu-24.04"


def document(packages: list[dict], environment: list[str] | None = None) -> bytes:
    """A one-profile requirements document: each package is one need, mapped
    to its name and alternatives on the release FIXTURE_RELEASE."""
    needs, mappings = [], {}
    for index, package in enumerate(packages, 1):
        need = {"id": f"need-{index}", "tier": package["tier"], "for": package["for"]}
        if "minimum_version" in package:
            need["minimum_version"] = package["minimum_version"]
        needs.append(need)
        mappings[need["id"]] = {key: package[key] for key in ("name", "alternatives") if key in package}
    return json.dumps({"schema": 3, "needs": needs, "profiles": [{
        "id": "ubuntu", "backend": "dpkg", "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
        "family": [{"id": "ubuntu"}], "packages": mappings, "test_environment": environment or [],
        "releases": [{"id": FIXTURE_RELEASE, "validated": True,
                      "matches": [{"id": "ubuntu", "version_id": "24.04"}]}]}]}).encode()


class DependencyPackageTests(unittest.TestCase):
    def setUp(self) -> None:
        self.requirements, problems = host_requirements.parse(document([
            {"name": "build-essential", "tier": "install", "for": "builds"},
            {"name": "libavcodec60", "tier": "install", "for": "records",
             "alternatives": ["libavcodec-extra60"]},
            {"name": "pulseaudio", "tier": "development", "for": "tests"},
            {"name": "gdb", "tier": "development", "for": "tests"},
        ]), profile=FIXTURE_RELEASE)
        self.assertEqual(problems, [])
        assert self.requirements is not None

    def _check_stderr(self, wanted, present=None, *, quiet=False):
        with patch("sys.stderr", new_callable=io.StringIO) as diagnostic:
            status = host_dependency_packages.check(wanted, present, quiet=quiet)
        return status, diagnostic.getvalue()

    def test_each_claim_holds_its_complete_tier_and_development_depends_on_install(self) -> None:
        install, development = host_dependency_packages.claims(self.requirements, "development")
        self.assertEqual(host_dependency_packages.claims(self.requirements, "install"), (install,))
        self.assertEqual(install.dependencies, ("build-essential", "libavcodec60 | libavcodec-extra60"))
        self.assertEqual(development.dependencies, ("seeddesk-host-install", "gdb", "pulseaudio"))
        self.assertEqual(install.files[:-1], (*host_dependency_packages.kernel_files(ROOT),
                         *host_dependency_packages.USERNS.read(ROOT, DESKTOP_UID=str(host_power_access.invoking_account().uid)),
                         *host_dependency_packages.unlock_files(ROOT, self.requirements.unlock_pam_policy or "root/config/pam/seeddesk-unlock"),
                         *host_console_login.files(ROOT, host_power_access.invoking_account()),
                         *host_power_access.files(ROOT, host_power_access.invoking_account()),
                         *host_ddc_access.files(ROOT, host_power_access.invoking_account()),
                         *host_privileged_service.files(ROOT, host_power_access.invoking_account()),
                         *host_network_service.files(ROOT, host_power_access.invoking_account()),
                         *host_spawner.files(ROOT, host_power_access.invoking_account()),
                         *host_media_access.files(ROOT),
                         *host_printing.files(ROOT),
                         *host_saved_builds.files(ROOT),
                         (host_spawner.EXECUTABLE, "native source identity: " + host_spawner.identity(ROOT) + "\n"),
                         (host_privileged_service.CENSUS_LIBRARY,
                          "native source identity: " + host_privileged_service.census_identity(ROOT) + "\n")))
        self.assertEqual(install.files[-1][0], "usr/share/seeddesk/host-device-groups.json")
        # An unversioned edge lets install-only launches update the base claim
        # without removing or rewriting the installed development claim.
        self.assertEqual(development.dependencies[0], install.name)

    def test_every_profile_ships_each_device_unlock_policy_beside_its_password(self) -> None:
        sources = ("root/config/pam/seeddesk-unlock", "root/config/pam/seeddesk-unlock-arch",
                   "root/config/pam/seeddesk-unlock-fedora")
        for source in sources:
            with self.subTest(source=source):
                files = dict(host_dependency_packages.unlock_files(ROOT, source))
                password = files["usr/lib/seeddesk/unlock/default-service"]
                self.assertIn("\nauth ", password)
                for credential, module in (("fingerprint", "pam_fprintd.so"), ("security-key", "pam_u2f.so")):
                    derived = host_dependency_packages.device_unlock_policy(source, credential)
                    text = files[f"usr/lib/seeddesk/unlock/{credential}-service"]
                    self.assertEqual(text, f"# SeedDesk compiled default: {derived}\n"
                                     + (ROOT / derived).read_text())
                    rules = [line.split() for line in text.splitlines() if line and not line.startswith("#")]
                    self.assertEqual([rule[0] for rule in rules], ["auth", "account"])
                    self.assertEqual(rules[0][2], module)
                    # The device's account check is the password policy's own.
                    self.assertIn(" ".join(rules[1]), password)
        with self.assertRaises(host_requirements.RequirementsError):
            host_dependency_packages.device_unlock_policy("root/config/pam/other", "fingerprint")

    def test_console_template_preserves_the_pam_login_contract(self) -> None:
        # The generated installed artifact, not controller source text, is the
        # input systemd and pam_systemd consume.
        unit = dict(host_console_login.files(ROOT, host_power_access.invoking_account()))["usr/lib/systemd/system/seeddesk-login@.service"]
        # systemd permits repeated Environment=; collect these before parsing.
        environment = {line.partition("=")[2] for line in unit.splitlines() if line.startswith("Environment=")}
        parsed = parse_systemd_unit(unit, strict=False)
        self.assertEqual(parsed["Service"]["ExecStart"],
                         "/usr/bin/env /usr/lib/seeddesk/spawner/seeddesk-spawner --console-login %I")
        self.assertEqual(environment, {"LANG=C.UTF-8", "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
                         "XDG_SEAT=seat0", "XDG_VTNR=9", "XDG_SESSION_TYPE=wayland",
                         "XDG_SESSION_CLASS=user", "XDG_SESSION_DESKTOP=SeedDesk",
                         "XDG_CURRENT_DESKTOP=SeedDesk", "DESKTOP_SESSION=SeedDesk"})
        self.assertEqual(parsed["Service"]["StandardInput"], "null")
        self.assertEqual(parsed["Service"]["KillMode"], "control-group")
        self.assertEqual(parsed["Service"]["Restart"], "no")

    def test_host_policies_are_account_scoped_and_publish_no_backlight_rule(self) -> None:
        account = host_power_access.Account("fixture-user", 1001)
        console = dict(host_console_login.files(ROOT, account))
        rule = console["usr/share/polkit-1/rules.d/60-seeddesk-console-login.rules"]
        self.assertIn('subject.user !== "fixture-user"', rule)
        self.assertIn('!subject.local || !subject.active', rule)
        self.assertNotIn("__DESKTOP_ACCOUNT__", rule)
        other = dict(host_console_login.files(ROOT, host_power_access.Account("other", 1002)))
        self.assertNotEqual(rule, other["usr/share/polkit-1/rules.d/60-seeddesk-console-login.rules"])
        power = dict(host_power_access.files(ROOT, account))
        self.assertFalse([path for path in power if "udev" in path])
        self.assertNotIn("usr/lib/seeddesk/host-power-access.py", power)

    def test_power_rule_grants_only_own_shutdown_and_reboot_to_the_active_local_account(self) -> None:
        # Evaluate the installed JavaScript with polkit's Duktape engine,
        # already supplied by the declared Debian/Arch polkit dependency.
        library = ctypes.util.find_library("duktape")
        self.assertIsNotNone(library, "polkit's JavaScript engine is missing")
        engine = ctypes.CDLL(library)
        pointer = ctypes.c_void_p
        engine.duk_create_heap.argtypes = [pointer] * 5
        engine.duk_create_heap.restype = pointer
        engine.duk_destroy_heap.argtypes = [pointer]
        engine.duk_get_global_string.argtypes = [pointer, ctypes.c_char_p]
        engine.duk_push_lstring.argtypes = [pointer, ctypes.c_char_p, ctypes.c_size_t]
        engine.duk_pcall.argtypes = [pointer, ctypes.c_int]
        engine.duk_safe_to_lstring.argtypes = [pointer, ctypes.c_int, pointer]
        engine.duk_safe_to_lstring.restype = ctypes.c_char_p
        cases = []
        for user, local in [("fixture-user", True), ("other", True), ("fixture-user", False)]:
            for active in [False, True]:
                for action, details in [
                    *((grant, {}) for grant in POWER_GRANTS),
                    # Other logins and inhibitors keep the host's policy.
                    *((f"org.freedesktop.login1.{verb}-{scope}", {})
                      for verb in ("power-off", "reboot")
                      for scope in ("multiple-sessions", "ignore-inhibit")),
                    ("org.freedesktop.login1.suspend", {}),
                    ("org.freedesktop.login1.suspend-ignore-inhibit", {}),
                    ("org.freedesktop.login1.hibernate", {}),
                    ("unrelated", {}),
                    *(("org.freedesktop.systemd1.manage-units", {"unit": unit, "verb": verb})
                      for unit in ["poweroff.target", "reboot.target", "suspend.target", "arbitrary.service", ""]
                      for verb in ["start", "stop", "restart", "reload", ""]),
                    ("org.freedesktop.systemd1.manage-units", {}),
                ]:
                    expected = (user == "fixture-user" and local and active
                                and action in POWER_GRANTS)
                    cases.append({"subject": {"user": user, "local": local, "active": active},
                                  "action": action, "details": details, "expected": expected})
        account = host_power_access.Account("fixture-user", 1001)
        rule = dict(host_power_access.files(ROOT, account))["usr/share/polkit-1/rules.d/60-seeddesk-power.rules"]
        source = ("var rule; var polkit = {Result: {YES: 'yes'}, addRule: function(f) {rule = f;}};\n" + rule +
                  "\nJSON.stringify(" + json.dumps(cases) + ".map(function(c) {"
                  "return rule({id: c.action, lookup: function(k) {return c.details[k];}}, c.subject) === 'yes';}));")
        context = engine.duk_create_heap(None, None, None, None, None)
        self.assertTrue(context)
        try:
            engine.duk_get_global_string(context, b"eval")
            encoded = source.encode()
            engine.duk_push_lstring(context, encoded, len(encoded))
            status = engine.duk_pcall(context, 1)
            result = engine.duk_safe_to_lstring(context, -1, None).decode()
            self.assertEqual(status, 0, result)
            self.assertEqual(json.loads(result), [case["expected"] for case in cases])
        finally:
            engine.duk_destroy_heap(context)

    def test_privileged_package_installs_operation_modules_and_bounded_service(self) -> None:
        account = host_power_access.Account("fixture", 1001)
        payload = dict(host_privileged_service.files(ROOT, account))
        directory = host_privileged_service.MODULE_DIRECTORY
        expected = {directory + "/" + path.relative_to(ROOT / "root/privileged_service").as_posix()
                    for path in (ROOT / "root/privileged_service").rglob("*.py")
                    if path != ROOT / "root/privileged_service/entry.py"}
        self.assertEqual({path for path in payload if path.startswith(directory + "/")}, expected)
        self.assertIn(directory + "/operations/enrollment/__init__.py", payload)
        # Each unit allows @system-service and then denies the syscalls that
        # write another process through ptrace authority; systemd applies both.
        filters = ["SystemCallFilter=@system-service",
                   "SystemCallFilter=~process_vm_writev process_vm_readv ptrace pidfd_getfd"]
        def lines(path, key):
            return [line for line in payload[path].splitlines() if line.startswith(key + "=")]
        unit = parse_systemd_unit(payload["usr/lib/systemd/system/seeddesk-privileged.service"], strict=False)
        service = unit["Service"]
        self.assertEqual(lines("usr/lib/systemd/system/seeddesk-privileged.service", "SystemCallFilter"), filters)
        self.assertEqual(service["TasksMax"], "32")
        self.assertEqual(service["LimitNOFILE"], "256")
        self.assertEqual(service["MemoryMax"], "256M")
        self.assertEqual(service["RestartSec"], "2s")
        self.assertEqual(service["RuntimeDirectory"].split(),
                         ["seeddesk-privileged/hidraw", "seeddesk-privileged/dedicated-cores"])
        self.assertEqual(service["RuntimeDirectoryMode"], "0700")
        self.assertEqual(service["RuntimeDirectoryPreserve"], "yes")
        self.assertEqual(service["StateDirectory"].split(), ["seeddesk/crashes", "seeddesk/root-state-heartbeats"])
        self.assertEqual(service["StateDirectoryMode"], "0700")
        # CAP_SYS_RESOURCE makes the kernel record the inherited OOM score
        # floor; raising the current score alone lets account children lower it.
        # Without CAP_SYS_PTRACE, uid 0 cannot reach a more capable process's
        # /proc/<pid>/root or mem, so DAC override stays inside the sandbox.
        self.assertEqual(service["CapabilityBoundingSet"].split(), ["CAP_DAC_OVERRIDE", "CAP_SYS_RESOURCE"])
        self.assertEqual((service["User"], service["Group"]), ("root", "root"))
        for key in ("RestrictNamespaces", "LockPersonality", "MemoryDenyWriteExecute", "PrivateDevices",
                    "ProtectKernelModules", "ProtectKernelLogs", "ProtectClock", "ProtectKernelTunables", "RestrictSUIDSGID",
                    "RestrictRealtime", "ProtectHostname"):
            self.assertEqual(service[key], "yes")
        self.assertEqual(service["SystemCallArchitectures"], "native")
        self.assertEqual(service["ReadWritePaths"], "/sys/fs/cgroup")
        self.assertEqual(service["ReadOnlyPaths"].split(), ["-/sys/fs/cgroup/system.slice", "-/sys/fs/cgroup/init.scope",
                                                            "-/sys/fs/cgroup/machine.slice"])
        self.assertNotIn("PrivateNetwork", service)
        self.assertNotIn("ProcSubset", service)
        self.assertEqual(unit["Unit"]["Wants"].split(), ["seeddesk-privileged-io.socket", "seeddesk-privileged-priority.socket"])
        socket = parse_systemd_unit(payload["usr/lib/systemd/system/seeddesk-privileged.socket"])
        self.assertEqual((socket["Socket"]["SocketUser"], socket["Socket"]["SocketMode"]), ("1001", "0600"))
        # The unprivileged operation units: no uid 0, no write authority, and
        # only root (the control service) can reach their handoff sockets.
        for name, capabilities, role in [("seeddesk-privileged-io", ["CAP_SYS_PTRACE", "CAP_DAC_READ_SEARCH"], "process-io"),
                                         ("seeddesk-privileged-priority", ["CAP_SYS_NICE"], "priority")]:
            with self.subTest(unit=name):
                path = f"usr/lib/systemd/system/{name}.service"
                unit = parse_systemd_unit(payload[path], strict=False)
                service = unit["Service"]
                self.assertEqual(lines(path, "SystemCallFilter"), filters)
                self.assertEqual(service["ExecStart"], f"/usr/bin/python3 -I -B /{host_privileged_service.HELPER} {role}")
                self.assertEqual(service["DynamicUser"], "yes")
                self.assertNotIn("User", service)
                self.assertEqual(service["AmbientCapabilities"].split(), capabilities)
                self.assertEqual(service["CapabilityBoundingSet"].split(), capabilities)
                for key in ("NoNewPrivileges", "RestrictNamespaces", "RestrictRealtime", "LockPersonality",
                            "MemoryDenyWriteExecute", "PrivateDevices", "ProtectHostname", "ProtectKernelTunables",
                            "ProtectKernelModules", "ProtectKernelLogs", "ProtectControlGroups", "ProtectClock",
                            "RestrictSUIDSGID", "ProtectHome", "PrivateTmp"):
                    self.assertEqual(service[key], "yes")
                self.assertEqual(service["SystemCallArchitectures"], "native")
                self.assertEqual(service["ProtectSystem"], "strict")
                self.assertEqual(service["RestrictAddressFamilies"], "AF_UNIX")
                self.assertNotIn("ReadWritePaths", service)
                # CAP_SYS_PTRACE with a writable /proc could open
                # /proc/<pid>/mem for writing; the I/O unit only reads /proc.
                self.assertEqual(lines(path, "ReadOnlyPaths"),
                                 ["ReadOnlyPaths=/proc"] if "CAP_SYS_PTRACE" in capabilities else [])
                self.assertEqual(unit["Unit"]["PartOf"], "seeddesk-privileged.service")
                socket = parse_systemd_unit(payload[f"usr/lib/systemd/system/{name}.socket"])
                self.assertEqual(socket["Socket"]["ListenStream"], "/run/seeddesk-privileged/" + role)
                self.assertEqual(socket["Socket"]["SocketMode"], "0600")
                self.assertNotIn("SocketUser", socket["Socket"])
                self.assertNotIn("Install", socket)
        # Only priority touches no /sys, so only it can take a private network
        # namespace, whose /sys remount could hide the cgroup mount.
        priority = parse_systemd_unit(payload["usr/lib/systemd/system/seeddesk-privileged-priority.service"], strict=False)
        self.assertEqual((priority["Service"]["PrivateNetwork"], priority["Service"]["ProcSubset"]), ("yes", "pid"))
        prerm = (ROOT / "root/package/maintainers/prerm").read_text()
        for name in ("seeddesk-privileged-io", "seeddesk-privileged-priority"):
            self.assertIn(f" {name}.socket {name}.service", prerm)

    def test_package_login_refuses_disabled_accounts_and_hosts_without_account_mode_without_root_work(self):
        helper = load_module("package_console_fixture", ROOT / "root/package/console/console-login", register=False)

        @contextmanager
        def console_env(home, *, mode_effect=None, clear_env=True, extra=()):
            with ExitStack() as stack:
                stack.enter_context(patch.object(helper.os, "geteuid", return_value=1000))
                stack.enter_context(patch.object(helper.pwd, "getpwuid", return_value=SimpleNamespace(pw_dir=str(home))))
                stack.enter_context(patch.object(helper, "account_mode", return_value=None, side_effect=mode_effect))
                execute = stack.enter_context(patch.object(helper, "execute_program"))
                if clear_env:
                    stack.enter_context(patch.dict(helper.os.environ, {}, clear=True))
                for p in extra:
                    stack.enter_context(p)
                yield execute

        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            for account in (True, False):
                refusal = None if account else ValueError(helper.MISSING_RECORD_GUIDANCE)
                notice = io.StringIO()
                with self.subTest(account=account), console_env(
                    home, mode_effect=refusal, extra=(patch.object(helper.Path, "is_symlink", return_value=False), patch("sys.stderr", notice)),
                ) as execute:
                    if account:
                        self.assertEqual(helper.main([]), 1)
                    else:
                        with self.assertRaisesRegex(ValueError, "On a new installation, run sudo make run-fast"):
                            helper.main([])
                        execute.assert_not_called()
                        continue
                    self.assertIn("disabled", notice.getvalue())
                    self.assertIn("Run make run-fast", notice.getvalue())
                    self.assertEqual(len(notice.getvalue().splitlines()), 1)
                    execute.assert_not_called()
            selected = home / "runtime/session"
            helper.select_program(home, selected)
            with console_env(home) as execute:
                self.assertEqual(helper.main([]), 1)
                execute.assert_called_once_with(home, selected)
            # Only the protected reader's account-v1 answer admits a login.
            for reply, refusal in ((b"account-v1\n", None), (b"missing\n", "On a new installation"),
                                   (b"legacy\n", "could not be verified"), (b"legacy-rollback\n", "could not be verified")):
                with self.subTest(reply=reply), patch.object(helper.subprocess, "run", return_value=completed(reply, b"")):
                    if refusal is None:
                        self.assertIsNone(helper.account_mode())
                    else:
                        with self.assertRaisesRegex(ValueError, refusal):
                            helper.account_mode()
            with patch.object(helper.subprocess, "run", side_effect=subprocess.TimeoutExpired("spawner", 5)):
                with self.assertRaisesRegex(ValueError, "timed out"):
                    helper.account_mode()
            # The opener's PAM child only holds its login: it runs nothing and
            # ends once the opener closes its standard input.
            with console_env(
                home, mode_effect=AssertionError("queried"), clear_env=False,
                extra=(patch.object(helper.sys, "stdin", SimpleNamespace(buffer=io.BytesIO(b"anything\n"))),),
            ) as execute:
                self.assertEqual(helper.main(["-c", "account-v1"]), 0)
                execute.assert_not_called()

    def test_the_real_list_is_fully_claimed_including_alternatives(self) -> None:
        requirements = host_requirements.load(ROOT, profile="ubuntu-24.04")
        for claim in host_dependency_packages.claims(requirements, "development"):
            expected = {host_dependency_packages.dependency(package)
                        for package in requirements.in_tiers([claim.tier]) if package.not_applicable is None}
            if claim.tier == "development":
                expected.add("seeddesk-host-install")
            self.assertEqual(set(claim.dependencies), expected)

    def test_a_minimum_version_applies_to_each_alternative(self) -> None:
        package = host_requirements.Package(name="libpam0g", tier="install", purpose="unlock",
                                            alternatives=("other-pam",), minimum_version="1.4")
        self.assertEqual(host_dependency_packages.dependency(package), "libpam0g (>= 1.4) | other-pam (>= 1.4)")

    def test_versions_identify_dependencies_and_owned_files_not_prose_or_list_order(self) -> None:
        before = host_dependency_packages.claims(self.requirements, "development")
        reordered = replace(self.requirements, packages=tuple(
            replace(package, purpose="another explanation") for package in reversed(self.requirements.packages)))
        self.assertEqual(before, host_dependency_packages.claims(reordered, "development"))
        install, development = before
        changed = replace(install, dependencies=(*install.dependencies, "git"))
        self.assertNotEqual(install.version, changed.version)
        self.assertNotEqual(install.version, replace(install, dependencies=install.dependencies[1:]).version)
        self.assertNotEqual(install.version, replace(install, dependencies=("build-essential", "libavcodec60")).version)
        with_policy = host_dependency_packages.claims(self.requirements, "development", pulse_drop_ins=True)[1]
        self.assertNotEqual(development.version, with_policy.version)
        self.assertEqual(install.version, host_dependency_packages.claims(self.requirements, "install")[0].version)
        for profile in host_requirements.load_profiles(ROOT).values():
            backend = host_requirements.BACKENDS[profile.backend]
            for claim in host_dependency_packages.claims(assemblable(profile), "development"):
                self.assertTrue(backend.valid_claim_version(claim.version), claim.version)

    def test_claim_versions_use_native_packaging_grammars_without_host_tools(self) -> None:
        cases = {
            "dpkg": {
                True: ("1", "2.0+sha256.abc", "2:1.0~rc1-1+deb12u1", "1.0-beta-2", "1.0-0", "1.0-1~test"),
                False: ("", "abc", "x:1.0", "1:", "1.0-", "1.0-1_2", "1.0_2", "1.0/2", "1.0 2", "1.0\n", "1:2:3"),
            },
            "pacman": {
                True: ("1.0-1", "2.0.archive4.sha256.abc-1", "2:1.0_rc1+git-2.1", "v1.0-1", "0:1~rc-1"),
                False: ("", "1.0", "1.0-", "1.0-0", "1.0-1.0", "1.0-1.2.3", "1.0-rc1", "x:1.0-1", "1:2:3-1", "1.0-beta-1", "1/2-1", "1 2-1", "1.0-1\n"),
            },
            "dnf": {
                True: ("2.0-sha256.abc", "1.0-1", "1.0~rc1^git2-3.fc44", "v1-x_1"),
                False: ("", "1.0", "1.0-", "-1", "1.0-1-2", "1:1.0-1", "1.0/2-1", "1 0-1", "1.0-1\n", "1.0-.1"),
            },
        }
        with patch.object(subprocess, "run", side_effect=AssertionError("version grammar must not invoke a host tool")):
            for name, expected_cases in cases.items():
                for expected, versions in expected_cases.items():
                    for version in versions:
                        with self.subTest(backend=name, version=version):
                            self.assertEqual(host_requirements.BACKENDS[name].valid_claim_version(version), expected)

    def test_development_owns_only_additive_conditions_on_both_pulse_user_units(self) -> None:
        _, development = host_dependency_packages.claims(self.requirements, "development", pulse_drop_ins=True)
        self.assertEqual({path for path, _ in development.files}, {
            "usr/lib/systemd/user/pulseaudio.service.d/60-seeddesk-host-development.conf",
            "usr/lib/systemd/user/pulseaudio.socket.d/60-seeddesk-host-development.conf",
        })
        for _, content in development.files:
            # Do not reset any pre-existing condition, change the unit itself,
            # or depend on which socket won the login startup race.
            assignments = [line for line in content.splitlines() if line and not line.startswith("#")]
            self.assertEqual(assignments, ["[Unit]", "ConditionPathExists=!/usr/bin/pipewire-pulse"])
        without_pulse = replace(self.requirements, packages=tuple(
            package for package in self.requirements.packages if package.name != "pulseaudio"))
        self.assertEqual(host_dependency_packages.claims(without_pulse, "development", pulse_drop_ins=True)[1].files, ())

    def test_debian_development_keeps_qemus_machine_wide_units_for_libvirt_only(self) -> None:
        # Debian's QEMU enables and starts these units; SeedDesk's tests start
        # QEMU directly. Only additive triggering conditions: libvirt keeps them.
        with_qemu = replace(self.requirements, packages=(*self.requirements.packages, replace(
            self.requirements.packages[-1], name=host_dependency_packages.QEMU_PACKAGE)))
        _, development = host_dependency_packages.claims(with_qemu, "development")
        self.assertEqual({path for path, _ in development.files}, {
            "usr/lib/systemd/system/qemu-kvm.service.d/60-seeddesk-host-development.conf",
            "usr/lib/systemd/system/run-qemu.mount.d/60-seeddesk-host-development.conf",
        })
        for _, content in development.files:
            assignments = [line for line in content.splitlines() if line and not line.startswith("#")]
            self.assertEqual(assignments, ["[Unit]", "ConditionPathExists=|/usr/sbin/libvirtd",
                                           "ConditionPathExists=|/usr/sbin/virtqemud"])
        _, both = host_dependency_packages.claims(with_qemu, "development", pulse_drop_ins=True)
        self.assertEqual(len(both.files), 4)
        self.assertNotEqual(both.version, development.version)
        for profile in host_requirements.load_profiles(ROOT).values():
            _, real = host_dependency_packages.claims(assemblable(profile), "development")
            owned = {path for path, _ in real.files}
            with self.subTest(profile=profile.profile_id):
                if profile.backend == "dpkg":
                    self.assertTrue(set(host_dependency_packages.QEMU_PATHS) <= owned, owned)
                else:
                    self.assertFalse(set(host_dependency_packages.QEMU_PATHS) & owned, owned)

    def test_staged_claims_have_declared_payload_modes_and_maintainer_scripts(self) -> None:
        with tempfile.TemporaryDirectory() as temporary, patch.object(
                host_spawner, "package_bytes", side_effect=lambda root: (Path(temporary) / "fixture-spawner").read_bytes()), patch.object(
                host_privileged_service, "census_package_bytes", side_effect=lambda root: (Path(temporary) / "fixture-census.so").read_bytes()):
            fixture_binary = Path(temporary) / "fixture-spawner"
            atomic_file.write_bytes(fixture_binary, b"\x7fELF fixture account-built native spawner")
            fixture_census = Path(temporary) / "fixture-census.so"
            atomic_file.write_bytes(fixture_census, b"\x7fELF fixture account-built native census")
            for claim in host_dependency_packages.claims(self.requirements, "development", pulse_drop_ins=True):
                staging = host_requirements.BACKENDS["dpkg"].stage_claim(claim, Path(temporary))
                control = staging / "DEBIAN"
                self.assertEqual({path.name for path in control.iterdir()},
                                 {"control", *(name for name, _ in claim.maintainer_scripts)})
                self.assertEqual((control / "control").read_text(), claim.control)
                for name, content in claim.maintainer_scripts:
                    self.assertEqual((control / name).read_text(), content)
                    self.assertEqual((control / name).stat().st_mode & 0o777, 0o755)
                payload = [path for path in staging.rglob("*") if "DEBIAN" not in path.relative_to(staging).parts]
                self.assertEqual({str(path.relative_to(staging)) for path in payload if path.is_file()},
                                 {name for name, _ in claim.files})
                for path in payload:
                    self.assertEqual(path.stat().st_mode & 0o777,
                                     claim.payload_mode(str(path.relative_to(staging))) if path.is_file() else 0o755)
                for relative, content in claim.files:
                    if relative == host_spawner.EXECUTABLE:
                        self.assertEqual((staging / relative).read_bytes(), fixture_binary.read_bytes())
                    elif relative == host_privileged_service.CENSUS_LIBRARY:
                        self.assertEqual((staging / relative).read_bytes(), fixture_census.read_bytes())
                    else:
                        self.assertEqual((staging / relative).read_text(), content)

    def test_check_requires_the_exact_installed_claim_and_its_declared_dependencies(self) -> None:
        wanted = host_dependency_packages.claims(self.requirements, "development")
        installed = {claim.name: host_dependency_packages.InstalledClaim(claim.version, ", ".join(claim.dependencies))
                     for claim in wanted}
        with patch.object(host_dependency_packages, "installed_claims", return_value=installed):
            self.assertEqual(host_dependency_packages.check(wanted), 0)
        for present in ({}, {**installed, wanted[0].name: replace(installed[wanted[0].name], version="1.0")},
                        {**installed, wanted[1].name: replace(installed[wanted[1].name], dependencies="gdb")}):
            with self.subTest(present=present), patch.object(host_dependency_packages, "installed_claims", return_value=present):
                status, diagnostic = self._check_stderr(wanted)
                self.assertEqual(status, 3)
                self.assertIn("Install them with: sudo make run-fast", diagnostic)

    def test_existing_foreign_files_and_links_at_the_owned_paths_are_never_replaced(self) -> None:
        wanted = host_dependency_packages.claims(self.requirements, "development", pulse_drop_ins=True)
        development = wanted[1]
        relative, _ = development.files[0]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with patch.object(host_dependency_packages.subprocess, "run") as probe:
                host_dependency_packages.verify_host_files(wanted, root)
                probe.assert_not_called()
                target = root / relative
                target.parent.mkdir(parents=True)
                atomic_file.write_text(target, 'an existing administrator policy')
                for code, output in ((1, ''), (0, f'other-owner: /{relative}\n')):
                    probe.return_value = SimpleNamespace(returncode=code, stdout=output)
                    with self.assertRaisesRegex(host_requirements.RequirementsError, 'does not identify it as owned'):
                        host_dependency_packages.verify_host_files(wanted, root)
                    self.assertEqual(target.read_text(), 'an existing administrator policy')
                probe.return_value = SimpleNamespace(returncode=0, stdout=f'{development.name}: /{relative}\n')
                host_dependency_packages.verify_host_files(wanted, root)
                target.unlink()
                target.symlink_to(root / 'missing')
                with self.assertRaisesRegex(host_requirements.RequirementsError, 'not a regular file'):
                    host_dependency_packages.verify_host_files(wanted, root)
                self.assertTrue(target.is_symlink())

    def test_a_generator_refuses_archives_inside_the_checkout(self) -> None:
        with patch("sys.stderr", new_callable=io.StringIO) as diagnostic:
            status = host_dependency_packages.main(["--root", str(ROOT), "--profile", self.requirements.profile_id,
                                                    "build", "--tier", "install",
                                                    "--output", str(ROOT / "package-output")])
        self.assertEqual(status, 1)
        self.assertIn("outside the checkout", diagnostic.getvalue())
        self.assertFalse((ROOT / "package-output").exists())

    def test_pulse_policy_uses_apt_marks_after_claim_removal_and_keeps_existing_choices(self) -> None:
        installed = host_dependency_packages.InstalledClaim("old", "pulseaudio")
        with patch.object(host_dependency_packages.subprocess, "run") as query:
            self.assertTrue(host_requirements.BACKENDS["dpkg"].pulse_policy({}))
            query.assert_not_called()
            for automatic, expected in (("", False), ("pulseaudio\n", True), ("pulseaudio:amd64\n", True)):
                query.return_value = SimpleNamespace(returncode=0, stdout=automatic)
                self.assertEqual(host_requirements.BACKENDS["dpkg"].pulse_policy({"pulseaudio": installed}), expected)
                self.assertEqual(query.call_args.args[0], ["apt-mark", "showauto", "pulseaudio"])
            query.return_value = SimpleNamespace(returncode=1, stdout="")
            with self.assertRaisesRegex(host_requirements.RequirementsError, "automatic/manual mark"):
                host_requirements.BACKENDS["dpkg"].pulse_policy({"pulseaudio": installed})
            for owned, expected in ((host_dependency_packages.PULSE_PATHS, True), ((), False)):
                query.return_value = SimpleNamespace(returncode=0, stdout="\n".join("/" + path for path in owned))
                for configured in (True, False):
                    present = {"seeddesk-host-development": replace(installed, configured=configured)}
                    self.assertEqual(host_requirements.BACKENDS["dpkg"].pulse_policy(present), expected)
                    self.assertFalse(host_requirements.BACKENDS["dpkg"].pulse_policy(present, keep_pulseaudio=True))
            query.return_value = SimpleNamespace(returncode=1, stdout="")
            with self.assertRaisesRegex(host_requirements.RequirementsError, "audio policy"):
                host_requirements.BACKENDS["dpkg"].pulse_policy({"seeddesk-host-development": installed})

    def test_held_claims_are_installed_and_only_current_holds_are_accepted(self) -> None:
        wanted = host_dependency_packages.claims(self.requirements, "development")
        for status, counted in (("ii ", True), ("hi ", True), ("rc ", False), ("iU ", True), ("iF ", True), ("hU ", True), ("hiR", False)):
            output = "\n".join(f"{claim.name}\t{status}\t{claim.version}\t{', '.join(claim.dependencies)}"
                               for claim in wanted)
            with patch.object(host_dependency_packages.subprocess, "run",
                              return_value=SimpleNamespace(returncode=0, stdout=output)):
                present = host_dependency_packages.installed_claims([claim.name for claim in wanted])
            self.assertEqual(bool(present), counted)
            if status in ("iU ", "iF ", "hU "):
                self.assertTrue(all(not item.configured for item in present.values()))
                self.assertTrue(all(not present[claim.name].matches(claim) for claim in wanted))
            if status != "hi ":
                continue
            status_code, diagnostic = self._check_stderr(wanted, present)
            self.assertEqual(status_code, 0)
            self.assertEqual(host_dependency_packages.buildable_claims(wanted, present), ())
            self.assertIn("installed and held", diagnostic)
            present[wanted[0].name] = replace(present[wanted[0].name], version="old")
            status_code, diagnostic = self._check_stderr(wanted, present)
            self.assertEqual(status_code, 4)
            self.assertIn("apt-mark unhold seeddesk-host-install", diagnostic)
            with self.assertRaisesRegex(host_requirements.RequirementsError, "held and needs updating"):
                host_dependency_packages.buildable_claims(wanted, present)

    def test_quiet_current_holds_are_silent_and_stale_holds_report_before_any_installer(self) -> None:
        wanted = host_dependency_packages.claims(self.requirements, "install")
        claim = wanted[0]
        current = host_dependency_packages.InstalledClaim(claim.version, ", ".join(claim.dependencies), held=True)
        self.assertEqual(self._check_stderr(wanted, {claim.name: current}, quiet=True), (0, ""))
        status, diagnostic = self._check_stderr(wanted, {claim.name: replace(current, version="old")}, quiet=True)
        self.assertEqual(status, 4)
        self.assertIn("apt-mark unhold", diagnostic)
        self.assertNotIn("Install them with", diagnostic)

    def test_a_quiet_missing_claim_check_leaves_the_launch_to_print_one_note(self) -> None:
        wanted = host_dependency_packages.claims(self.requirements, "install")
        self.assertEqual(self._check_stderr(wanted, {}, quiet=True), (3, ""))


class NativeSpawnerPackageTests(unittest.TestCase):
    def setUp(self):
        self.binary = seed_fake_spawner(self, host_spawner, payload=b"account-built fixture binary", name="fixture-native")
        self.census = seed_fake_census(self, host_privileged_service, payload=b"account-built fixture census", name="fixture-census.so")

    def test_native_due_key_and_package_version_ignore_checkout_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            first = Path(temporary) / "first"
            second = Path(temporary) / "other-checkout"
            for root in (first, second):
                copy_gate_scripts(root, "host_dependency_packages.py")
            self.assertEqual(host_spawner.identity(first), host_spawner.identity(second))
            self.assertEqual(host_privileged_service.census_identity(first), host_privileged_service.census_identity(second))
            account = host_power_access.Account("desktop", 1234)
            for profile in ("ubuntu-24.04", "arch"):
                with self.subTest(profile=profile):
                    requirements = host_requirements.load(ROOT, profile=profile)
                    left = host_dependency_packages.claims(requirements, "install", root=first, account=account)[0]
                    right = host_dependency_packages.claims(requirements, "install", root=second, account=account)[0]
                    self.assertEqual((left.native_root, right.native_root), (first, second))
                    self.assertEqual(left.files, right.files)
                    self.assertEqual(left.maintainer_scripts, right.maintainer_scripts)
                    self.assertEqual(left.version, right.version)
                    self.assertEqual(left.control, right.control)
                    for _, content in left.files:
                        self.assertNotIn(str(first), content)
                        self.assertNotIn(str(second), content)

    def test_due_identity_names_only_declared_sources_and_recipe(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            copy_gate_scripts(root, "host_spawner.py", "host_privileged_service.py")
            before=host_spawner.identity(root)
            census_before=host_privileged_service.census_identity(root)
            atomic_file.write_text(root/"runtime.rs", "unrelated runtime change")
            self.assertEqual(before,host_spawner.identity(root))
            self.assertEqual(census_before,host_privileged_service.census_identity(root))
            source=root/host_spawner.SOURCES[0]
            atomic_file.write_bytes(source, source.read_bytes()+b"\n// changed declared root source\n")
            self.assertNotEqual(before,host_spawner.identity(root))
            self.assertEqual(census_before,host_privileged_service.census_identity(root))
            census_source=root/host_privileged_service.CENSUS_SOURCES[0]
            atomic_file.write_bytes(census_source, census_source.read_bytes()+b"\n// changed declared census source\n")
            self.assertNotEqual(census_before,host_privileged_service.census_identity(root))

    def test_io_delegation_is_additive_and_only_for_the_selected_account(self):
        for uid in (1234, 2345):
            files = dict(host_spawner.files(ROOT, host_power_access.Account("desktop", uid)))
            path = f"usr/lib/systemd/system/user@{uid}.service.d/60-seeddesk-io.conf"
            self.assertEqual([p for p in files if "/user@" in p], [path])
            self.assertEqual(dict(parse_systemd_unit(files[path])["Service"]),
                             {"delegate": "io", "ioaccounting": "yes"})

    def test_vendor_background_definition_is_dormant_and_install_keeps_live_group(self):
        account = host_power_access.Account("desktop", 1234)
        files = dict(host_spawner.files(ROOT, account))
        background = parse_systemd_unit(files["usr/lib/systemd/system/seeddesk-background-work.service"])
        self.assertEqual(background["Unit"]["PartOf"], "seeddesk-login@desktop.service")
        self.assertEqual(background["Service"]["ExecStart"], "/usr/bin/env /" + host_spawner.EXECUTABLE + " --background-work-holder")
        # SELinux gives a service started from a system program in /usr/bin
        # (bin_t) the service domain; the component itself is lib_t, which
        # would leave it in systemd's own. Every unit enters it through env.
        for path, body in files.items():
            if path.endswith(".service"):
                for line in body.splitlines():
                    if line.startswith(("ExecStart", "ExecStop", "ExecReload")) and host_spawner.EXECUTABLE in line:
                        self.assertIn("=/usr/bin/env /" + host_spawner.EXECUTABLE, line, path)
        self.assertEqual(background["Service"]["DelegateSubgroup"], "work")
        self.assertEqual(set(background["Service"]["Delegate"].split()), {"cpuset", "memory", "cpu", "io"})
        self.assertNotIn("Install", background)
        # systemd itself supplies the search order, independently of our unit
        # generator. A /run service wins while the transition publishes it.
        order = subprocess.run(["/usr/bin/systemd-analyze", "--system", "unit-paths"],
                               env={"PATH": "/usr/bin:/bin", "LANG": "C"}, check=True,
                               capture_output=True, text=True, timeout=10).stdout.splitlines()
        order = [str(Path(path).resolve()) for path in order]
        self.assertLess(order.index("/run/systemd/system"), order.index("/usr/lib/systemd/system"))
        for profile in ("ubuntu-24.04", "arch"):
            with self.subTest(profile=profile), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                live = root / "seeddesk-background-work.service"
                atomic_file.write_text(live, "existing transient holder, CPU mask and MemoryHigh")
                before = live.read_bytes()
                calls = root / "calls"
                recorder = root / "record-tool"
                atomic_file.write_text(recorder, "#!/usr/bin/python3\nimport json, os, sys\nfrom pathlib import Path\n" +
                    f"sys.path.insert(0, {str(ROOT / 'root/scripts')!r})\nimport atomic_file\n" +
                    "p=Path(os.environ['RECORD_CALLS'])\nprior=p.read_text() if p.exists() else ''\natomic_file.write_text(p,prior+json.dumps([Path(sys.argv[0]).name,*sys.argv[1:]])+'\\n')\n")
                recorder.chmod(0o755)
                for name in ("systemctl", "systemd-run", "udevadm", "python3", "systemd-sysctl", "apparmor_parser"):
                    (root / name).symlink_to(recorder)
                claim = host_dependency_packages.claims(host_requirements.load(ROOT, profile=profile), "install", account=account)[0]
                hook = dict(claim.maintainer_scripts)["postinst"]
                hook = hook.replace("/sys/fs/cgroup", str(root / "cgroup"))
                hook = hook.replace("/usr/bin/python3", str(root / "python3")).replace("/usr/lib/systemd/systemd-sysctl", str(root / "systemd-sysctl"))
                script = root / "postinst"
                atomic_file.write_text(script, hook)
                subprocess.run(["/bin/sh", str(script), "configure"], check=True,
                               env={"PATH": str(root) + ":/usr/bin:/bin", "RECORD_CALLS": str(calls)}, timeout=10)
                actions = [json.loads(line) for line in calls.read_text().splitlines()]
                self.assertIn(["systemctl", "daemon-reload"], actions)
                self.assertIn(["systemctl", "start", "seeddesk-host-runtime.service"], actions)
                self.assertTrue(all("seeddesk-background-work.service" not in action for action in actions))
                self.assertEqual(live.read_bytes(), before)

    def test_every_installed_unit_is_acyclic_with_systemd_defaults(self):
        account = host_power_access.Account("desktop", 1234)
        for profile, requirements in host_requirements.load_profiles(ROOT).items():
            with self.subTest(profile=profile), tempfile.TemporaryDirectory() as temporary:
                claim = host_dependency_packages.claims(assemblable(requirements), "install", account=account)[0]
                units = host_unit_fixture.units_for(claim.files)
                self.assertIsNone(host_unit_fixture.ordering_cycle(units))
                if requirements.capabilities["systemd-unit-verifier"]["available"]:
                    directory = host_unit_fixture.stage(Path(temporary), units)
                    selected = [name.replace("@.service", "@desktop.service") for name in units
                                if name.startswith("seeddesk-") or name == "seeddesk.service"]
                    verified = subprocess.run(
                        ["/usr/bin/systemd-analyze", "--root=" + temporary, "--man=no", "verify", *selected],
                        env={"PATH": "/usr/bin:/bin", "LANG": "C", "SYSTEMD_LOG_LEVEL": "warning"},
                        capture_output=True, text=True, timeout=30)
                    self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)
                    self.assertNotIn("ordering cycle", verified.stderr.lower())
                else:
                    print("systemd-unit-verifier is unavailable: explicit Python ordering graph checked " + profile)

    def test_ordering_check_rejects_the_landed_runtime_socket_cycle(self):
        files = dict(host_spawner.files(ROOT, host_power_access.Account("desktop", 1234)))
        runtime = "usr/lib/systemd/system/seeddesk-host-runtime.service"
        files[runtime] = files[runtime].replace("DefaultDependencies=no\n", "")
        cycle = host_unit_fixture.ordering_cycle(host_unit_fixture.units_for(files.items()))
        self.assertIsNotNone(cycle)
        self.assertIn("basic.target", cycle)
        self.assertIn("seeddesk-login-preparer.socket", cycle)
        self.assertIn("seeddesk-host-runtime.service", cycle)

    def test_missing_native_payload_never_reaches_archive_or_activation(self):
        claim = host_dependency_packages.claims(host_requirements.load(ROOT, profile="ubuntu-24.04"), "install", account=host_power_access.Account("desktop", 1234))[0]
        with tempfile.TemporaryDirectory() as temporary, patch.object(host_spawner, "package_bytes", side_effect=FileNotFoundError("missing native fixture")), patch.object(host_dependency_packages.subprocess, "run") as activate:
            with self.assertRaises(FileNotFoundError):
                host_dependency_packages.build(claim, Path(temporary))
            activate.assert_not_called()

    def test_preparer_restricts_nothing_its_login_inherits_and_upgrades_only_start_socket(self):
        account = host_power_access.Account("desktop", 1234)
        files=dict(host_spawner.files(ROOT,account))
        self.assertNotIn("usr/lib/systemd/system/seeddesk-spawner.service", files)
        self.assertNotIn("usr/lib/systemd/system/seeddesk-spawner.socket", files)
        socket = parse_systemd_unit(files["usr/lib/systemd/system/seeddesk-login-preparer.socket"])
        self.assertEqual(socket['Socket']['Accept'],'yes')
        self.assertEqual((socket['Socket']['SocketUser'],socket['Socket']['SocketMode']),('desktop','0600'))
        unit = parse_systemd_unit(files["usr/lib/systemd/system/seeddesk-login-preparer@.service"], strict=False)
        service=unit['Service']
        self.assertEqual(service['StandardInput'],'socket')
        self.assertEqual(service['KillMode'],'control-group')
        # The login's supervisor, broker and programs would inherit each of these.
        for key in ('NoNewPrivileges','CapabilityBoundingSet','SystemCallFilter','RestrictAddressFamilies','PrivateDevices',
                    'PrivateTmp','PrivateNetwork','IPAddressDeny','ProtectSystem','RestrictNamespaces'):
            self.assertNotIn(key,service)
        for profile, requirements in host_requirements.load_profiles(ROOT).items():
            with self.subTest(profile=profile):
                install=host_dependency_packages.claims(assemblable(requirements),"install",account=account)[0]
                postinst=dict(install.maintainer_scripts)['postinst']
                self.assertIn('systemctl start seeddesk-login-preparer.socket',postinst)
                self.assertNotIn('seeddesk-spawner.socket',postinst)

class DnfAccountQueryTests(unittest.TestCase):
    def test_account_queries_keep_dnf_log_and_metadata_out_of_the_home(self):
        backend = host_requirements.BACKENDS["dnf"]
        seen = []
        def run(command, **kwargs):
            seen.append([argument for argument in command if argument.startswith("--setopt=")])
            return subprocess.CompletedProcess(command, 0, "gcc\t16-1\n", "")
        with mock.patch.object(host_requirements.subprocess, "run", side_effect=run), \
                mock.patch.object(host_requirements.os, "geteuid", return_value=1000):
            backend.available_versions(["gcc"])
            backend.probe(["/usr/bin/dnf", "--dump-main-config"])
        self.assertEqual([[argument.split("=", 2)[1] for argument in private] for private in seen],
                         [["logdir", "cachedir"], ["logdir", "cachedir"]])
        self.assertFalse(Path(seen[0][0].split("=", 2)[2]).exists())
        seen.clear()
        with mock.patch.object(host_requirements.subprocess, "run", side_effect=run), \
                mock.patch.object(host_requirements.os, "geteuid", return_value=0):
            backend.probe(["/usr/bin/dnf", "--dump-main-config"])
        self.assertEqual(seen, [[]])


class TheListTests(unittest.TestCase):
    def setUp(self) -> None:
        self.requirements = host_requirements.load(ROOT, profile="ubuntu-24.04")
        self.declared = {need["id"] for need in json.loads((ROOT / host_requirements.REQUIREMENTS_FILE).read_bytes())["needs"]}

    def test_native_development_claim_includes_the_complete_graphical_vm_package(self) -> None:
        for profile, package, emulator_satisfies in (
            ('ubuntu-24.04', 'qemu-system-x86', True), ('arch', 'qemu-desktop', False),
        ):
            with self.subTest(profile=profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                need = next(p for p in requirements.packages if p.need_id == 'acceptance-virtual-machine')
                self.assertEqual(need.tier, 'development')
                self.assertEqual(requirements.names_for_needs(['acceptance-virtual-machine']), (package,))
                self.assertEqual(need.satisfied(lambda name: name == 'qemu-system-x86'), emulator_satisfies)
                self.assertIn(package, requirements.test_environment)
                install, development = host_dependency_packages.claims(requirements, 'development',
                    root=ROOT, account=host_power_access.Account('fixture', 1000), apparmor=False)
                self.assertNotIn(package, install.dependencies)
                self.assertEqual(development.dependencies.count(package), 1)

    def test_native_development_claim_includes_network_manager_introspection(self) -> None:
        for profile, package in (
            ('ubuntu-24.04', 'gir1.2-nm-1.0'),
            ('arch', 'libnm'),
            ('fedora-44', 'NetworkManager-libnm'),
        ):
            with self.subTest(profile=profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                need = next(p for p in requirements.packages if p.need_id == 'test-network-manager-introspection')
                self.assertEqual(need.tier, 'development')
                self.assertEqual(requirements.names_for_needs(['test-network-manager-introspection']), (package,))
                install, development = host_dependency_packages.claims(requirements, 'development',
                    root=ROOT, account=host_power_access.Account('fixture', 1000), apparmor=False)
                self.assertNotIn(package, install.dependencies)
                self.assertIn(package, development.dependencies)


class NativeMappingMinimumTests(unittest.TestCase):
    def source(self, backend, minimum):
        return {"schema": 3,
            "needs": [{"id": "sandbox", "tier": "install", "for": "sandbox inputs", "minimum_version": "0.10.0"}],
            "profiles": [{"id": "fixture", "backend": backend,
                "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
                "family": [{"id": "fixture", "release_from": "version_id"}],
                "packages": {"sandbox": {"name": "bubblewrap", "alternatives": ["bwrap-alternative"], "minimum_version": minimum}},
                "test_environment": [],
                "releases": [
                    {"id": "fixture-1", "validated": True, "matches": [{"id": "fixture", "version_id": "1"}]},
                    {"id": "fixture-2", "validated": False, "matches": [{"id": "fixture", "version_id": "2"}],
                     "packages": {"sandbox": {"name": "bubblewrap"}}}]},
                {"id": "other", "backend": backend,
                 "unlock_pam_policy": "root/config/pam/seeddesk-unlock",
                 "family": [{"id": "other"}], "test_environment": [],
                 "packages": {"sandbox": {"name": "bubblewrap"}},
                 "releases": [{"id": "other", "validated": True, "matches": [{"id": "other"}]}]}]}

    def test_native_override_is_local_and_other_mappings_fall_back_to_the_need(self):
        for backend, minimum in (("dpkg", "0.9.0-1ubuntu0.1"), ("pacman", "1:0.9_rc1-2"), ("dnf", "1:0.9^git-2.fc42")):
            with self.subTest(backend=backend):
                source = self.source(backend, minimum)
                profiles = host_requirements.parse_profiles(source)
                self.assertEqual([profiles[id][0].packages[0].minimum_version for id in ("fixture-1", "fixture-2", "other")],
                                 [minimum, "0.10.0", "0.10.0"])
                self.assertEqual(profiles.families[0].base.packages[0].minimum_version, minimum)
                requirement = profiles["fixture-1"][0]
                package = requirement.packages[0]
                self.assertEqual(host_requirements.minimum_versions(requirement.packages),
                                 {"bubblewrap": minimum, "bwrap-alternative": minimum})
                with mock.patch.object(host_requirements, "installed_packages", return_value=set()) as query:
                    self.assertEqual(host_requirements.probe_missing(requirement, ("install",)), (package,))
                    self.assertEqual(query.call_args.args[1], {"bubblewrap": minimum, "bwrap-alternative": minimum})
                    self.assertEqual(query.call_args.kwargs, {"backend": backend})
                compare = mock.Mock(return_value=False)
                self.assertEqual(host_requirements.unavailable(requirement, ("install",), {"bubblewrap": "0.8"}, compare), (package,))
                compare.assert_called_once_with("0.8", minimum)
                del source["needs"][0]["minimum_version"]
                profiles = host_requirements.parse_profiles(source)
                self.assertEqual(profiles["fixture-1"][0].packages[0].minimum_version, minimum)
                self.assertIsNone(profiles["fixture-2"][0].packages[0].minimum_version)

    def test_native_overrides_reject_invalid_versions_and_non_package_mappings(self):
        for backend, invalid in (("dpkg", "v0.9"), ("pacman", "0.9/bad"), ("dnf", "0.9-1-extra")):
            for minimum in (None, False, 3, "", "0.9 extra", "0.9\n", invalid):
                with self.subTest(backend=backend, minimum=minimum), self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.parse_profiles(self.source(backend, minimum))
            for kind in ("gap", "not_applicable"):
                source = self.source(backend, "0.9")
                source["profiles"][0]["packages"]["sandbox"] = {kind: "not available", "minimum_version": "0.9"}
                with self.subTest(backend=backend, kind=kind), self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.parse_profiles(source)

    def test_effective_minima_must_agree_for_a_shared_provider(self):
        source = self.source("dpkg", "0.9.0-1ubuntu0.1")
        source["needs"].append({"id": "second", "tier": "install", "for": "same provider", "minimum_version": "0.10.0"})
        for profile in source["profiles"]:
            profile["packages"]["second"] = {"name": "bubblewrap"}
        with self.assertRaisesRegex(host_requirements.RequirementsError, "conflicting minimum versions"):
            host_requirements.parse_profiles(source)

    def test_ubuntu_backport_updates_stale_packages_and_accepts_installed_mint_revision(self):
        profile = host_requirements.load(ROOT, profile="ubuntu-24.04")
        package = next(p for p in profile.packages if p.need_id == "application-sandbox")
        requirements = replace(profile, packages=(package,))
        claim = host_dependency_packages.claims(requirements, "install")[0]
        self.assertIn("bubblewrap (>= 0.9.0-1ubuntu0.1)", claim.dependencies)
        for version, sufficient in (("0.9.0-1build1", False), ("0.9.0-1ubuntu0.1", True), ("0.9.0-1ubuntu0.3", True)):
            def run(arguments, **keywords):
                if arguments[0] == "dpkg-query":
                    return subprocess.CompletedProcess(arguments, 0, f"bubblewrap\tii \t{version}\n", "")
                self.assertEqual(arguments, ["/usr/bin/dpkg", "--compare-versions", version, "ge", "0.9.0-1ubuntu0.1"])
                return subprocess.CompletedProcess(arguments, 0 if sufficient else 1, "", "")
            with self.subTest(version=version), mock.patch.object(host_requirements.subprocess, "run", side_effect=run):
                absent = host_requirements.probe_missing(requirements, ("install",))
            self.assertEqual(absent, () if sufficient else (package,))
            if absent:
                notice = host_requirements.describe(absent, None, "install", requirements.backend)
                self.assertIn("bubblewrap (>= 0.9.0-1ubuntu0.1)", notice)
                self.assertIn("sudo apt install bubblewrap", notice)

    def test_application_sandbox_declares_the_native_option_floor(self):
        for profile, minimum in (("ubuntu-24.04", "0.9.0-1ubuntu0.1"), ("fedora-44", "0.12.0"), ("arch", "0.12.0")):
            with self.subTest(profile=profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                package = next(p for p in requirements.packages if p.need_id == "application-sandbox")
                self.assertEqual(package.minimum_version, minimum)


class DistributionProfilesTests(unittest.TestCase):
    def profile(self, id: str) -> host_requirements.Requirements:
        return host_requirements.load(ROOT, profile=id)

    def test_native_library_discovery_accepts_only_declared_installed_providers(self):
        for identity in (
            'ID=ubuntu\nVERSION_ID=24.04\n',
            'ID=linuxmint\nID_LIKE="ubuntu debian"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n',
        ):
            with tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / 'os-release'
                atomic_file.write_text(path, identity)
                profile = host_requirements.load(ROOT, os_release=path)
            discovery = next(p for p in profile.packages if p.need_id == 'native-library-discovery')
            requirements = replace(profile, packages=(discovery,))
            claim = host_dependency_packages.claims(requirements, 'install')[0]
            self.assertEqual(claim.dependencies, ('pkg-config | pkgconf',))
            self.assertIn('Depends: pkg-config | pkgconf\n', claim.control)
            for output, expected in (
                ('pkg-config\tii \t1.8.1-2build1\n', ()),
                ('pkgconf:amd64\tii \t1.8.1-2build1\n', ()),
                ('pkg-config\trc \t1.8.1-2build1\npkgconf\tii \t1.8.1-2build1\n', ()),
                ('pkgconf-bin\tii \t1.8.1-2build1\n', ('pkg-config',)),
                ('pkgconf\trc \t1.8.1-2build1\n', ('pkg-config',)),
            ):
                with self.subTest(identity=identity, output=output), mock.patch.object(
                    host_requirements.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 1, output, ''),
                ) as query:
                    absent = host_requirements.probe_missing(requirements, ['install'])
                    self.assertEqual(tuple(p.name for p in absent), expected)
                    self.assertEqual(query.call_args.args[0][-2:], ['pkg-config', 'pkgconf'])


class UnvalidatedSetupTests(unittest.TestCase):
    RESOLUTE = 'ID=ubuntu\nVERSION_ID="26.04"\nUBUNTU_CODENAME=resolute\n'
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.os_release = Path(directory.name) / 'os-release'
        atomic_file.write_text(self.os_release, self.RESOLUTE)
        self.requirements = host_requirements.load(ROOT, os_release=self.os_release)
        self.commands = []
    def test_setup_asks_the_repositories_before_installing_anything(self):
        import root_setup_account
        with mock.patch.object(host_requirements, 'load', return_value=self.requirements), \
                mock.patch.object(host_requirements, 'release_availability',
                                  return_value=(self.requirements.packages[0],)) as availability, \
                mock.patch.object(root_setup_account.subprocess, 'run', side_effect=AssertionError('setup continued')):
            with self.assertRaisesRegex(host_requirements.RequirementsError, 'source-control: git'):
                root_setup_account.status(ROOT, 'install')
        availability.assert_called_once_with(self.requirements, ('install',))
        stderr = io.StringIO()
        finished = subprocess.CompletedProcess([], 0, json.dumps({'due': False}) + '\n', '')
        with mock.patch.object(host_requirements, 'load', return_value=self.requirements), \
                mock.patch.object(host_requirements, 'release_availability', return_value=()), \
                mock.patch.object(root_setup_account.subprocess, 'run', return_value=finished), \
                mock.patch('sys.stderr', stderr):
            self.assertEqual(root_setup_account.status(ROOT, 'development'), {'due': False})
        self.assertEqual(stderr.getvalue().strip(), host_requirements.release_notice(self.requirements))


class CrashProviderReplacementTests(unittest.TestCase):
    def test_conflicts_are_profile_data_and_absent_hosts_need_no_consent(self):
        import host_provider_replacements as replacements
        profile = host_requirements.load(ROOT, profile="ubuntu-24.04")
        crash = next(p for p in profile.packages if p.need_id == "crash-reports")
        self.assertEqual(crash.replaces, ("apport-core-dump-handler",))
        with mock.patch.object(host_requirements, "installed_packages", return_value=set()):
            self.assertEqual(replacements.replacement_targets(profile, "install"), [])
        with mock.patch.object(host_requirements, "installed_packages", return_value={"apport-core-dump-handler"}):
            self.assertEqual(replacements.replacement_targets(profile, "development"), [("systemd-coredump", "apport-core-dump-handler")])
        raw = json.loads((ROOT / host_requirements.REQUIREMENTS_FILE).read_text())
        for value in (None, "apport", ["systemd-coredump"], ["apport", "apport"], ["-remove"]):
            edited = json.loads(json.dumps(raw))
            edited["profiles"][0]["packages"]["crash-reports"]["replaces"] = value
            parsed, problems = host_requirements.parse(json.dumps(edited).encode(), profile="ubuntu-24.04")
            self.assertIsNone(parsed)
            self.assertTrue(problems)

    def test_consent_requires_literal_yes_or_the_explicit_option(self):
        import host_provider_replacements as replacements
        class Terminal(io.StringIO):
            def isatty(self):
                return True
        for answer in ("", "y\n", "no\n", "YES\n"):
            output = Terminal()
            with self.assertRaisesRegex(host_requirements.RequirementsError, "Nothing was changed.*--replace-crash-handler"):
                replacements.consent(input=Terminal(answer), output=output)
            self.assertIn("for every program on this computer", output.getvalue())
            self.assertIn("System program problem detected", output.getvalue())
        replacements.consent(input=Terminal("yes\n"), output=Terminal())
        with self.assertRaises(host_requirements.RequirementsError):
            replacements.consent(input=io.StringIO("yes\n"), output=io.StringIO())
        replacements.consent(accepted=True, input=io.StringIO(), output=io.StringIO())


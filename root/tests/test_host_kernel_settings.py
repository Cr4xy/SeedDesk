"""The fixed package helper against deterministic kernel-file fixtures."""

import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "root/scripts"))
import atomic_file
import host_kernel_settings as policy
import host_dependency_packages as packages
import host_requirements

# The kernel settings package's installed names and maintainer scripts.
KERNEL_SERVICE = "seeddesk-host-kernel-settings.service"
KERNEL_SYSCTL = "usr/lib/sysctl.d/60-seeddesk-host-install.conf"
KERNEL_POSTINST = (ROOT / "root/package/maintainers/kernel-postinst").read_text().replace("__DESKTOP_UID__", "1234")
KERNEL_POSTRM = dict(packages.MAINTAINERS.read(ROOT, DESKTOP_UID="1234", **packages.namespace_hook_values(), ACCESS_GRANTS=""))["postrm"]


class HostKernelSettingsTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.settings = json.loads((ROOT / "root/config/host-kernel-settings.json").read_text())
        self.write(policy.INOTIFY_PATH, "128\n")
        self.write("proc/sys/kernel/task_delayacct", "1\n")
        (self.root / "sys/block").mkdir(parents=True)

    def write(self, path, value):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(target, value)

    def device(self, name, number, queue=True):
        self.write(f"sys/block/{name}/dev", number + "\n")
        if queue:
            (self.root / "sys/block" / name / "mq").mkdir()

    def test_the_floor_is_exact_and_higher_allowances_are_never_lowered(self):
        for before, after in ((128, 1024), (0, 1024), (1023, 1024), (1024, 1024), (16384, 16384)):
            self.write(policy.INOTIFY_PATH, str(before) + "\n")
            with contextlib.redirect_stdout(io.StringIO()) as output:
                policy.apply_inotify_floor(self.root, self.settings["inotify_instances_floor"])
            self.assertEqual(policy.number_at(self.root / policy.INOTIFY_PATH), after)
            event = json.loads(output.getvalue())["fields"]
            self.assertEqual(event["event"], "host_limit_raised" if before < 1024 else "host_limit_sufficient")

    def test_missing_and_malformed_interfaces_are_never_created_or_overwritten(self):
        path = self.root / policy.INOTIFY_PATH
        path.unlink()
        with self.assertRaises(OSError):
            policy.apply_inotify_floor(self.root, 1024)
        self.assertFalse(path.exists())
        for contents in ("", "-1\n", "0128\n", "128\n256\n", "1" * 65):
            self.write(policy.INOTIFY_PATH, contents)
            with self.assertRaises(ValueError):
                policy.apply_inotify_floor(self.root, 1024)
            self.assertEqual(path.read_text(), contents)

    def test_every_namespace_and_multipath_queue_gets_one_write_and_late_arrivals_use_the_same_policy(self):
        for name, number, queue in (("nvme0n1", "259:1", True), ("nvme1n2", "259:2", True),
                                    ("nvme2n1", "259:3", False), ("nvme2c4n1", "259:4", True),
                                    ("sda", "8:0", True), ("dm-0", "252:0", False)):
            self.device(name, number, queue)
        self.write(policy.QOS_PATH, "")
        # A native multipath path can have a queue but no MAJ:MIN address.
        (self.root / "sys/block/nvme2c5n1/mq").mkdir(parents=True)
        states = {}
        writes = []
        original = policy.write_setting

        def kernel_write(path, value):
            if path == self.root / policy.QOS_PATH:
                number, qos = value.strip().split(" ", 1)
                states[number] = qos
                writes.append(value)
                self.write(policy.QOS_PATH, "".join(f"{number} {qos}\n" for number, qos in states.items()))
            else:
                original(path, value)

        with patch.object(policy, "write_setting", side_effect=kernel_write), contextlib.redirect_stdout(io.StringIO()):
            policy.apply_boot(self.root, self.settings)
            self.assertEqual(set(states), {"259:1", "259:2", "259:4"})
            self.assertEqual(len(writes), 3)
            # Repeated udev change events must leave already matching values.
            policy.apply_boot(self.root, self.settings)
            self.assertEqual(len(writes), 3)
            self.device("nvme9n1", "259:9")
            self.assertTrue(policy.effective_failures(self.root, self.settings))
            policy.apply_nvme(self.root, "nvme9n1", self.settings["io_cost_qos"])
            self.assertEqual(len(writes), 4)
            self.assertEqual(policy.effective_failures(self.root, self.settings), [])
        for qos in states.values():
            self.assertEqual(qos, self.settings["io_cost_qos"])
            self.assertIn("min=100.00", qos)
        for name in ("../nvme0n1", "nvme0n1p1", "sda"):
            with self.assertRaises(ValueError):
                policy.apply_nvme(self.root, name, self.settings["io_cost_qos"])

    def test_a_missing_cost_controller_is_only_needed_for_nvme_queues(self):
        with contextlib.redirect_stdout(io.StringIO()):
            policy.apply_boot(self.root, self.settings)
        self.assertEqual(policy.effective_failures(self.root, self.settings), [])
        self.device("nvme0n1", "259:1")
        with contextlib.redirect_stderr(io.StringIO()):
            issues = policy.effective_failures(self.root, self.settings)
        self.assertEqual(len(issues), 1)
        self.assertTrue(issues[0].startswith("cannot check NVMe I/O cost control:"))
        with self.assertRaises(OSError):
            policy.apply_nvme(self.root, "nvme0n1", self.settings["io_cost_qos"])
        self.assertFalse((self.root / policy.QOS_PATH).exists())

    def test_advisory_settings_are_reported_without_writing_or_blocking_inspection(self):
        self.write(policy.INOTIFY_PATH, "1024\n")
        for relative, label, contents in (
            ("proc/sys/kernel/task_delayacct", "disk-wait accounting", "0\n"),
            ("proc/sys/kernel/task_delayacct", "disk-wait accounting", "unknown\n"),
            ("proc/sys/kernel/task_delayacct", "disk-wait accounting", None),
            (policy.INOTIFY_PATH, "directory-watch allowance", "128\n"),
            (policy.INOTIFY_PATH, "directory-watch allowance", "unknown\n"),
            (policy.INOTIFY_PATH, "directory-watch allowance", None),
        ):
            path = self.root / relative
            if contents is None:
                path.unlink()
            else:
                self.write(relative, contents)
            with contextlib.redirect_stderr(io.StringIO()) as output:
                issues = policy.effective_failures(self.root, self.settings)
            self.assertEqual(issues, [])
            self.assertIn(label, output.getvalue())
            self.assertEqual(path.read_text() if path.exists() else None, contents)

    def test_account_inspection_reads_each_addressable_nvme_queue_without_changing_state(self):
        self.write(policy.INOTIFY_PATH, "16384\n")
        self.device("nvme0n1", "259:1")
        self.device("nvme0c4n1", "259:4")
        self.device("nvme1n1", "259:2", queue=False)
        self.device("sda", "8:0")
        (self.root / "sys/block/nvme0c5n1/mq").mkdir(parents=True)
        qos = " ".join(reversed(self.settings["io_cost_qos"].split()))
        matched = f"259:1 extra=kept {qos}\n259:4 {qos}\n"
        for state, expected in ((matched, []), (f"259:1 {qos}\n", [
            "I/O cost control is not configured for nvme0c4n1 (259:4)",
        ]), (matched.replace("min=100.00", "min=99.00", 1), [
            "I/O cost control is not configured for nvme0n1 (259:1)",
        ])):
            self.write(policy.QOS_PATH, state)
            before = {path.relative_to(self.root): path.read_bytes()
                      for path in self.root.rglob("*") if path.is_file()}
            with patch.object(policy, "write_setting", side_effect=AssertionError("inspection must only read")), \
                    contextlib.redirect_stderr(io.StringIO()) as warnings:
                self.assertEqual(policy.effective_failures(self.root, self.settings), expected)
            self.assertEqual(warnings.getvalue(), "")
            self.assertEqual({path.relative_to(self.root): path.read_bytes()
                              for path in self.root.rglob("*") if path.is_file()}, before)

    def test_a_current_package_still_offers_the_one_step_repair_for_missing_effective_settings(self):
        wanted = packages.claims(host_requirements.load(ROOT, identity={"ID": "ubuntu", "VERSION_ID": "24.04"}), "install")
        # Advisory settings alone cannot make the installer fail.
        with contextlib.redirect_stderr(io.StringIO()) as output:
            self.assertEqual(packages.check_effective_settings(wanted, self.root), 0)
        self.assertIn("directory-watch allowance", output.getvalue())
        self.device("nvme0n1", "259:1")
        with contextlib.redirect_stderr(io.StringIO()) as output:
            self.assertEqual(packages.check_effective_settings(wanted, self.root), 3)
        self.assertIn("sudo systemctl restart", output.getvalue())
        self.assertIn("sudo make run-fast", output.getvalue())
        self.assertIn("stay until reboot", output.getvalue())

    def test_package_configuration_and_removal_dispatch_only_the_declared_host_operations(self):
        commands = self.root / "commands"
        commands.mkdir()
        record = self.root / "dispatches"
        for name in ("systemctl", "systemd-run", "udevadm", "systemd-sysctl"):
            command = commands / name
            atomic_file.write_text(command, "#!/usr/bin/python3\nimport os,sys\nfrom pathlib import Path\n"
                                   + f"sys.path.insert(0, {str(ROOT / 'root/scripts')!r})\nimport atomic_file\n"
                                   + "path=Path(os.environ['DISPATCHES'])\n"
                                   + "prior=path.read_text() if path.exists() else ''\n"
                                   + "atomic_file.write_text(path, prior + Path(sys.argv[0]).name + ' ' + ' '.join(sys.argv[1:]) + '\\n')\n"
                                   + "sys.exit(int(os.environ.get('STATUS', '0')))\n")
            command.chmod(0o755)
        environment = {"PATH": str(commands) + ":/usr/bin:/bin", "DISPATCHES": str(record)}
        script = self.root / "maintainer-script"
        # Confine every kernel observation and command to the fixture.
        install = KERNEL_POSTINST.replace("/sys/fs/cgroup", str(self.root / "cgroup")).replace(
            "/usr/lib/systemd/systemd-sysctl", "systemd-sysctl")
        atomic_file.write_text(script, install)
        subprocess.run(["/bin/sh", os.fspath(script), "configure"], env=environment, check=True)
        self.assertEqual(record.read_text().splitlines(), [
            "systemctl unmask --runtime --no-reload seeddesk-login@.service",
            "systemctl daemon-reload", "udevadm control --reload-rules",
            f"systemd-sysctl /{KERNEL_SYSCTL}",
            f"systemctl restart {KERNEL_SERVICE}",
        ])
        manager = "cgroup/user.slice/user-1234.slice/user@1234.service"
        self.write("cgroup/io.stat", "")
        for active, available in ((False, False), (True, False), (True, True)):
            if active:
                self.write(manager + "/cgroup.controllers", "cpu memory pids")
            if available:
                self.write(manager + "/io.stat", "")
            atomic_file.write_text(record, "")
            subprocess.run(["/bin/sh", os.fspath(script), "configure"], env=environment, check=True)
            calls = record.read_text().splitlines()
            refresh = [call for call in calls if call.startswith("systemd-run ")]
            if active and not available:
                self.assertEqual(refresh, [
                    "systemd-run --quiet --wait --collect --unit=seeddesk-refresh-user-io.service "
                    "--slice=user-1234.slice --property=IOAccounting=yes --property=RuntimeMaxSec=30s --uid=1234 "
                    "--setenv=XDG_RUNTIME_DIR=/run/user/1234 /usr/bin/systemctl --user daemon-reexec"
                ])
                self.assertLess(calls.index("systemctl daemon-reload"), calls.index(refresh[0]))
                result = subprocess.run(["/bin/sh", os.fspath(script), "configure"],
                                        env=dict(environment, STATUS="1"), capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("disk priority for running user services could not be refreshed", result.stderr)
                self.assertEqual(record.read_text().splitlines()[-1], f"systemctl restart {KERNEL_SERVICE}")
            else:
                self.assertEqual(refresh, [])
        for action in ("remove", "purge", "upgrade"):
            atomic_file.write_text(record, "")
            atomic_file.write_text(script, KERNEL_POSTRM)
            subprocess.run(["/bin/sh", os.fspath(script), action], env=environment, check=True)
            self.assertEqual(record.read_text().splitlines(),
                             [] if action == "upgrade" else ["systemctl daemon-reload", "udevadm control --reload-rules"])

        for body, action, expected_warnings in ((install, "configure", 5),
                                                (KERNEL_POSTRM, "remove", 2),
                                                (KERNEL_POSTRM, "purge", 2)):
            atomic_file.write_text(script, body.replace("/usr/lib/systemd/systemd-sysctl", "systemd-sysctl"))
            result = subprocess.run(["/bin/sh", os.fspath(script), action],
                                    env=dict(environment, STATUS="1"), capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr.count("SeedDesk warning:"), expected_warnings)

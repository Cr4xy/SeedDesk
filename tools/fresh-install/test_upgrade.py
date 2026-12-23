"""Unit tests for upgrade_guest.py and keyboard_input.py using fakes; never boots a guest."""

import copy
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from fixture_support import FreshInstallTestCase, make_git_repo, make_guest, write_tree  # noqa: E402
import atomic_file  # noqa: E402
import fresh_install as tool  # noqa: E402
import guest_profiles  # noqa: E402
import keyboard_input  # noqa: E402
import upgrade_guest as guest_tool  # noqa: E402

CANDIDATE, BASELINE = "a" * 40, "b" * 40


class UpgradeGuestTests(FreshInstallTestCase):
    def setUp(self):
        self.root = self.temp_dir()
        self.directory = self.root / "artifacts"
        self.directory.mkdir(parents=True)

    @staticmethod
    def empty_report():
        return {"steps": [], "root_work_due": None, "root_work_status": None,
                "update_route": None, "root_update_status": None, "restart_status": None}

    def test_baseline_installer_always_passes_development_and_crash_handler_without_script_lookup(self):
        self.assertFalse(hasattr(guest_tool, "install_dependencies"))
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                guest = Mock()
                tool.install_dependencies(guest, profile)
                guest.output.assert_not_called()
                call = guest.answer.call_args if profile.dependency_confirmations else guest.run.call_args
                self.assertIn("--install-only --development", call.args[1])
                self.assertIn("--replace-crash-handler", call.args[1])

    def test_root_work_status_reads_due_and_refuses_errors_or_mismatches(self):
        guest = make_guest(self.directory)
        guest.argv.side_effect = lambda command: ["ssh", command]
        for returncode, stdout, expected_due in (
            (0, '{"due": false, "package_due": false, "selected": true, "reason": ""}\n', False),
            (3, '{"due": true, "package_due": true, "selected": true, "reason": "Run sudo make run-fast."}\n', True),
        ):
            with self.subTest(returncode=returncode), patch.object(
                guest_tool.subprocess, "run", return_value=subprocess.CompletedProcess([], returncode, stdout, "")
            ) as run:
                result = guest_tool.root_work_status(tool, guest)
            self.assertIs(result["due"], expected_due)
            self.assertEqual(run.call_args.args[0], ["ssh", guest_tool.ROOT_WORK_STATUS_COMMAND])
            saved = json.loads((self.directory / "root-work-status.json").read_text())
            self.assertEqual(saved["exit_status"], returncode)
        for returncode, stdout, stderr in (
            (1, '{"due": true, "error": true, "reason": "broken"}\n', ""),
            (2, "", "usage error\n"), (0, "", ""), (0, "not-json\n", ""),
            (0, '{"due": true}\n', ""), (3, '{"due": false}\n', ""), (0, '{"due": false, "error": true}\n', ""),
        ):
            with self.subTest(bad=(returncode, stdout, stderr)), patch.object(
                guest_tool.subprocess, "run", return_value=subprocess.CompletedProcess([], returncode, stdout, stderr)
            ):
                with self.assertRaises(tool.Failure):
                    guest_tool.root_work_status(tool, guest)

    def test_apply_update_runs_sudo_make_run_fast_only_when_root_work_is_due(self):
        for due, profile in ((False, guest_profiles.MINT), (True, guest_profiles.MINT), (True, guest_profiles.ARCH)):
            with self.subTest(due=due, profile=profile.name):
                guest = make_guest(self.directory)
                report, order = self.empty_report(), []

                def step(name, component, action):
                    order.append(name)
                    report["steps"].append({"name": name, "component": component, "outcome": "passed"})
                    return action()

                status = {"due": due, "package_due": due, "selected": True,
                          "reason": "Run sudo make run-fast." if due else ""}
                guest.run.side_effect = lambda name, *args, **kwargs: order.append("run:" + name)
                guest.answer.side_effect = lambda name, *args, **kwargs: order.append("answer:" + name)
                with patch.object(guest_tool, "root_work_status", return_value=status), \
                        patch.object(guest_tool, "restart", side_effect=lambda *args: order.append("restart")) as do_restart:
                    guest_tool.apply_update(tool, guest, profile, report, CANDIDATE, step)
                do_restart.assert_called_once_with(tool, guest, report, CANDIDATE)
                self.assertIs(report["root_work_due"], due)
                self.assertEqual(report["root_work_status"], status)
                if not due:
                    self.assertEqual(order, ["check root work", "restart SeedDesk", "restart"])
                    self.assertEqual(report["update_route"], "account-restart")
                    self.assertIsNone(report["root_update_status"])
                    guest.run.assert_not_called()
                    guest.answer.assert_not_called()
                else:
                    self.assertEqual(report["update_route"], "sudo make run-fast then account-restart")
                    self.assertEqual(report["root_update_status"], 0)
                    if profile.dependency_confirmations:
                        self.assertEqual(order, ["check root work", "sudo make run-fast", "answer:root-update",
                                                 "restart SeedDesk", "restart"])
                        call = guest.answer.call_args
                        self.assertEqual(call.args[0], "root-update")
                        self.assertIn("cd SeedDesk && make run-fast", call.args[1])
                        self.assertEqual(call.kwargs["confirmations"], profile.dependency_confirmations)
                    else:
                        self.assertEqual(order, ["check root work", "sudo make run-fast", "run:root-update",
                                                 "restart SeedDesk", "restart"])
                        guest.run.assert_called_once_with("root-update", "cd SeedDesk && make run-fast", sudo=True)

    def test_failed_root_update_stops_before_account_restart(self):
        guest = make_guest(self.directory)
        guest.run.side_effect = tool.CommandFailure("root-update failed", 2)
        report = self.empty_report()
        with patch.object(guest_tool, "root_work_status", return_value={"due": True, "package_due": True}), \
                patch.object(guest_tool, "restart") as do_restart:
            with self.assertRaisesRegex(tool.Failure, "sudo make run-fast.*status 2"):
                guest_tool.apply_update(tool, guest, guest_profiles.MINT, report, CANDIDATE,
                                        lambda name, component, action: action())
        self.assertEqual(report["root_update_status"], 2)
        do_restart.assert_not_called()

    def test_inventory_rediscovers_the_installed_controller_for_each_probe(self):
        guest = make_guest(self.directory)
        guest.output.return_value = "{}"
        controllers = [dict(path="/account/old/seeddeskctl", account_controller=True),
                       dict(path="/account/new/seeddeskctl", account_controller=True)]
        with patch.object(tool, "installed_probe_controller", side_effect=controllers) as discover:
            guest_tool.inventory(tool, guest, "before")
            guest_tool.inventory(tool, guest, "after")
        self.assertEqual(discover.call_count, 2)
        self.assertEqual([call.args[0] for call in guest.output.call_args_list],
                         ["/account/old/seeddeskctl ui-inventory", "/account/new/seeddeskctl ui-inventory"])
        with patch.object(tool, "installed_probe_controller", return_value=None), \
                self.assertRaisesRegex(tool.Failure, "controller is absent"):
            guest_tool.inventory(tool, guest, "absent")

    def test_restart_uses_the_installed_account_controller(self):
        for mode in ("account-v1",):
            for failed in (False, True):
                with self.subTest(mode=mode, failed=failed):
                    guest = make_guest(self.directory)
                    guest.output.return_value = mode
                    guest.privileged_output.return_value = "kept build's controller exited with status 75"
                    report = {}
                    if failed:
                        log = self.directory / "restart.log"
                        atomic_file.write_text(log, "old output\n" * 30 +
                                               "error: unrecognized subcommand 'account-restart'\n")
                        guest.run.side_effect = tool.CommandFailure(f"restart failed with status 7; see {log}", 7)
                    with patch.object(tool, "installed_probe_controller", return_value=dict(
                            path="/account/artifact/seeddeskctl", account_controller=True)):
                        if failed:
                            with self.assertRaises(tool.Failure) as failure:
                                guest_tool.restart(tool, guest, report, CANDIDATE)
                            text = str(failure.exception)
                            self.assertIn("Account restart failed with status 7", text)
                            self.assertIn("unrecognized subcommand 'account-restart'", text)
                            self.assertLessEqual(text.count("old output"), 19)
                        else:
                            guest_tool.restart(tool, guest, report, CANDIDATE)
                    self.assertEqual(guest.run.call_count, 1)
                    call = guest.run.call_args
                    self.assertEqual(report["restart_mode"], mode)
                    self.assertEqual(report["restart_status"], 7 if failed else 0)
                    self.assertEqual(shlex.split(call.args[1]), ["/account/artifact/seeddeskctl",
                        "account-restart", "--project-root", "/home/seedtest/SeedDesk", "--expected-head", CANDIDATE])
                    self.assertFalse(call.kwargs["sudo"])
                    self.assertNotIn("handoff_status", report)
                    self.assertIn("_SYSTEMD_USER_UNIT=seeddesk-account-restart.service",
                                  guest.privileged_output.call_args.args[0])

    def test_restart_refuses_unknown_mode_and_missing_account_controller(self):
        account = dict(path="/account/artifact/seeddeskctl", account_controller=True)
        for mode, controller in (("unknown", None), ("legacy-v1", account), ("", account), ("account-v1", None),
                                 ("account-v1", dict(path="/legacy", account_controller=False))):
            with self.subTest(mode=mode, controller=controller):
                guest = Mock()
                guest.output.return_value = mode
                with patch.object(tool, "installed_probe_controller", return_value=controller), \
                        self.assertRaises(tool.Failure):
                    guest_tool.restart(tool, guest, {}, CANDIDATE)
                guest.run.assert_not_called()

    def test_identity_rejects_old_or_foreign_runtime(self):
        with patch.object(guest_tool, "inventory", return_value={"broker_build_id": BASELINE,
                "desktop_build_id": CANDIDATE, "session_id": "new"}):
            with self.assertRaises(tool.Failure):
                guest_tool.identity(tool, Mock(), CANDIDATE, "candidate")

    def test_checkout_transfer_preserves_both_real_commit_identities(self):
        source, destination = self.root / "source", self.root / "guest"
        destination.mkdir()
        previous, candidate = make_git_repo(source, [{"state": "baseline"}, {"state": "candidate"}])
        # The fake transport substitutes only SSH; real Git verifies that the
        # guest receives exact commits instead of a new commit of an archive.
        original_run = guest_tool.subprocess.run
        guest = SimpleNamespace(argv=lambda command: ["sh", "-c", command],
                                run=lambda name, command: original_run(["sh", "-c", command], cwd=destination,
                                    stdout=subprocess.DEVNULL, check=True))
        with patch.object(guest_tool.subprocess, "run", side_effect=lambda args, **kw: original_run(args, cwd=destination, **kw)):
            guest_tool.transfer_checkout(SimpleNamespace(ROOT=source, host_tool=lambda name: name, Failure=tool.Failure),
                                         guest, previous, candidate)
        self.assertEqual(subprocess.check_output(["git", "-C", str(destination / "SeedDesk"), "rev-parse", "HEAD"],
                                                 text=True).strip(), previous)
        self.assertEqual(subprocess.check_output(["git", "-C", str(destination / "SeedDesk"), "show", candidate + ":state"],
                                                 text=True), "candidate")

    def test_candidate_reader_must_load_setting_and_preserve_note(self):
        guest = Mock(machine=Mock(artifacts=self.directory))
        settings = {"preferences": {"background": {"kind": "solid", "color": "#112233"}}}
        cases = (
            (True, settings, {"note.txt": "lost"}, "Notepad text did not survive"),
            (False, settings, {"note.txt": guest_tool.MARKER}, "Settings did not load"),
            (True, {"preferences": {"background": {"kind": "original"}}}, {"note.txt": guest_tool.MARKER}, "Settings change did not survive"),
        )
        self.patch_object(guest_tool, "open_background")
        self.patch_object(guest_tool, "launch_app")
        self.patch_object(guest_tool, "read_chat")
        for checked, loaded, notes, pattern in cases:
            with self.subTest(pattern=pattern), \
                    patch.object(guest_tool, "wait_node", return_value={"interaction": {"checked": checked}}), \
                    patch.object(guest_tool, "appearance", return_value=loaded), \
                    patch.object(guest_tool, "note_contents", return_value=notes):
                with self.assertRaisesRegex(tool.Failure, pattern):
                    guest_tool.verify_state(tool, guest, settings, {"note.txt": guest_tool.MARKER}, "d" * 32)

    def test_truncated_or_foreign_ui_cannot_supply_a_control(self):
        value = {"sources_complete": True, "sources": [{"application_id": "settings", "status": "complete",
                 "nodes_complete": True, "nodes": [{"control_id": "apply"}]}]}
        self.assertEqual(len(guest_tool.matching_nodes(value, "settings", control="apply")), 1)
        for field, replacement in (("status", "truncated"), ("nodes_complete", False), ("application_id", "foreign")):
            changed = copy.deepcopy(value)
            changed["sources"][0][field] = replacement
            self.assertEqual(guest_tool.matching_nodes(changed, "settings", control="apply"), [])

    def test_pointer_press_and_release_have_distinct_input_frames(self):
        guest = Mock()
        guest.machine.screen_width, guest.machine.screen_height = 1280, 800
        node = {"interaction": {"enabled": True}, "region": {"spans": [{"rectangle":
                {"x": 10240, "y": 20480, "width": 10240, "height": 10240}}]}}
        with patch.object(guest_tool, "wait_node", return_value=node):
            guest_tool.click_node(tool, guest, "settings", control="apply")
        batches = [call.args[1]["events"] for call in guest.machine.qmp.call_args_list]
        self.assertEqual(len(batches), 2)
        self.assertEqual([event["data"]["down"] for event in batches[0] if event["type"] == "btn"], [True])
        self.assertEqual([event["data"]["down"] for event in batches[1] if event["type"] == "btn"], [False])

    def test_keyboard_releases_repeated_keys_and_modifiers_before_next_chord(self):
        machine = tool.Machine(self.root / "disk.qcow2", self.directory, 1024, 2, False)
        machine.qmp, machine.keyboard_check = Mock(), Mock()
        machine.send_keys(["e"], ["e"], ["shift", "d"])
        transitions = [[(event["data"]["key"]["data"], event["data"]["down"])
                        for event in call.args[1]["events"]] for call in machine.qmp.call_args_list]
        self.assertEqual(transitions, [[("e", True)], [("e", False)], [("e", True)], [("e", False)],
                                       [("shift", True), ("d", True)], [("d", False), ("shift", False)]])

    def test_keyboard_device_queues_transitions_instead_of_usb_polling(self):
        machine = tool.Machine(self.root / "disk.qcow2", self.directory, 1024, 2, False)
        machine.monitor_directory = self.root
        with patch.object(tool, "host_tool", side_effect=lambda name: name):
            arguments = machine.command()
        self.assertIn("virtio-keyboard-pci", arguments)
        self.assertNotIn("usb-kbd", arguments)

    def test_missing_or_incomplete_guest_virtio_keyboard_sends_nothing(self):
        for records in ([], [{"driver": "usb", "keys": [28, 29, 30, 42, 44, 125]}],
                        [{"driver": "virtio_input", "keys": [28, 30]}]):
            with self.subTest(records=records):
                machine = SimpleNamespace(qmp=Mock(), artifacts=self.directory)
                guest = tool.Guest(machine, self.root / "key")
                with patch.object(guest, "output", return_value=json.dumps(records)):
                    with self.assertRaisesRegex(tool.Failure, "No keystroke was sent"):
                        tool.Machine.send_keys(machine, ["e"])
                machine.qmp.assert_not_called()

    def test_guest_keyboard_driver_and_key_capabilities_are_retained(self):
        guest = tool.Guest(SimpleNamespace(artifacts=self.directory), self.root / "key")
        records = [{"driver": "virtio_input", "name": "QEMU Virtio Keyboard", "event": "event4",
                    "keys": [28, 29, 30, 42, 44, 125]}]
        with patch.object(guest, "output", return_value=json.dumps(records)):
            keyboard_input.require_keyboard(guest, tool.Failure)
        self.assertEqual(json.loads((self.directory / "keyboard.json").read_text()), records)

    def test_guest_chat_fixture_handles_cli_diagnostics_before_identity(self):
        home = self.root / "home"
        root = home / "SeedDesk"
        identity = "e" * 32
        write_tree(root, {
            "target/release/seeddesk-mutator": (
                "#!/usr/bin/env python3\nfrom pathlib import Path\n"
                "p=Path('.git/seeddesk/mutator-chats'); p.mkdir(parents=True)\n"
                f"q=p/'{identity}.jsonl'; t=q.with_name(q.name+'.new'); t.write_text('header\\n'); t.replace(q)\n"
                f"print('diagnostic output'); print('{identity}')\n",  # atomic-write: exempt isolated fake executable before launch
                0o700,
            ),
        })
        subprocess.run(["git", "init", "-q", "-b", "main", str(root)], check=True)
        guest = Mock()
        guest.output.side_effect = lambda command: subprocess.check_output(
            ["sh", "-c", command], env={**os.environ, "HOME": str(home)}, text=True)
        with patch.object(guest_tool, "read_chat") as read:
            self.assertEqual(guest_tool.seed_chat(tool, guest), identity)
        read.assert_called_once_with(tool, guest, identity, "chat-before")
        transcript = root / f".git/seeddesk/mutator-chats/{identity}.jsonl"
        self.assertEqual(json.loads(transcript.read_text().splitlines()[-1])["text"], guest_tool.MARKER)
        self.assertEqual(json.loads(transcript.with_suffix(".prepared").read_text()), [])


if __name__ == "__main__":
    unittest.main()

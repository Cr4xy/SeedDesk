"""Tests vm_acceptance/held_clock.py against a scripted guest, except the file-write shell command
runs for real against a test temp dir using fake sudo and chown.
"""
from __future__ import annotations

import contextlib
import io
import os
import re
import shlex
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest import mock

import ast

import atomic_file
from vm_acceptance import held_clock
from vm_acceptance.configuration import Clock
from vm_acceptance.held_clock import KERNEL_WORD, TestClock, held_waits_in, rules, write_command

ALLOWED = f"BOOT_IMAGE=/vmlinuz root=UUID=fixture ro plymouth.enable=0 {KERNEL_WORD}\n"
ON = "Test clock on: SeedDesk will not end a login or desktop that hangs. Held: account_broker.supervision, login.*."


class ScriptedGuest:

    def __init__(self, *, command_line=ALLOWED, state=ON, journal=""):
        self.command_line, self.state, self.journal = command_line, state, journal
        self.commands = []
        self.written = []

    def ssh(self, command, *, check=True):
        if command == "cat /proc/cmdline":
            self.commands.append("command line")
            return subprocess.CompletedProcess(command, 0, self.command_line, "")
        if command.endswith(" test-clock"):
            self.commands.append("state")
            return subprocess.CompletedProcess(command, 0, self.state + "\n", "")
        if held_clock.CLOCK_FILE in command and command.startswith("set -eu;"):
            self.commands.append("write")
            self.written.append(command)
            return subprocess.CompletedProcess(command, 0, "", "")
        if command == f"sudo rm -f {held_clock.CLOCK_FILE}":
            self.commands.append("delete")
            return subprocess.CompletedProcess(command, 0, "", "")
        if "journalctl" in command:
            self.commands.append(("journal", command))
            return subprocess.CompletedProcess(command, 0, self.journal, "")
        raise AssertionError(command)


def written_text(command):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        tools = root / "bin"
        tools.mkdir()
        fakes = {"sudo": '#!/bin/sh\nexec "$@"\n', "chown": "#!/bin/sh\nexit 0\n"}
        for name, body in fakes.items():
            atomic_file.write_text(tools / name, body)
            (tools / name).chmod(0o755)
        run = root / "run" / "seeddesk-test-clock"
        rewritten = command.replace(held_clock.CLOCK_DIRECTORY, str(run))
        subprocess.run(["sh", "-c", rewritten], check=True,
                       env={**os.environ, "PATH": f"{tools}:{os.environ['PATH']}"})
        file = run / "clock"
        mode = stat.S_IMODE(file.stat().st_mode)
        left = sorted(entry.name for entry in run.iterdir())
        return file.read_text(), mode, stat.S_IMODE(run.stat().st_mode), left


class RulesAndWrites(unittest.TestCase):
    def test_the_guest_switch_states_the_values_of_this_module(self):
        # The switch runs in the guest, where the host module's names do not exist, so it states
        # its own values; they must be this module's, or the guest would write other holds or
        # expect another answer than the host asserts.
        program = ast.parse(held_clock.GUEST_SOURCE)
        stated = {node.targets[0].id: ast.literal_eval(node.value)
                  for node in program.body if isinstance(node, ast.Assign)}
        self.assertEqual(stated, {
            "KERNEL_WORD": held_clock.KERNEL_WORD,
            "CLOCK_DIRECTORY": held_clock.CLOCK_DIRECTORY,
            "CONTROLLER": held_clock.CONTROLLER,
            "RULES": rules(held_clock.LOGIN_HOLDS, {}),
            "ANSWER": held_clock.ANSWER,
        })

    def test_rules_name_every_hold_and_every_move(self):
        self.assertEqual(rules(("account_broker.supervision", "login.*"), {"account_broker.supervision": 31000}),
                         "hold account_broker.supervision\nhold login.*\nadvance account_broker.supervision 31000\n")
        for holds, advances in ((("Account",), {}), (("login*",), {}), (("a b",), {}),
                                ((), {"login.opened": -1}), ((), {"login.opened": 1.5})):
            with self.assertRaises(ValueError):
                rules(holds, advances)

    def test_root_writes_the_file_whole_and_readable_by_all_but_root_alone(self):
        text, mode, directory_mode, left = written_text(write_command("hold login.*\n"))
        self.assertEqual(text, "hold login.*\n")
        self.assertEqual((mode, directory_mode), (0o644, 0o755))
        self.assertEqual(left, ["clock"])
        command = write_command("hold login.*\n")
        self.assertIn("sudo chown root:root", command)
        self.assertIn(f"sudo mv -f {held_clock.CLOCK_DIRECTORY}/.clock.new {held_clock.CLOCK_FILE}", command)


class Enable(unittest.TestCase):
    def test_enable_holds_the_login_and_asserts_the_product_reports_it_on(self):
        guest = ScriptedGuest()
        readings = iter((10.0, 10.5, 11.0, 11.25))
        clock = TestClock(guest, clock=Clock(lambda: next(readings), lambda seconds: None))
        self.assertEqual(clock.enable(), ON)
        self.assertEqual(clock.steps, [{"step": "enable", "seconds": 0.5}, {"step": "on answer", "seconds": 0.25}])
        self.assertEqual(guest.commands, ["command line", "write", "state"])
        self.assertEqual(written_text(guest.written[0])[0],
                         "hold account_broker.supervision\nhold login.*\n")

    def test_a_guest_booted_without_the_word_is_refused_before_anything_is_written(self):
        guest = ScriptedGuest(command_line="BOOT_IMAGE=/vmlinuz root=UUID=fixture ro\n")
        with self.assertRaisesRegex(RuntimeError, "booted without the test clock's kernel word"):
            TestClock(guest).enable()
        self.assertEqual(guest.commands, ["command line"])

    def test_a_clock_the_product_does_not_report_on_fails_the_login_before_it_starts(self):
        guest = ScriptedGuest(state="Test clock off: its file was refused: /run/seeddesk-test-clock is a link.")
        with self.assertRaisesRegex(RuntimeError, "the test clock is not on .*refused"):
            TestClock(guest).enable()


class Moves(unittest.TestCase):
    def test_a_move_adds_to_the_names_total_and_rewrites_the_file(self):
        guest = ScriptedGuest()
        clock = TestClock(guest)
        clock.enable(("account_broker.supervision",))
        clock.advance("account_broker.supervision", 31)
        clock.advance("account_broker.supervision", 3)
        self.assertEqual(written_text(guest.written[-1])[0],
                         "hold account_broker.supervision\nadvance account_broker.supervision 34000\n")
        with self.assertRaisesRegex(ValueError, "not held"):
            clock.advance("login.opened", 1)
        clock.disable()
        self.assertEqual(guest.commands[-1], "delete")
        self.assertEqual((clock.holds, clock.advances), ((), {}))

    def test_a_family_hold_lets_its_names_move(self):
        guest = ScriptedGuest()
        clock = TestClock(guest)
        clock.enable()
        clock.advance("login.opened", 0.5)
        self.assertIn("advance login.opened 500\n", written_text(guest.written[-1])[0])

    def test_the_journal_wait_follows_the_journal_after_the_cursor(self):
        guest = ScriptedGuest(journal="seeddesk: account broker 7 watchdog timed out after 31000 ms\n")
        line = TestClock(guest).await_journal(r"account broker 7 watchdog timed out", after="s=1;i=2")
        self.assertEqual(line, "seeddesk: account broker 7 watchdog timed out after 31000 ms")
        command = guest.commands[0][1]
        self.assertIn("--follow", command)
        self.assertIn("--after-cursor", command)
        program = shlex.split(command)[3]
        compile(program, "<guest>", "exec")
        self.assertIn("'--after-cursor', 's=1;i=2'", program)


class HeldWaits(unittest.TestCase):
    JOURNAL = "\n".join((
        "seeddesk: test clock on: login.opened is held in process 41; SeedDesk will not end what waits on it",
        "seeddesk: test clock: held wait login.preparation 41.1 started",
        "seeddesk: test clock: held wait login.preparation 41.1 ended",
        "seeddesk: test clock: held wait login.opened 41.2 started",
        "seeddesk: test clock: held wait account_broker.supervision 77.1 started",
        "seeddesk: test clock: held wait login.logind_call 41.3 started",
        "seeddesk: test clock: held wait login.logind_call 41.3 ended",
        "unrelated: held wait login.mounts 9.9 started",
    )) + "\n"

    def test_the_waits_started_and_never_ended_are_named_in_order(self):
        self.assertEqual(held_waits_in(self.JOURNAL.splitlines()), ["login.opened", "account_broker.supervision"])
        self.assertEqual(held_waits_in([]), [])

    def test_the_helper_reads_them_from_the_guest_journal_outside_the_deadline(self):
        guest = ScriptedGuest(journal=self.JOURNAL)
        with mock.patch.object(held_clock, "suspend_operation", wraps=held_clock.suspend_operation) as suspended:
            self.assertEqual(TestClock(guest).held_waits(), ["login.opened", "account_broker.supervision"])
        suspended.assert_called_once_with()
        self.assertIn("test clock: held wait", guest.commands[0][1])


class EveryVmLoginHoldsItsLimits(unittest.TestCase):
    """Every VM case's login goes through the guest's fixed account helper, whose `launch` switches
    root's test clock on first and asks the product that it is on; the one case that proves a real
    limit says so by name, with a reason, from that case alone."""

    def guest_switch(self):
        namespace = {}
        exec(compile("import os, subprocess, sys\nfrom pathlib import Path\n" + held_clock.GUEST_SOURCE,
                     "<guest helper>", "exec"), namespace)
        return namespace["switch_test_clock"]

    def keys(self, command_line, answer=held_clock.ANSWER):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        atomic_file.write_text(root / "cmdline", command_line)
        controller = root / "seeddeskctl"
        atomic_file.write_text(controller, "#!/bin/sh\nprintf '%s\\n' " + shlex.quote(answer) + "\n")
        controller.chmod(0o755)
        (root / "run").mkdir()
        return dict(command_line=root / "cmdline", directory=root / "run" / "seeddesk-test-clock",
                    controller=str(controller))

    def test_the_helper_holds_the_login_and_asks_the_product_that_it_is_on(self):
        switch = self.guest_switch()
        keys = self.keys(ALLOWED)
        printed = io.StringIO()
        with contextlib.redirect_stderr(printed):
            switch(**keys)
        clock = keys["directory"] / "clock"
        self.assertEqual(clock.read_text(), rules(held_clock.LOGIN_HOLDS, {}))
        self.assertEqual((stat.S_IMODE(clock.stat().st_mode), stat.S_IMODE(keys["directory"].stat().st_mode)),
                         (0o644, 0o755))
        answer, timing = printed.getvalue().strip().splitlines()
        self.assertEqual(answer, held_clock.ANSWER)
        self.assertRegex(timing, r"^test clock helper seconds: write [0-9.]+, answer [0-9.]+$")
        for stale in ("hold account_broker.supervision\nadvance account_broker.supervision 31000\n", ""):
            atomic_file.write_text(clock, stale)
            with contextlib.redirect_stderr(io.StringIO()):
                switch(**keys)
            self.assertEqual(clock.read_text(), rules(held_clock.LOGIN_HOLDS, {}))

    def test_a_login_the_product_does_not_hold_is_refused_in_a_plain_sentence(self):
        switch = self.guest_switch()
        keys = self.keys(ALLOWED, answer="Test clock off: its file was refused: /run is not readable by others.")
        with self.assertRaisesRegex(RuntimeError, "this login would run on its real limits: .*Test clock off"):
            switch(**keys)

    def test_a_guest_without_the_word_is_told_and_left_alone(self):
        switch = self.guest_switch()
        keys = self.keys("BOOT_IMAGE=/vmlinuz root=UUID=fixture ro\n")
        printed = io.StringIO()
        with contextlib.redirect_stderr(printed):
            switch(**keys)
        self.assertFalse(keys["directory"].exists())
        self.assertIn("test clock off", printed.getvalue())

    def test_the_helpers_launch_switches_the_clock_on_before_it_logs_in(self):
        from vm_acceptance import account_session
        source = account_session.helper_source()
        self.assertIn(held_clock.GUEST_SOURCE, source)
        launch = source[source.index("if args.operation == 'launch':"):source.index("elif args.operation == 'parallel-exec':")]
        self.assertLess(launch.index("switch_test_clock()"), launch.index("launch_fixture("))
        from vm_acceptance.account_launch import HELPER, launch_in_parallel
        self.assertTrue(launch_in_parallel("true").startswith(f"sudo /usr/bin/python3 {HELPER} launch "))

    def test_only_the_named_case_and_only_it_logs_in_on_real_limits(self):
        from vm_acceptance.causal_trace import ActionIdentity, fixed_identity
        self.assertEqual(set(held_clock.REAL_LIMIT_CASES), {"display-manager-account"})
        self.assertTrue(all(len(reason) > 20 for reason in held_clock.REAL_LIMIT_CASES.values()))
        root = Path(__file__).resolve().parent / "vm_acceptance"
        callers = {}
        for module in sorted(root.glob("*.py")):
            for case in re.findall(r"real_limits\([^,]+,\s*'([a-z0-9-]+)'", module.read_text()):
                callers.setdefault(case, []).append(module.name)
        self.assertEqual(callers, {"display-manager-account": ["display_manager_owner.py"]})

        def identity(case):
            return fixed_identity(ActionIdentity(f"desktop.{case}", f"case.desktop.{case}", f"case.desktop.{case}"))
        guest = ScriptedGuest()
        with identity("display-manager-account"):
            held_clock.real_limits(guest, "display-manager-account")
        self.assertEqual(guest.commands, ["delete"])
        with identity("account-broker"), self.assertRaisesRegex(ValueError, "not a case that logs in on real limits"):
            held_clock.real_limits(guest, "account-broker")
        with identity("account-broker"), self.assertRaisesRegex(ValueError, "this is account-broker"):
            held_clock.real_limits(guest, "display-manager-account")
        self.assertEqual(guest.commands, ["delete"])


class AHeldCleanupThatHangs(unittest.TestCase):
    """A logout's cleanup held on root's test clock never ends itself; a cleanup that really hangs
    is ended by the case's own derived deadline, with a plain failure."""

    def test_the_cases_own_deadline_ends_it_with_a_plain_failure(self):
        from vm_acceptance.account_install_owner import await_account_login_retired
        from vm_acceptance.causal_trace import ActionDeadline
        from vm_acceptance.configuration import Clock
        from vm_acceptance.operation import Deadline, operation_scope
        now = [0.0]
        clock = Clock(lambda: now[0], lambda seconds: now.__setitem__(0, now[0] + seconds))
        looks = []

        def call(command, check=True):
            looks.append(command)
            if command.startswith("systemctl show"):
                return subprocess.CompletedProcess(command, 0, "deactivating\n", "")
            return subprocess.CompletedProcess(command, 0, "populated 1\n", "")
        deadline = Deadline.after(120, dilate=False, clock=clock)
        with self.assertRaises(ActionDeadline) as failure:
            with operation_scope(deadline):
                await_account_login_retired(call, "/sys/fs/cgroup/user.slice/session-c2.scope", deadline=deadline)
        self.assertIn("PAM login and package background holder ending with fixed logout cleanup", str(failure.exception))
        self.assertGreaterEqual(now[0], 120)
        self.assertTrue(looks)


if __name__ == "__main__":
    unittest.main()

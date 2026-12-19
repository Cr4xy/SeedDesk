"""Real controlling-PTY contracts for receiver-owned Bash submissions."""
from __future__ import annotations

import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import signal
import subprocess
import tempfile
import time
import unittest
import uuid
from unittest.mock import patch

from vm_acceptance import terminal
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, operation_scope
from vm_acceptance.terminal_command import (ShellIdentity, TerminalCommandUncertain,
                                           command_source, completed_status, readiness_source)
import atomic_file
import directory_watch
import process_scope


class BashGuest:
    def __init__(self, root):
        self.root = Path(root)
        self.observation_authority = ObservationAuthority()
        self.commands = []
        self.pid, self.master = pty.fork()
        if self.pid == 0:
            os.chdir(root)
            os.environ.update(HOME=root, HISTFILE="/dev/null", PS1="")
            os.execv("/bin/bash", ["bash", "--noprofile", "--norc", "-i"])
        self.body_deliveries = 0
        self.drop_ready = 0
        self.lose_body_ack = False
        self.duplicate_body = False
        self.drop_body = False
        self.body_failure = None
        self.body_fence = None
        self.after_observation = None
        self.observations = 0
        self.unfocused_looks = 0

    def close(self):
        if self.master is None:
            return
        # pty.fork makes Bash a session leader and backgrounded jobs (e.g. `( sleep; mv ) &`) run in
        # own process groups, so killing Bash alone orphans them. Kill Bash first, signal its
        # session while Bash is unreaped (keeping its PID), then reap Bash.
        try:
            os.kill(self.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            process_scope.retire_session(self.pid, deadline=time.monotonic() + 20)
        finally:
            os.waitpid(self.pid, 0)
            os.close(self.master)
            self.master = None

    def drain(self):
        while select.select([self.master], [], [], 0)[0]:
            try:
                if not os.read(self.master, 65536):
                    return
            except OSError:
                return

    def ssh(self, command, **kwargs):
        self.drain()
        if command == "/opt/seeddesk/seeddeskctl observe-desktop":
            self.observations += 1
            # A freshly mapped terminal may still stand behind the window
            # that had the keyboard for the first few looks.
            focused = self.observations > self.unfocused_looks
            result = subprocess.CompletedProcess(command, 0, json.dumps({
                "windows_complete": True, "session_id": "fixture",
                "windows": [
                    {"id": 1, "launch_serial": 7, "focused": focused, "shown": True,
                     "mapped": True, "application_id": "seedterm"},
                    {"id": 2, "launch_serial": 3, "focused": not focused, "shown": True,
                     "mapped": True, "application_id": "mutator"},
                ]}), '')
            if self.after_observation is not None:
                self.after_observation(command, result)
            return result
        # Ownership is the test's user, but the actual staging command and
        # source contents run unchanged. Never require a host seedtest account.
        command = command.replace("/home/seedtest/", f"{self.root}/")
        command = re.sub(r"chown seedtest:seedtest [^ &]+", "true", command)
        result = subprocess.run(["bash", "-c", command], capture_output=True,
                                text=True, timeout=2, check=kwargs.get("check", True))
        if self.after_observation is not None:
            self.after_observation(command, result)
        return result

    def type_command(self, guest, command):
        self.commands.append(command)
        if command.endswith("/command"):
            self.body_deliveries += 1
            if self.drop_body:
                return
            os.write(self.master, (command + "\n").encode())
            if self.duplicate_body:
                os.write(self.master, (command + "\n").encode())
            if self.lose_body_ack:
                raise TimeoutError("lost physical-input reply")
            if self.body_failure is not None:
                raise self.body_failure
            if self.body_fence is not None:
                os.write(self.master, f"touch {shlex.quote(str(self.body_fence))}\n".encode())
        elif self.drop_ready:
            self.drop_ready -= 1
        else:
            os.write(self.master, (command + "\n").encode())


class ReceiverClock:
    """Advance the operation only at its witnessed negative boundary while real PTY/subprocesses
    progress on host; the 10s host_end watchdog diagnoses stuck fixtures without faking operation
    expiry.
    """
    def __init__(self, seconds, changes):
        self.seconds = seconds
        self.now = 0.0
        self.witness = None
        self.pending_expiry = None
        self.host_end = time.monotonic() + 10.0
        # What the operation looks for between its waits is a file the real
        # Bash writes below the guest's root.
        self.changes = changes

    def monotonic(self):
        if time.monotonic() >= self.host_end:
            raise AssertionError("the real terminal fixture did not reach its negative boundary")
        return self.now

    def expire(self, witness):
        self.witness = witness
        self.now = self.seconds

    def expire_after_refusal(self, witness):
        # The predicate must first refuse the observed outcome. Expiring in
        # the observation itself would also reject an incorrect success.
        self.pending_expiry = witness

    def sleep(self, seconds):
        if self.pending_expiry is not None:
            self.expire(self.pending_expiry)
            self.pending_expiry = None
        else:
            self.changes.wait(min(seconds, max(0.0, self.host_end - time.monotonic())))

    def deadline(self):
        return Deadline.after(self.seconds, dilate=False, clock=Clock(self.monotonic, self.sleep))


class TerminalCommandContracts(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.guest = BashGuest(str(self.root))
        self.addCleanup(self.guest.close)
        for adapter in [
            patch.object(terminal, "terminal_command_directory", side_effect=lambda nonce: str(self.root / nonce)),
            patch.object(terminal, "type_terminal_command", side_effect=self.guest.type_command),
            patch.object(terminal, "clear_terminal_input_line", side_effect=lambda guest: os.write(guest.master, b"\x15")),
        ]:
            adapter.start()
            self.addCleanup(adapter.stop)

    def receiver_clock(self, seconds):
        changes = directory_watch.DirectoryWatch([self.root], recursive=True)
        self.addCleanup(changes.close)
        return ReceiverClock(seconds, changes)

    def submit(self, body, *, name="answer", seconds=5, **kwargs):
        return terminal.submit_terminal_command(self.guest, body, str(self.root / name),
                                                seconds=seconds, **kwargs)

    def wait_file(self, path, *, content=False):
        # A shell's `printf ... > file` creates the file before it writes, so
        # a caller that reads what was written waits for it to be non-empty;
        # a fence created empty (`: > fence`) only has to exist.
        def published():
            # Bash writes its echo to the terminal, which is kept drained.
            self.guest.drain()
            if path.exists():
                text = path.read_text()
                if text or not content:
                    return (text,)
            return None

        try:
            return directory_watch.wait_until(published, seconds=2, what=f"{path.name} published",
                                              watching=(path.parent,), readable=(self.guest.master,))[0]
        except TimeoutError:
            self.fail(f"receiver did not publish {path.name}")

    def test_readiness_can_repeat_but_current_shell_body_runs_once(self):
        self.guest.drop_ready = 1
        self.assertTrue(self.submit("printf '%s' $$ > answer; export VM_OWNED=kept; cd /"))  # atomic-write: exempt read after submit saw the body's completed marker
        self.assertEqual((self.root / "answer").read_text(), str(self.guest.pid))
        self.assertEqual(self.guest.body_deliveries, 1)
        result = self.root / "context"
        os.write(self.guest.master, f"printf '%s %s' \"$PWD\" \"$VM_OWNED\" > {result}.new "
                                    f"&& mv -- {result}.new {result}\n".encode())
        self.assertEqual(self.wait_file(result, content=True), "/ kept")

    def test_a_late_owned_readiness_receipt_survives_the_next_probe(self):
        from vm_acceptance import causal_wait

        original_wait = causal_wait.await_condition
        original_type = self.guest.type_command
        held = []
        waits = 0

        def delayed_input(guest, command):
            if command.endswith("/command"):
                return original_type(guest, command)
            self.guest.commands.append(command)
            held.append(command)

        def delayed_wait(observe, accepts, **kwargs):
            nonlocal waits
            if kwargs["boundary"] != "the terminal shell readiness receipt":
                return original_wait(observe, accepts, **kwargs)
            waits += 1
            if waits == 1:
                # The first observation window ends while its harmless input
                # is still queued. The next poke cannot revoke that input.
                raise causal_wait.ConditionExpired(kwargs["boundary"], None)
            self.assertEqual(waits, 2)
            os.write(self.guest.master, (held[0] + "\n").encode())
            receipt = Path(shlex.split(held[0])[1] + ".ready")
            self.wait_file(receipt, content=True)
            identity = observe()
            self.assertTrue(accepts(identity), "the late owned receipt was discarded")
            return identity

        with patch.object(terminal, "type_terminal_command", side_effect=delayed_input), \
                patch.object(causal_wait, "await_condition", side_effect=delayed_wait):
            self.assertTrue(self.submit("printf once > answer.new && mv -- answer.new answer"))
        self.assertEqual(self.guest.body_deliveries, 1)
        self.assertEqual((self.root / "answer").read_text(), "once")

    def test_a_terminal_mapped_before_it_is_focused_is_waited_for(self):
        # The desktop focuses a newly mapped window after mapping it; the
        # submission waits for that focus rather than failing on the first
        # look, and still types only into the one focused terminal.
        self.guest.unfocused_looks = 2
        self.assertTrue(self.submit("touch answer"))
        self.assertGreater(self.guest.observations, 2)
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_a_terminal_that_never_gains_focus_is_refused_unsubmitted(self):
        self.guest.unfocused_looks = 10**6
        clock = self.receiver_clock(.08)
        def observed(command, result):
            if command == "/opt/seeddesk/seeddeskctl observe-desktop":
                clock.expire_after_refusal("an unfocused terminal")
        self.guest.after_observation = observed
        with self.assertRaisesRegex(RuntimeError, "one observed focused SeedTerm window"):
            with operation_scope(clock.deadline()):
                self.submit("touch answer", seconds=20)
        self.assertEqual(clock.witness, "an unfocused terminal")
        self.assertEqual(self.guest.commands, [])

    def test_duplicate_queued_invocation_cannot_replay_body(self):
        self.guest.duplicate_body = True
        self.assertTrue(self.submit("printf x >> count; printf ready > answer"))  # atomic-write: exempt count is read after the later fence; answer after the completed marker
        fence = self.root / "fence"
        os.write(self.guest.master, f"touch {fence}\n".encode())
        self.wait_file(fence)
        self.assertEqual((self.root / "count").read_text(), "x")

    def test_lost_delivery_reply_keeps_claim_and_never_retypes_body(self):
        self.guest.lose_body_ack = True
        with self.assertRaisesRegex(TimeoutError, "lost physical-input") as raised:
            self.submit("printf once > answer.new && mv -- answer.new answer")
        self.assertIn("not replayed", raised.exception.__notes__[0])
        self.assertEqual(self.wait_file(self.root / "answer", content=True), "once")
        self.assertEqual(self.guest.body_deliveries, 1)
        self.assertEqual(len(list(self.root.glob("*/claim"))), 1)

    def test_cancellation_after_enter_preserves_unknown_execution_without_replay(self):
        self.guest.body_failure = KeyboardInterrupt("cancel the exact operation")
        with self.assertRaises(KeyboardInterrupt) as raised:
            self.submit("printf once > answer.new && mv -- answer.new answer")
        self.assertIn("not replayed", raised.exception.__notes__[0])
        self.assertEqual(self.wait_file(self.root / "answer", content=True), "once")
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_wrong_contents_and_stale_business_marker_never_authorize_replay(self):
        atomic_file.write_text(self.root / "answer", "wanted")
        with self.assertRaisesRegex(ValueError, "absent"):
            self.submit("printf changed > answer", expected_contents="wanted")  # atomic-write: exempt refused before the body runs: answer already exists
        self.assertEqual(self.guest.commands, [])
        (self.root / "answer").unlink()
        clock = self.receiver_clock(1.0)
        def observed(command, result):
            if shlex.split(command) == ["head", "-c", "65537", "--", str(self.root / "answer")]:
                self.assertEqual(result.stdout, "wrong")
                self.assertEqual(len(list(self.root.glob("*/completed"))), 1)
                clock.expire_after_refusal("completed body with wrong business contents")
        self.guest.after_observation = observed
        with self.assertRaises(TerminalCommandUncertain), operation_scope(clock.deadline()):
            self.submit("printf wrong > answer", expected_contents="wanted", seconds=1.0)  # atomic-write: exempt read only after the receiver's completed marker
        self.assertEqual(clock.witness, "completed body with wrong business contents")
        self.assertEqual((self.root / "answer").read_text(), "wrong")
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_empty_redirection_after_completed_body_cannot_certify_directory_readiness(self):
        clock = self.receiver_clock(1.0)
        def observed(command, result):
            if shlex.split(command) == ["head", "-c", "65537", "--", str(self.root / "answer")]:
                self.assertEqual(result.stdout, "")
                self.assertEqual((self.root / "answer").read_bytes(), b"")
                self.assertEqual(len(list(self.root.glob("*/completed"))), 1)
                clock.expire_after_refusal("completed redirection with no directory contents")
        self.guest.after_observation = observed
        with self.assertRaises(TerminalCommandUncertain), operation_scope(clock.deadline()):
            self.submit(": > answer", expected_contents="/home/seedtest/Desktop", seconds=1.0)
        self.assertEqual(clock.witness, "completed redirection with no directory contents")
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_background_submission_waits_for_its_separate_business_marker(self):
        # The background job publishes only once the receiver has read the
        # body's completion, so its marker certainly comes after that.
        later = self.root / "later"
        os.mkfifo(later)

        def observed(command, result):
            if Path(shlex.split(command)[-1]).name == "completed" and result.returncode == 0:
                self.guest.after_observation = None
                with open(later, "w") as release:  # atomic-write: exempt a FIFO, which is written in place
                    release.write("\n")

        self.guest.after_observation = observed
        self.assertTrue(self.submit(f"( read -r _ < {shlex.quote(str(later))}; "
                                    "printf ready > answer.new && mv -- answer.new answer ) &"))
        self.assertEqual((self.root / "answer").read_text(), "ready")
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_closing_the_guest_ends_every_job_its_shell_started(self):
        # A job a body backgrounds outlives both the submission and the
        # shell; closing the guest ends it rather than leaving it running.
        self.assertTrue(self.submit("sleep infinity & printf %s $! > answer.new && mv -- answer.new answer"))
        job = os.pidfd_open(int((self.root / "answer").read_text()))
        self.addCleanup(os.close, job)
        self.guest.close()
        self.assertTrue(select.select([job], [], [], 0)[0], "the backgrounded job still runs")

    def test_broken_input_does_not_pass_or_trigger_another_submission(self):
        self.guest.drop_body = True
        clock = self.receiver_clock(.5)
        def observed(command, result):
            parts = shlex.split(command)
            if parts[:4] == ["head", "-c", "512", "--"] and parts[4].endswith("/completed"):
                self.assertEqual(self.guest.body_deliveries, 1)
                self.assertEqual(result.stdout, "")
                self.assertEqual(list(self.root.glob("*/claim")), [])
                clock.expire_after_refusal("one dropped submission without receiver evidence")
        self.guest.after_observation = observed
        with self.assertRaises(TerminalCommandUncertain), operation_scope(clock.deadline()):
            self.submit("touch answer", seconds=.5)
        self.assertEqual(clock.witness, "one dropped submission without receiver evidence")
        self.assertEqual(self.guest.body_deliveries, 1)
        self.assertFalse((self.root / "answer").exists())

    def test_nonzero_completion_fails_even_if_body_created_the_marker(self):
        with self.assertRaisesRegex(RuntimeError, "shell status 1"):
            self.submit("touch answer; false")
        self.assertTrue((self.root / "answer").exists())
        self.assertEqual(self.guest.body_deliveries, 1)

    def test_a_body_that_leaves_its_envelope_is_uncertain_not_replayed(self):
        clock = self.receiver_clock(.5)
        self.guest.body_fence = self.root / "escaped-body-fence"
        def observed(command, result):
            parts = shlex.split(command)
            if parts[:4] == ["head", "-c", "512", "--"] and parts[4].endswith("/completed"):
                # The queued fence proves the source returned to the shell;
                # a missing receipt before then would only be early polling.
                self.wait_file(self.guest.body_fence)
                self.assertTrue((self.root / "answer").exists())
                self.assertEqual(list(self.root.glob("*/completed")), [])
                self.assertEqual(result.stdout, "")
                clock.expire_after_refusal("body returned past its envelope without completion")
        self.guest.after_observation = observed
        with self.assertRaises(TerminalCommandUncertain), operation_scope(clock.deadline()):
            self.submit("touch answer; return", seconds=.5)
        self.assertEqual(clock.witness, "body returned past its envelope without completion")
        self.assertTrue((self.root / "answer").exists())
        self.assertEqual(self.guest.body_deliveries, 1)
        self.assertEqual(len(list(self.root.glob("*/claim"))), 1)
        self.assertEqual(list(self.root.glob("*/completed")), [])

    def test_readiness_and_command_share_parent_deadline(self):
        self.guest.drop_ready = 10
        clock = self.receiver_clock(.08)
        def observed(command, result):
            parts = shlex.split(command)
            if parts[:4] == ["head", "-c", "512", "--"] and parts[4].endswith("/r1.ready"):
                self.assertEqual(len(self.guest.commands), 1)
                self.assertEqual(self.guest.drop_ready, 9)
                self.assertEqual(result.stdout, "")
                clock.expire_after_refusal("first dropped readiness probe without a receipt")
        self.guest.after_observation = observed
        with self.assertRaises(OperationExpired):
            with operation_scope(clock.deadline()):
                self.submit("touch answer", seconds=20)
        self.assertEqual(clock.witness, "first dropped readiness probe without a receipt")
        self.assertEqual(self.guest.body_deliveries, 0)

    def test_receiver_refuses_child_shell_partial_path_and_wrong_lifetime(self):
        nonce = uuid.uuid4().hex
        receipt = self.root / "ready"
        ready = self.root / "source"
        atomic_file.write_text(ready, readiness_source(nonce, str(receipt)))
        ready.chmod(0o400)
        os.write(self.guest.master, f". {ready}\n".encode())
        identity = ShellIdentity.receipt(self.wait_file(receipt, content=True), nonce)
        self.assertEqual(identity.pid, self.guest.pid)
        body = self.root / "body"
        atomic_file.write_text(body, command_source(nonce, str(self.root), identity, "touch answer"))
        body.chmod(0o400)
        self.assertNotEqual(subprocess.run(["bash", str(body)], timeout=2).returncode, 0)
        os.write(self.guest.master, f". {body}missing\n".encode())
        wrong = ShellIdentity(identity.pid, identity.start_ticks + 1, identity.tty)
        wrong_body = self.root / "wrong"
        atomic_file.write_text(wrong_body, command_source(nonce, str(self.root), wrong, "touch answer"))
        wrong_body.chmod(0o400)
        os.write(self.guest.master, f". {wrong_body}\ntouch {self.root / 'fence'}\n".encode())
        self.wait_file(self.root / "fence")
        self.assertFalse((self.root / "claim").exists())
        self.assertFalse((self.root / "answer").exists())
        self.assertIsNone(ShellIdentity.receipt(receipt.read_text(), uuid.uuid4().hex))
        self.assertIsNone(completed_status(f"{nonce} {wrong.fields()} 0", nonce, identity))

    def test_subshell_cannot_claim_parent_identity_or_execute_its_source(self):
        nonce = uuid.uuid4().hex
        receipt = self.root / "ready"
        source = self.root / "source"
        atomic_file.write_text(source, readiness_source(nonce, str(receipt)))
        source.chmod(0o400)
        fence = self.root / "subshell-ready-fence"
        os.write(self.guest.master, f"( . {source} ); touch {fence}\n".encode())
        self.wait_file(fence)
        self.assertFalse(receipt.exists(), "a subshell must not publish its parent's $$ as its own")
        os.write(self.guest.master, f". {source}\n".encode())
        identity = ShellIdentity.receipt(self.wait_file(receipt, content=True), nonce)
        body = self.root / "body"
        atomic_file.write_text(body, command_source(nonce, str(self.root), identity, "touch answer; cd /; export VM_BAD=1"))
        body.chmod(0o400)
        fence = self.root / "subshell-body-fence"
        os.write(self.guest.master, f"( . {body} ); touch {fence}\n".encode())
        self.wait_file(fence)
        self.assertFalse((self.root / "claim").exists())
        self.assertFalse((self.root / "answer").exists())

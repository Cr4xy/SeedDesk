from contextlib import contextmanager
import errno
import json
import os
from pathlib import Path
import select
import shlex
import signal
import subprocess
import sys
import unittest

import sys as _dilation_sys
from pathlib import Path as _dilation_path
from unittest import mock as _dilation_mock

_dilation_sys.path.insert(0, str(_dilation_path(__file__).resolve().parents[2] / "scripts"))
import host_pressure  # noqa: E402
import process_scope  # noqa: E402

# Pin host dilation factor to 1 for this module: these fake-clock and subprocess tests assert
# nominal budgets, while generous default dilation is covered by `test_host_pressure`.
_HOST_DILATION_PIN = None


def setUpModule():
    global _HOST_DILATION_PIN
    _HOST_DILATION_PIN = _dilation_mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0)
    _HOST_DILATION_PIN.start()


def tearDownModule():
    if _HOST_DILATION_PIN is not None:
        _HOST_DILATION_PIN.stop()
from native_process_fixture import native_request
from vm_acceptance.application_operations import ProcessIdentity
from vm_acceptance.native_processes import NATIVE_PROCESS_BATCH, native_process_status
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired


POLL_CONTRACT = '''
import select
_kernel_poll = select.poll
class ObservedPoll:
    def __init__(self):
        self.kernel = _kernel_poll()
        self.registered = set()
        self.delivered = set()
    def register(self, fd, events):
        self.kernel.register(fd, events)
        self.registered.add(fd)
    def unregister(self, fd):
        self.kernel.unregister(fd)
        self.registered.remove(fd)
    def poll(self, milliseconds):
        if self.delivered & self.registered:
            raise AssertionError("an ended pidfd remained in the pending poll set")
        events = self.kernel.poll(milliseconds)
        self.delivered.update(fd for fd, _ in events)
        return events
select.poll = ObservedPoll
'''


class NativeProcessGuest:
    def __init__(self, *, observe_poll=False, prefix=""):
        self.observation_authority = ObservationAuthority()
        self.observe_poll = observe_poll
        self.result = None
        self.commands = []
        self.prefix = prefix

    def ssh(self, command, **kwargs):
        request = native_request(command)
        if request is None:
            raise AssertionError("unexpected native process fixture command")
        parts = shlex.split(command)
        self.commands.append(parts)
        script = self.prefix + (POLL_CONTRACT if self.observe_poll else "") + NATIVE_PROCESS_BATCH
        # Execute the exact guest program against real process identities.
        # The optional poll observer only checks descriptor event consumption;
        # kernel polling, pidfd validation and signalling are unchanged.
        self.result = subprocess.run([sys.executable, "-c", script, parts[-1]],
                                     text=True, capture_output=True, check=True, timeout=20)
        return self.result


# A hang guard for a real child process, never a judgement of its speed: the
# Test Worker Pool runs these jobs in the idle CPU class, where a child on a
# busy host can wait many seconds for a CPU before it prints or exits.
REAL_CHILD_STALL_SECONDS = 120


# Avoid `signal.pause()` race (flake reports #0015 and #0016): Python runs handlers only between
# bytecodes, so a SIGTERM arriving right after "ready" and before `pause(2)` is queued by C and
# `pause()` sleeps forever.
# Wait on the signal wakeup descriptor instead so a signal arriving before the wait still returns to
# the interpreter.
CHILD = '''
import os, select, signal, sys
def stopped(signum, frame):
    os.write(1, b"signal\\n")
    if sys.argv[1] == "exit":
        raise SystemExit(0)
signal.signal(signal.SIGTERM, stopped)
wakeup, written = os.pipe()
os.set_blocking(written, False)
signal.set_wakeup_fd(written)
os.write(1, b"ready\\n")
while True:
    select.select([wakeup], [], [])
    os.read(wakeup, 64)
'''


def _child_state(pid):
    lines = []
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.split(":", 1)[0] in {"State", "Threads", "SigQ", "SigPnd", "ShdPnd",
                                         "SigBlk", "SigIgn", "SigCgt"}:
                lines.append(line.replace("\t", " "))
        lines.append("wchan: " + Path(f"/proc/{pid}/wchan").read_text())
    except OSError as error:
        lines.append(f"/proc/{pid} unreadable: {error}")
    return "the SIGTERMed child did not exit: " + "; ".join(lines)


@contextmanager
def native_children(*modes):
    children = []
    failure = None
    try:
        for mode in modes:
            child = subprocess.Popen([sys.executable, "-c", CHILD, mode],
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            children.append(child)
            if not select.select([child.stdout], [], [], REAL_CHILD_STALL_SECONDS)[0] or child.stdout.readline() != b"ready\n":
                raise RuntimeError("the controlled native child did not enter its installed signal handler")
        identities = tuple(ProcessIdentity(child.pid, int(Path(
            f"/proc/{child.pid}/stat").read_text().rsplit(")", 1)[1].split()[19])) for child in children)
        yield children, identities
    except BaseException as error:
        failure = error
        raise
    finally:
        errors = []
        for child in children:
            try:
                if child.poll() is None:
                    child.kill()
            except BaseException as error:
                errors.append(error)
        for child in children:
            try:
                child.wait(timeout=REAL_CHILD_STALL_SECONDS)
            except BaseException as error:
                errors.append(error)
            finally:
                child.stdout.close()
                child.stderr.close()
        if errors:
            cleanup = RuntimeError("controlled native children could not all be reaped")
            for error in errors:
                cleanup.add_note(str(error))
            if failure is None:
                raise cleanup
            failure.add_note(str(cleanup) + ": " + "; ".join(cleanup.__notes__))


class NativeProcessContracts(unittest.TestCase):
    def test_strict_disappearance_keeps_a_real_zombie_pending_until_its_parent_reaps(self):
        with native_children("exit") as (children, identities):
            child = children[0]
            descriptor = os.pidfd_open(child.pid)
            try:
                # Met by the flake hunt at load 25 on 32 CPUs:
                # the pool runs this job in the idle CPU class, and the child
                # took more than ten seconds to be scheduled and exit.
                child.send_signal(signal.SIGTERM)
                exited = select.select([descriptor], [], [], REAL_CHILD_STALL_SECONDS)[0]
                # Report #0016 met the child still standing after 120 s, so the
                # failure names its scheduling state and signal masks.
                self.assertTrue(exited, _child_state(child.pid))
                # Do not call Popen.poll/wait yet: the parent deliberately
                # retains its actual exited child as a zombie.
                guest = NativeProcessGuest()
                ordinary = native_process_status(guest, identities, deadline=Deadline.after(REAL_CHILD_STALL_SECONDS))
                strict = native_process_status(guest, identities, deadline=Deadline.after(REAL_CHILD_STALL_SECONDS),
                                               require_reaped=True)
                self.assertEqual([row.state for row in ordinary], ["gone"])
                self.assertEqual([row.state for row in strict], ["live"])
                self.assertEqual(child.wait(timeout=REAL_CHILD_STALL_SECONDS), 0)
                strict = native_process_status(guest, identities, deadline=Deadline.after(REAL_CHILD_STALL_SECONDS),
                                               require_reaped=True)
                self.assertEqual([row.state for row in strict], ["gone"])
                self.assertTrue(all(command[0] == "python3" for command in guest.commands))
            finally:
                os.close(descriptor)

    def test_strict_birth_read_accepts_only_disappearance_errors_and_never_signals_replacement(self):
        with native_children("exit") as (children, identities):
            for code, expected in ((2, "gone"), (3, "gone"), (13, "error"), (5, "error")):
                with self.subTest(errno=code):
                    prefix = ("from pathlib import Path\n"
                              f"def failed_read(*args, **kwargs): raise OSError({code}, 'controlled read')\n"
                              "Path.read_text = failed_read\n")
                    states = native_process_status(NativeProcessGuest(prefix=prefix), identities,
                                                   deadline=Deadline.after(10), require_reaped=True)
                    self.assertEqual([row.state for row in states], [expected])
            guest = NativeProcessGuest(prefix="from pathlib import Path\nPath.read_text = lambda *a, **k: 'invalid'\n")
            states = native_process_status(guest, identities, deadline=Deadline.after(10), require_reaped=True)
            self.assertEqual([row.state for row in states], ["error"])
            other = ProcessIdentity(identities[0].pid, identities[0].start_ticks + 1)
            states = native_process_status(NativeProcessGuest(), (other,), deadline=Deadline.after(10),
                                           require_reaped=True)
            self.assertEqual([row.state for row in states], ["replaced"])
            self.assertIsNone(children[0].poll())
            self.assertFalse(select.select([children[0].stdout], [], [], 0)[0])

    def test_strict_birth_mode_refuses_signalling_and_non_boolean_admission(self):
        for value, terminate in ((1, False), (None, False), (True, True)):
            guest = NativeProcessGuest()
            with self.subTest(value=value, terminate=terminate), self.assertRaises(TypeError):
                native_process_status(guest, (), deadline=Deadline.after(1),
                                      terminate=terminate, require_reaped=value)
            self.assertEqual(guest.commands, [])

    def test_only_termination_uses_one_privileged_guest_batch(self):
        with native_children("exit") as (children, identities):
            guest = NativeProcessGuest()
            deadline = Deadline.after(10)
            observed = native_process_status(guest, identities, deadline=deadline)
            retired = native_process_status(guest, identities, deadline=deadline, terminate=True)
            self.assertEqual([row.state for row in observed], ["live"])
            self.assertEqual([row.state for row in retired], ["gone"])
            self.assertEqual(len(guest.commands), 2)
            self.assertEqual(guest.commands[0][:-1], ["python3", "-c", NATIVE_PROCESS_BATCH])
            self.assertEqual(guest.commands[1][:-1], ["sudo", "-n", "python3", "-c", NATIVE_PROCESS_BATCH])
            requests = [json.loads(command[-1]) for command in guest.commands]
            self.assertEqual([request["terminate"] for request in requests], [False, True])
            self.assertEqual(requests[0]["processes"], requests[1]["processes"])
            self.assertLessEqual(requests[1]["seconds"], requests[0]["seconds"])
            self.assertEqual(children[0].wait(timeout=REAL_CHILD_STALL_SECONDS), 0)
            self.assertEqual(children[0].stdout.read(), b"signal\n")

    def test_lost_retirement_reply_never_replays_the_signalled_batch(self):
        class LostReply(NativeProcessGuest):
            def ssh(self, command, **kwargs):
                super().ssh(command, **kwargs)
                raise ConnectionError("the completed native batch reply was lost")

        with native_children("exit") as (children, identities):
            guest = LostReply()
            with self.assertRaisesRegex(ConnectionError, "reply was lost"):
                native_process_status(guest, identities, deadline=Deadline.after(10), terminate=True)
            self.assertEqual(len(guest.commands), 1)
            self.assertEqual([row["state"] for row in json.loads(guest.result.stdout)], ["gone"])
            self.assertEqual(children[0].wait(timeout=REAL_CHILD_STALL_SECONDS), 0)
            self.assertEqual(children[0].stdout.read(), b"signal\n")

    def test_native_transport_refuses_mismatched_privilege_before_host_execution(self):
        forms = [
            (["python3", "-c", NATIVE_PROCESS_BATCH], True),
            (["sudo", "-n", "python3", "-c", NATIVE_PROCESS_BATCH], False),
            (["sudo", "python3", "-c", NATIVE_PROCESS_BATCH], True),
            (["sudo", "-n", "-u", "root", "python3", "-c", NATIVE_PROCESS_BATCH], True),
            (["sudo", "-n", "python3", "-c", NATIVE_PROCESS_BATCH, "extra"], True),
            (["python3", "-c", NATIVE_PROCESS_BATCH], 1),
            (["python3", "-c", NATIVE_PROCESS_BATCH], None),
        ]
        for prefix, terminate in forms:
            with self.subTest(prefix=[part for part in prefix if part != NATIVE_PROCESS_BATCH],
                              terminate=terminate):
                guest = NativeProcessGuest()
                request = {"processes": [], "seconds": 1, "terminate": terminate}
                with self.assertRaises(AssertionError):
                    guest.ssh(shlex.join(prefix + [json.dumps(request)]))
                self.assertEqual(guest.commands, [])
                self.assertIsNone(guest.result)
        for terminate in (None, 1, "true"):
            with self.subTest(invalid_termination=terminate):
                guest = NativeProcessGuest()
                with self.assertRaisesRegex(TypeError, "explicit boolean"):
                    native_process_status(guest, (), deadline=Deadline.after(1), terminate=terminate)
                self.assertEqual(guest.commands, [])

    def test_all_births_are_signalled_before_a_stubborn_root_can_consume_the_wait(self):
        with native_children("hold", "exit", "hold") as (children, identities):
            guest = NativeProcessGuest(observe_poll=True)
            # The stubborn birth consumes the guest poll's complete budget.
            # Receiving that late result cannot turn the expired operation
            # into success; retain the actual subprocess output for the oracle.
            with self.assertRaises(OperationExpired):
                native_process_status(guest, identities[:2], deadline=Deadline.after(3), terminate=True)
            statuses = json.loads(guest.result.stdout)
            self.assertEqual([row["state"] for row in statuses], ["timed_out", "gone"])
            self.assertEqual([(row["pid"], row["start_ticks"]) for row in statuses],
                             [(item.pid, item.start_ticks) for item in identities[:2]])
            for child in children[:2]:
                self.assertTrue(select.select([child.stdout], [], [], REAL_CHILD_STALL_SECONDS)[0])
                self.assertEqual(child.stdout.readline(), b"signal\n")
            self.assertIsNone(children[0].poll())
            self.assertEqual(children[1].wait(timeout=REAL_CHILD_STALL_SECONDS), 0)
            self.assertIsNone(children[2].poll(), "an unrequested native process was signalled")
            self.assertFalse(select.select([children[2].stdout], [], [], 0)[0])

    def test_replaced_birth_is_never_signalled_and_does_not_block_the_other_peer(self):
        with native_children("exit", "exit") as (children, identities):
            replacement = ProcessIdentity(identities[0].pid, identities[0].start_ticks + 1)
            statuses = native_process_status(NativeProcessGuest(), (replacement, identities[1]),
                                             deadline=Deadline.after(10), terminate=True)
            self.assertEqual([row.state for row in statuses], ["replaced", "gone"])
            self.assertIsNone(children[0].poll())
            self.assertEqual(children[1].wait(timeout=REAL_CHILD_STALL_SECONDS), 0)
            self.assertFalse(select.select([children[0].stdout], [], [], 0)[0])

    def test_observation_deduplicates_shared_root_and_peer_without_sending_a_signal(self):
        with native_children("exit") as (children, identities):
            statuses = native_process_status(NativeProcessGuest(), identities * 2,
                                             deadline=Deadline.after(10))
            self.assertEqual(len(statuses), 1)
            self.assertEqual(statuses[0].state, "live")
            self.assertIsNone(children[0].poll())
            self.assertFalse(select.select([children[0].stdout], [], [], 0)[0])

    def test_reaped_session_leader_with_live_member_is_observed_gone_without_signalling_member(self):
        leader_script = (
            "import os, signal\n"
            "from pathlib import Path\n"
            "member = os.fork()\n"
            "if member == 0:\n"
            "    os.close(1)\n"
            "    signal.pause()\n"
            "    os._exit(0)\n"
            "ticks = int(Path(f'/proc/{os.getpid()}/stat').read_text().rsplit(')', 1)[1].split()[19])\n"
            "print(ticks, member, flush=True)\n"
        )
        with process_scope.subreaper(), process_scope.descendant_scope():
            with subprocess.Popen(
                [sys.executable, "-c", leader_script],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                text=True,
                start_new_session=True,
            ) as leader:
                line = leader.stdout.readline()
                self.assertTrue(line, "session leader exited before reporting its member")
                leader_ticks, member_pid = map(int, line.split())
                member_fd = os.pidfd_open(member_pid)
            try:
                self.assertEqual(leader.returncode, 0)
                with self.assertRaises(OSError) as raw:
                    os.pidfd_open(leader.pid)
                self.assertIn(errno.errorcode[raw.exception.errno], ("EINVAL", "ESRCH"))
                leader_identity = ProcessIdentity(leader.pid, leader_ticks)
                for terminate in (False, True):
                    with self.subTest(terminate=terminate):
                        statuses = native_process_status(
                            NativeProcessGuest(),
                            (leader_identity,),
                            deadline=Deadline.after(REAL_CHILD_STALL_SECONDS),
                            terminate=terminate,
                        )
                        self.assertEqual([row.state for row in statuses], ["gone"])
                self.assertFalse(select.select([member_fd], [], [], 0)[0], "the live session member was ended")
            finally:
                os.close(member_fd)

    def test_pidfd_open_classifies_only_positive_pid_gone_answers_as_gone(self):
        with native_children("exit") as (children, identities):
            for code, expected in (
                (errno.ESRCH, "gone"),
                (errno.EINVAL, "gone"),
                (errno.ENOENT, "gone"),
                (errno.EMFILE, "error"),
                (errno.EPERM, "error"),
            ):
                for terminate in (False, True):
                    with self.subTest(errno=errno.errorcode[code], terminate=terminate):
                        prefix = (
                            "import os\n"
                            f"def _fail_pin(pid, flags=0): raise OSError({code}, 'controlled pin error')\n"
                            "os.pidfd_open = _fail_pin\n"
                        )
                        statuses = native_process_status(
                            NativeProcessGuest(prefix=prefix),
                            identities,
                            deadline=Deadline.after(10),
                            terminate=terminate,
                        )
                        self.assertEqual([row.state for row in statuses], [expected])
                        self.assertIsNone(children[0].poll())
                        self.assertFalse(select.select([children[0].stdout], [], [], 0)[0])
        payload = json.dumps({"processes": [[0, 1], [-1, 1]], "terminate": False, "seconds": 10})
        result = subprocess.run(
            [sys.executable, "-c", NATIVE_PROCESS_BATCH, payload],
            text=True,
            capture_output=True,
            check=True,
            timeout=20,
        )
        rows = json.loads(result.stdout)
        self.assertEqual([row["state"] for row in rows], ["error", "error"])

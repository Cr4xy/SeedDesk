"""
Tests the finite owned-device protocol using a scripted kernel boundary and controlled failure
schedules.
Opens no real input devices and does not replace disposable-VM uinput/libinput qualification.
"""
from __future__ import annotations

from collections import deque
from contextlib import redirect_stderr, redirect_stdout
import copy
import errno
import io
import json
import os
from pathlib import Path
import select
import shlex
import shutil
import subprocess
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

import physical_input_service as service
from vm_transport import MultiplexedSsh, TransportMetrics
from vm_acceptance.input_receipts import OwnedInputJoin
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, StaleObservation
from vm_acceptance.physical_input import PhysicalInputProducer, RETIRE, qualify_owned_input
from vm_acceptance.ui_outcomes import Observation


ALLOCATION = "a" * 32
BINDING = {"allocation": ALLOCATION, "broker_session": "broker", "source_epoch": 2,
           "device_incarnation": 4, "kernel_device": 123, "kernel_input_id": 789,
           "arrival_serial": 7, "arrival_device_serial": 1}
CREATE = {"operation": "create", "allocation": ALLOCATION}
BIND = {"operation": "bind", **BINDING}
CLOSE = {"operation": "close", "allocation": ALLOCATION}


def emit(reports, batch=1):
    return {"operation": "emit", "allocation": ALLOCATION, "batch_id": batch,
            "reports": reports}


def ack(batch=1, *, serial=8, ordinal=2):
    return {"operation": "ack", **BINDING, "batch_id": batch,
            "serial": serial, "device_serial": ordinal}


SCRIPTED_CHILD = r'''
import os, signal, sys
from physical_input_service import InputFailure, JsonPipe, serve
class TrackedDevice:
    kernel_device = 123
    kernel_input_id = 789
    def __init__(self):
        self.writes, self.events = [], []
    def write(self, edge):
        self.writes.append(edge)
        self.events.append((123456, *edge))
    def read_available(self):
        result, self.events = self.events, []
        return result
    def close(self):
        staged = sys.argv[2] + '.partial'
        with open(staged, 'w') as record:
            if sys.argv[3:] == ['signal-during-close']:
                # Retirement's SIGTERM, arriving while an EOF release runs.
                os.kill(os.getpid(), signal.SIGTERM)
            record.write(repr(self.writes))
        os.replace(staged, sys.argv[2])
def stop(*_args):
    raise InputFailure('interrupted')
signal.signal(signal.SIGTERM, stop)
raise SystemExit(serve(sys.argv[1], 'keyboard', 60, JsonPipe(0, 1), factory=lambda *_: TrackedDevice()))
'''


class ScriptedClock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now


class Device:
    kernel_device = 123
    kernel_input_id = 789

    def __init__(self):
        self.writes = []
        self.events = []
        self.closed = False
        self.chunk = 999
        self.micros = 123456
        self.after_write = lambda _edge: None
        self.on_wait = lambda: None

    def write(self, edge):
        self.writes.append(edge)
        self.after_write(edge)
        self.events.append((self.micros, *edge))

    def read_available(self):
        result, self.events = self.events[:self.chunk], self.events[self.chunk:]
        return result

    def wait(self, budget, pipe):
        budget.remaining()
        pipe.check_peer()
        self.on_wait()

    def close(self):
        self.closed = True


class Pipe:
    def __init__(self, requests):
        self.requests = deque(requests)
        self.answers = []
        self.connected = True
        self.on_write = lambda _value: None

    def check_peer(self):
        if not self.connected:
            raise service.InputFailure("disconnected")

    def read(self, budget):
        budget.remaining()
        if not self.requests:
            raise service.InputFailure("disconnected")
        return self.requests.popleft()

    def write(self, value, budget):
        budget.remaining()
        self.on_write(value)
        self.answers.append(copy.deepcopy(value))


class PhysicalInputServiceContracts(unittest.TestCase):
    def run_service(self, requests, *, device=None, pipe=None, clock=None, kind="keyboard"):
        device, pipe = device or Device(), pipe or Pipe(requests)
        log = io.StringIO()
        with redirect_stderr(log):
            status = service.serve(ALLOCATION, kind, 20, pipe,
                factory=lambda _allocation, _kind: device, clock=clock or ScriptedClock())
        self.assertTrue(device.closed)
        return status, device, pipe, log.getvalue()

    def test_equal_timestamp_whole_batch_finishes_on_its_actual_final_syn(self):
        reports = [[[1, 30, 1]], [[1, 30, 0]]]
        status, device, pipe, log = self.run_service(
            [CREATE, BIND, emit(reports), ack(serial=9, ordinal=3), CLOSE])
        self.assertEqual(status, 0, log)
        self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)])
        witness = next(value for value in pipe.answers if value["state"] == "witness")
        self.assertEqual(witness["reports"], [
            [[123456, 1, 30, 1], [123456, 0, 0, 0]],
            [[123456, 1, 30, 0], [123456, 0, 0, 0]]])
        self.assertEqual(witness["produced_reports"], 2)

    def test_readback_can_arrive_one_edge_at_a_time_without_extra_input(self):
        device = Device()
        device.chunk = 1
        waits = []
        device.on_wait = lambda: waits.append(True)
        status, device, pipe, log = self.run_service(
            [CREATE, BIND, emit([[[1, 30, 1]]]), ack(), CLOSE], device=device)
        self.assertEqual(status, 0, log)
        self.assertEqual(len(waits), 1)
        self.assertEqual(device.writes[:2], [(1, 30, 1), (0, 0, 0)])
        self.assertEqual(device.writes[2:], [(1, 30, 0), (0, 0, 0)])
        self.assertEqual(pipe.answers[-1]["state"], "closed")

    def test_only_exact_ack_opens_the_next_batch(self):
        for bad_ack in (ack(batch=2), ack(serial=7), ack(ordinal=3),
                        {**ack(), "source_epoch": 99}, {**ack(), "device_incarnation": 5},
                        {**ack(), "arrival_device_serial": True},
                        {**ack(), "kernel_input_id": 999}):
            with self.subTest(bad_ack=bad_ack):
                status, device, pipe, log = self.run_service([
                    CREATE, BIND, emit([[[1, 30, 1]]]), bad_ack,
                    emit([[[1, 30, 0]]], 2)])
                self.assertEqual(status, 1)
                self.assertIn('"physical_input_failure": "identity"', log)
                self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)])
                self.assertEqual(len(pipe.requests), 1)

    def test_lost_ack_or_duplicate_batch_never_replays_business_input(self):
        for tail in ([emit([[[1, 30, 0]]], 2)],
                     [ack(), emit([[[1, 30, 0]]], 1)], [ack(), ack()]):
            with self.subTest(tail=tail):
                status, device, pipe, _log = self.run_service(
                    [CREATE, BIND, emit([[[1, 30, 1]]]), *tail])
                self.assertEqual(status, 1)
                self.assertEqual(sum(value["state"] == "witness" for value in pipe.answers), 1)
                self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)])

    def test_next_batch_after_ack_keeps_same_retained_device_and_counts(self):
        status, device, pipe, log = self.run_service([
            CREATE, BIND, emit([[[1, 30, 1]]]), ack(),
            emit([[[1, 30, 0]]], 2), ack(2, serial=11, ordinal=3), CLOSE])
        self.assertEqual(status, 0, log)
        self.assertEqual([value["produced_reports"] for value in pipe.answers
                          if value["state"] == "witness"], [1, 2])
        self.assertEqual(len(device.writes), 4)

    def test_input_before_actual_bind_refuses_without_any_edge(self):
        status, device, _pipe, log = self.run_service([CREATE, emit([[[1, 30, 1]]])])
        self.assertEqual(status, 1)
        self.assertFalse(device.writes)
        self.assertIn('"physical_input_failure": "order"', log)

    def test_held_removal_closes_the_device_without_fabricating_key_releases(self):
        removal = {"operation": "remove_held", **BINDING, "serial": 8, "device_serial": 2}
        status, device, pipe, log = self.run_service([
            CREATE, BIND, emit([[[1, 30, 1]]]), ack(), removal, CLOSE])
        self.assertEqual(status, 0, log)
        self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0)])
        self.assertEqual(pipe.answers[-2], {"state": "device_removed", **BINDING,
                                           "serial": 8, "device_serial": 2})

    def test_unconsumed_or_foreign_removal_uses_normal_release_cleanup(self):
        removal = {"operation": "remove_held", **BINDING, "serial": 8, "device_serial": 2}
        for tail in ([removal], [ack(), {**removal, "device_incarnation": 99}],
                     [ack(), {**removal, "device_serial": True}]):
            with self.subTest(tail=tail):
                status, device, _pipe, _log = self.run_service(
                    [CREATE, BIND, emit([[[1, 30, 1]]]), *tail])
                self.assertEqual(status, 1)
                self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)])

    def test_lost_removal_reply_or_later_input_never_replays_the_unplug(self):
        removal = {"operation": "remove_held", **BINDING, "serial": 8, "device_serial": 2}
        for tail in ([], [removal], [emit([[[1, 30, 0]]], 2)]):
            with self.subTest(tail=tail):
                status, device, pipe, _log = self.run_service([
                    CREATE, BIND, emit([[[1, 30, 1]]]), ack(), removal, *tail])
                self.assertEqual(status, 1)
                self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0)])
                self.assertEqual(sum(value["state"] == "device_removed" for value in pipe.answers), 1)

    def test_noop_repeat_mixed_and_unbounded_reports_refuse_before_writes(self):
        for reports in ([], [[[1, 30, 2]]], [[[1, 30, 0]]],
                        [[[1, 30, 1]], [[1, 30, 1]]], [[[1, 30, 1], [1, 31, 1]]],
                        [[[1, 30, 1]]] * 65, [[[1, 272, 1]]]):
            with self.subTest(reports=reports):
                status, device, _pipe, _log = self.run_service([CREATE, BIND, emit(reports)])
                self.assertEqual(status, 1)
                self.assertFalse(device.writes)

    def test_pure_relative_report_is_finite_and_no_pointer_button_claim_exists(self):
        status, device, pipe, log = self.run_service([
            CREATE, BIND, emit([[[2, 0, 12], [2, 1, -7]]]), ack(), CLOSE], kind="relative")
        self.assertEqual(status, 0, log)
        self.assertEqual(device.writes, [(2, 0, 12), (2, 1, -7), (0, 0, 0)])
        for report in ([[2, 0, 0]], [[2, 0, 1], [2, 0, 2]], [[1, 272, 1]]):
            with self.subTest(report=report):
                status, device, _pipe, _log = self.run_service(
                    [CREATE, BIND, emit([report])], kind="relative")
                self.assertEqual(status, 1)
                self.assertFalse(device.writes)

    def test_overflow_duplicate_or_unexpected_readback_destroys_owner(self):
        for addition in ((123456, 0, 3, 0), (123456, 1, 30, 1), (123456, 1, 31, 1)):
            with self.subTest(addition=addition):
                device = Device()
                def disturb(edge):
                    if edge == (0, 0, 0):
                        device.events.append(addition)
                device.after_write = disturb
                status, device, pipe, log = self.run_service(
                    [CREATE, BIND, emit([[[1, 30, 1]]])], device=device)
                self.assertEqual(status, 1)
                self.assertFalse(any(value["state"] == "witness" for value in pipe.answers))
                self.assertNotIn("31", log)

    def test_partial_report_write_and_failed_release_still_destroy_owner(self):
        device = Device()
        def refuse(edge):
            if edge == (0, 0, 0) or edge == (1, 30, 0):
                raise OSError("arbitrary private key payload must stay out of telemetry")
        device.after_write = refuse
        status, device, _pipe, log = self.run_service(
            [CREATE, BIND, emit([[[1, 30, 1]], [[1, 31, 1]]])], device=device)
        self.assertEqual(status, 1)
        self.assertIn((1, 30, 0), device.writes)
        self.assertIn((1, 31, 0), device.writes)
        self.assertEqual(json.loads(log), {"physical_input_failure": "device_io", "cleanup_failed": True})

    def test_expired_readback_releases_independently_of_action_budget(self):
        clock, device = ScriptedClock(), Device()
        device.after_write = lambda edge: setattr(clock, "now", 20) if edge == (0, 0, 0) else None
        status, device, _pipe, log = self.run_service(
            [CREATE, BIND, emit([[[1, 30, 1]]])], device=device, clock=clock)
        self.assertEqual(status, 1)
        self.assertEqual(device.writes, [(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)])
        self.assertIn('"physical_input_failure": "deadline"', log)

    def test_lost_witness_reply_releases_then_destroys_without_ack(self):
        pipe = Pipe([CREATE, BIND, emit([[[1, 30, 1]]]), ack()])
        def lose_reply(value):
            if value["state"] == "witness":
                raise service.InputFailure("disconnected")
        pipe.on_write = lose_reply
        status, device, pipe, log = self.run_service([], pipe=pipe)
        self.assertEqual(status, 1)
        self.assertEqual(len(pipe.requests), 1)
        self.assertIn((1, 30, 0), device.writes)
        self.assertIn('"physical_input_failure": "disconnected"', log)

    def test_no_device_exists_before_starting_receipt_was_accepted(self):
        factory_calls = []
        pipe = Pipe([])
        log = io.StringIO()
        with redirect_stderr(log):
            status = service.serve(ALLOCATION, "keyboard", 20, pipe,
                factory=lambda *_args: factory_calls.append(True))
        self.assertEqual(status, 1)
        self.assertFalse(factory_calls)
        self.assertEqual(pipe.answers[0]["state"], "starting")

    def test_linux_owner_selects_clock_before_ready_and_never_enables_ev_rep(self):
        calls = []
        reader = SimpleNamespace(fd=77, capabilities=lambda: {1: [30]}, active_keys=lambda: [],
                                 read_one=lambda: None)
        class UInput:
            def __init__(self, capabilities, **_kwargs):
                self.device = reader
                calls.append(("create", capabilities))
            def close(self):
                calls.append(("close",))
        module = ModuleType("evdev")
        module.UInput = UInput
        with patch.dict(sys.modules, {"evdev": module}), \
             patch.object(service.fcntl, "ioctl", side_effect=lambda *args: calls.append(("clock", args))), \
             patch.object(service.os, "fstat", return_value=SimpleNamespace(st_rdev=123)), \
             patch.object(service.os.path, "realpath", return_value="/sys/devices/virtual/input/input789/event4"):
            owner = service.EvdevOwner(ALLOCATION, "keyboard")
            self.assertNotIn(service.EV_REP, calls[0][1])
            self.assertEqual(calls[1][0], "clock")
            self.assertEqual(calls[1][1][1], service.EVIOCSCLOCKID)
            self.assertEqual(owner.kernel_input_id, 789)
            owner.close()
        self.assertEqual(calls[-1], ("close",))


class PhysicalInputPipeContracts(unittest.TestCase):
    def run_retire(self, request, *, expect_exit=None):
        output = io.StringIO()
        with patch.object(sys, "argv", ["retire", json.dumps(request)]), redirect_stdout(output):
            if expect_exit is None:
                exec(compile(RETIRE, "physical_input_retire", "exec"), {})
            else:
                with self.assertRaises(SystemExit) as stopped:
                    exec(compile(RETIRE, "physical_input_retire", "exec"), {})
                self.assertEqual(stopped.exception.code, expect_exit)
        raw = output.getvalue()
        return raw, json.loads(raw)

    def run_scripted_child_eof(self, *extra_args):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        result_path = directory / "retirement"
        environment = {**os.environ, "PYTHONPATH": str(Path(__file__).parent)}
        child = subprocess.Popen(
            [sys.executable, "-u", "-c", SCRIPTED_CHILD, ALLOCATION, str(result_path), *extra_args],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=environment)
        try:
            pipe = service.JsonPipe(child.stdout.fileno(), child.stdin.fileno())
            budget = service.Budget(60)
            self.assertEqual(pipe.read(budget)["state"], "starting")
            pipe.write(CREATE, budget)
            self.assertEqual(pipe.read(budget)["state"], "ready")
            pipe.write(BIND, budget)
            self.assertEqual(pipe.read(budget)["state"], "bound")
            pipe.write(emit([[[1, 30, 1]]]), budget)
            self.assertEqual(pipe.read(budget)["state"], "witness")
            child.stdin.close()
            self.assertEqual(child.wait(timeout=budget.remaining()), 1)
            return result_path.read_text(), child.stderr.read().decode()
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=60)
            for stream in (child.stdin, child.stdout, child.stderr):
                stream.close()

    def test_stat_reader_accepts_reaping_between_open_and_read(self):
        child = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.buffer.read(1)"],
                                 stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
        target = f"/proc/{child.pid}/stat"
        real_open = open
        try:
            with real_open(target) as stream:
                start = int(stream.read().rsplit(")", 1)[1].split()[19])
            opened = []
            def open_then_reap(path, *args, **kwargs):
                stream = real_open(path, *args, **kwargs)
                if path == target:
                    opened.append(path)
                    # Keep the actual proc inode open, then reap before birth()
                    # reads it. Linux reports ESRCH at read, without any timing race.
                    child.stdin.write(b"x")
                    child.stdin.flush()
                    child.wait(timeout=30)
                return stream
            with patch("builtins.open", open_then_reap), \
                    patch("signal.pidfd_send_signal", side_effect=AssertionError("a reaped birth must not be signalled")):
                _raw, parsed = self.run_retire({"pid": child.pid, "start_ticks": start, "seconds": 1})
            self.assertEqual(opened, [target])
            self.assertEqual(parsed, {"retired": True})
        finally:
            child.stdin.close()
            child.wait(timeout=30)

    def test_non_disappearance_proc_errors_remain_typed_failures(self):
        request = {"pid": 123, "start_ticks": 456, "seconds": 1}
        for problem in (PermissionError(errno.EACCES, "private contents"),
                        OSError(errno.EIO, "private contents"), None):
            with self.subTest(problem=type(problem).__name__):
                opener = (patch("builtins.open", side_effect=problem) if problem is not None else
                          patch("builtins.open", return_value=io.StringIO("invalid private proc contents")))
                with opener, \
                        patch("signal.pidfd_send_signal", side_effect=AssertionError("uncertain births must not be signalled")):
                    raw, parsed = self.run_retire(request, expect_exit=1)
                self.assertEqual(parsed, {
                    "retired": False, "phase": "birth", "pid": 123, "start_ticks": 456,
                    "failure": "os_error" if problem is not None else "proc_format",
                    "errno": problem.errno if problem is not None else None})
                self.assertNotIn("private", raw)

    def test_pidfd_exit_does_not_accept_an_unreaped_helper(self):
        child = subprocess.Popen([sys.executable, "-c", "pass"],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
        descriptor = os.pidfd_open(child.pid)
        try:
            poller = select.poll()
            poller.register(descriptor, select.POLLIN)
            self.assertTrue(poller.poll(int(Deadline.after(30).remaining * 1000)))
            # Leave the exited child as a zombie until after this assertion.
            with open(f"/proc/{child.pid}/stat") as stream:
                start = int(stream.read().rsplit(")", 1)[1].split()[19])
            clock = ScriptedClock()
            def wait(_read, _write, _errors, seconds):
                clock.now += seconds
                return [], [], []
            with patch("time.monotonic", clock), patch("select.select", wait):
                _raw, parsed = self.run_retire({"pid": child.pid, "start_ticks": start, "seconds": .1}, expect_exit=1)
            self.assertEqual(parsed, {
                "retired": False, "phase": "reap", "failure": "reap_deadline", "errno": None,
                "pid": child.pid, "start_ticks": start})
        finally:
            os.close(descriptor)
            child.wait(timeout=60)

    def test_complete_late_read_and_partial_lines_share_one_deadline(self):
        read_fd, write_fd = os.pipe()
        answer_read, answer_write = os.pipe()
        for descriptor in (read_fd, write_fd, answer_read, answer_write):
            self.addCleanup(os.close, descriptor)
        pipe = service.JsonPipe(read_fd, answer_write)
        clock = ScriptedClock()
        budget = service.Budget(1, clock=clock)
        writes = deque([b'{"x":', b'1}\n'])
        def readable(*_args):
            os.write(write_fd, writes.popleft())
            clock.now += .6
            return [read_fd], [], []
        with patch.object(service.select, "select", side_effect=readable):
            with self.assertRaisesRegex(service.InputFailure, "deadline"):
                pipe.read(budget)
        self.assertEqual(clock.now, 1.2)

    def test_eof_real_child_releases_held_device_and_exits(self):
        # This child runs the real service loop and pipe reader with a scripted
        # device. EOF is the independent owner, without a requested close/ACK.
        result, _stderr = self.run_scripted_child_eof()
        self.assertIn("(1, 30, 0)", result)

    def test_a_retirement_signal_waits_for_the_release_eof_started(self):
        # Retirement closes the pipe and then sends SIGTERM; a signal that
        # lands inside the release must not cut it short.
        result, stderr = self.run_scripted_child_eof("signal-during-close")
        self.assertEqual(result, "[(1, 30, 1), (0, 0, 0), (1, 30, 0), (0, 0, 0)]")
        self.assertIn('"cleanup_failed": false', stderr)

    def test_open_channel_preserves_default_and_allows_one_owned_pipe(self):
        launches = []
        transport = MultiplexedSsh(Path("key"), 1, Path("hosts"), Path("control"), Path("log"),
            TransportMetrics(), popen=lambda _args, **kwargs: launches.append(kwargs))
        with patch.object(transport, "_ensure_started"):
            transport.open_channel("observer")
            transport.open_channel("input owner", stdin=subprocess.PIPE)
        self.assertEqual([launch["stdin"] for launch in launches],
                         [subprocess.DEVNULL, subprocess.PIPE])
        self.assertEqual(launches[0]["pass_fds"], launches[1]["pass_fds"])


class PhysicalInputOwnerContracts(unittest.TestCase):
    def setUp(self):
        self.result_path = Path(self.enterContext(tempfile.TemporaryDirectory())) / "retirement"
        self.authority = ObservationAuthority()
        self.commands = []

        def open_channel(command, **kwargs):
            self.commands.append(command)
            # Model SSH/sudo's remote parent separately from the helper. Its
            # wait reaps that birth before the host reaps its channel process.
            parent = ("import subprocess,sys; "
                      "child=subprocess.Popen([sys.executable,'-u','-c',sys.argv[1],*sys.argv[2:]]); "
                      "raise SystemExit(child.wait())")
            return subprocess.Popen(
                [sys.executable, "-u", "-c", parent, SCRIPTED_CHILD, ALLOCATION, str(self.result_path)],
                stdout=subprocess.PIPE, stdin=kwargs["stdin"], stderr=kwargs["stderr"],
                env={**os.environ, "PYTHONPATH": str(Path(__file__).parent)})

        def ssh(command, *, check=True):
            parts = shlex.split(command)
            self.assertEqual(parts[:4], ["sudo", "-n", "/usr/bin/python3", "-c"])
            self.assertEqual(parts[4], RETIRE)
            request = json.loads(parts[5])
            return subprocess.run([sys.executable, "-c", RETIRE, parts[5]],
                                  capture_output=True, text=True, check=check,
                                  timeout=request["seconds"] + 1)

        self.guest = SimpleNamespace(observation_authority=self.authority,
                                     ssh_transport=SimpleNamespace(open_channel=open_channel), ssh=ssh)
        self.owner = PhysicalInputProducer(self.guest, allocation=ALLOCATION)
        self.addCleanup(self.retire_now)
        self.deadline = Deadline.after(30)

    def retire_now(self):
        self.owner.retire(deadline=Deadline.after(30))

    def emit_and_ack(self, batch=1, reports=None, *, serial=8, ordinal=2):
        self.owner.emit(batch, [[1, 42, 1]] if reports is None else reports, deadline=self.deadline)
        consumed = self.owner.consumed(self.observation(
            serial, ordinal=ordinal, micros=123456, kind="key", generation="applied"))
        self.owner.acknowledge(consumed, deadline=self.deadline)
        return consumed

    @staticmethod
    def retirement_failure_fields(exception):
        prefix = "guest retirement failure: "
        detail = next(note for note in exception.__notes__ if note.startswith(prefix))
        return detail, json.loads(detail.removeprefix(prefix))

    def observation(self, serial=7, *, ordinal=1, micros=None, kind="device_added",
                    generation="not_required", settled=None):
        progress = {"event": {"source_epoch": 2, "serial": serial, "device_incarnation": 4,
                             "kernel_device": 123, "kernel_input_id": 789,
                             "device_serial": ordinal, "source_micros": micros, "kind": kind},
                    "broker_routed": True, "generation": generation}
        value = {"source_epoch": 2, "ordered": True, "history_truncated": True,
                 "events": [progress], "devices": [progress],
                 "settled": {"source_epoch": 2, "serial": serial if settled is None else settled}}
        return Observation(self.authority.capture(), desktop={"schema": 1, "session_id": "broker",
                                                              "input": value})

    def started(self):
        ready = self.owner.start(deadline=self.deadline)
        self.assertEqual(ready["produced_reports"], 0)
        join = OwnedInputJoin.observe(ready, self.observation())
        self.owner.bind(join, deadline=self.deadline)
        return ready, join

    def test_real_pipe_join_waits_consumption_then_allows_equal_time_final_release(self):
        self.started()
        self.owner.emit(1, [[1, 42, 1]], deadline=self.deadline)
        self.assertIsNone(self.owner.consumed(self.observation()))
        pending = self.observation(8, ordinal=2, micros=123456, kind="key", generation="pending", settled=7)
        self.assertIsNone(self.owner.consumed(pending))
        consumed = self.owner.consumed(self.observation(
            8, ordinal=2, micros=123456, kind="key", generation="applied"))
        self.owner.acknowledge(consumed, deadline=self.deadline)
        self.emit_and_ack(2, [[1, 42, 0]], serial=9, ordinal=3)
        self.retire_now()
        self.assertEqual(self.result_path.read_text(),
                         "[(1, 42, 1), (0, 0, 0), (1, 42, 0), (0, 0, 0)]")
        self.assertIsNotNone(self.owner._process.returncode)

    def test_held_removal_waits_for_actual_generation_and_prior_input_before_reaping(self):
        self.started()
        self.emit_and_ack()
        self.owner.remove_held(deadline=self.deadline)
        self.assertIsNone(self.owner._process.poll())
        self.assertIsNone(self.owner.removed(self.observation(8, ordinal=2, micros=123456, kind="key")))
        self.assertIsNone(self.owner.removed(self.observation(
            11, ordinal=5, kind="device_removed", generation="pending", settled=8)))
        self.assertIsNone(self.owner.removed(self.observation(
            11, ordinal=5, kind="device_removed", generation="applied", settled=8)))
        removed = self.owner.removed(self.observation(
            11, ordinal=5, kind="device_removed", generation="applied"))
        self.assertEqual((removed.serial, removed.device_serial), (11, 5))
        self.retire_now()
        self.assertIsNotNone(self.owner._process.returncode)
        self.assertEqual(self.result_path.read_text(), "[(1, 42, 1), (0, 0, 0)]")

    def test_lost_held_removal_reply_revokes_input_but_cleanup_reaps_the_same_child(self):
        self.started()
        self.emit_and_ack()
        original = self.owner._exchange

        def lost(request, deadline):
            original(request, deadline)
            raise TimeoutError("controlled lost destruction reply")

        with patch.object(self.owner, "_exchange", side_effect=lost):
            with self.assertRaises(TimeoutError):
                self.owner.remove_held(deadline=self.deadline)
        for operation in (lambda: self.owner.emit(2, [[1, 42, 0]], deadline=self.deadline),
                          lambda: self.owner.remove_held(deadline=self.deadline)):
            with self.assertRaises(service.InputFailure):
                operation()
        self.retire_now()
        self.assertIsNotNone(self.owner._process.returncode)
        self.assertEqual(self.result_path.read_text(), "[(1, 42, 1), (0, 0, 0)]")

    def test_missing_ack_refuses_second_business_batch_and_retains_cleanup(self):
        self.started()
        self.owner.emit(1, [[1, 42, 1]], deadline=self.deadline)
        with self.assertRaisesRegex(ValueError, "unsubmitted"):
            self.owner.emit(2, [[1, 42, 0]], deadline=self.deadline)
        self.retire_now()
        self.assertEqual(self.result_path.read_text(),
                         "[(1, 42, 1), (0, 0, 0), (1, 42, 0), (0, 0, 0)]")

    def assert_aliased_removal_is_refused(self, field, changed):
        self.started()
        self.emit_and_ack()
        exchange = self.owner._exchange
        calls = []

        def aliased(request, deadline):
            calls.append(request)
            actual = exchange(request, deadline)
            return {**actual, field: changed(actual[field])}

        with patch.object(self.owner, "_exchange", side_effect=aliased):
            with self.assertRaises(service.InputFailure):
                self.owner.remove_held(deadline=self.deadline)
            with self.assertRaises(service.InputFailure):
                self.owner.remove_held(deadline=self.deadline)
        self.assertEqual(len(calls), 1, "a refused reply must not replay the unplug")
        self.assertTrue(self.owner._failed)
        self.retire_now()
        self.assertIsNotNone(self.owner._process.returncode)
        self.assertEqual(self.result_path.read_text(), "[(1, 42, 1), (0, 0, 0)]")

    def test_float_removal_ack_refuses_after_real_unplug_and_retains_reaping(self):
        self.assert_aliased_removal_is_refused("serial", float)

    def test_boolean_removal_ack_cannot_alias_the_original_arrival_ordinal(self):
        self.assert_aliased_removal_is_refused("arrival_device_serial", bool)

    def test_stale_observer_invalidates_business_but_not_exact_birth_retirement(self):
        self.started()
        self.owner.emit(1, [[1, 42, 1]], deadline=self.deadline)
        self.authority.invalidate()
        with self.assertRaises(StaleObservation):
            self.owner.emit(2, [[1, 42, 0]], deadline=self.deadline)
        self.retire_now()
        self.assertIn("(1, 42, 0)", self.result_path.read_text())
        self.assertIsNotNone(self.owner._process.returncode)

    def test_lost_ready_keeps_precreation_birth_for_independent_retirement(self):
        original = self.owner._exchange
        def lose_ready(request, deadline):
            original(request, deadline)
            raise service.InputFailure("disconnected")
        self.owner._exchange = lose_ready
        with self.assertRaisesRegex(service.InputFailure, "disconnected"):
            self.owner.start(deadline=self.deadline)
        self.assertIsNotNone(self.owner._birth)
        self.retire_now()
        self.assertEqual(self.result_path.read_text(), "[]")

    def test_cleanup_never_signals_a_replacement_process_birth(self):
        self.started()
        replacement = {**self.owner._birth, "start_ticks": self.owner._birth["start_ticks"] + 1,
                       "seconds": 30}
        result = self.guest.ssh("sudo -n /usr/bin/python3 -c " + shlex.quote(RETIRE)
                                + " " + shlex.quote(json.dumps(replacement)))
        self.assertEqual(json.loads(result.stdout), {"retired": True})
        os.kill(self.owner._birth["pid"], 0)
        self.assertIsNone(self.owner._process.poll())

    def test_lost_ack_reply_never_allows_a_new_batch(self):
        self.started()
        self.owner.emit(1, [[1, 42, 1]], deadline=self.deadline)
        receipt = self.owner.consumed(self.observation(
            8, ordinal=2, micros=123456, kind="key", generation="applied"))
        original = self.owner._exchange
        def lose_ack(request, deadline):
            original(request, deadline)
            raise service.InputFailure("disconnected")
        self.owner._exchange = lose_ack
        with self.assertRaisesRegex(service.InputFailure, "disconnected"):
            self.owner.acknowledge(receipt, deadline=self.deadline)
        with self.assertRaises(service.InputFailure):
            self.owner.emit(2, [[1, 42, 0]], deadline=self.deadline)
        self.retire_now()
        self.assertEqual(self.result_path.read_text(),
                         "[(1, 42, 1), (0, 0, 0), (1, 42, 0), (0, 0, 0)]")

    def test_failed_retirement_can_be_retried_by_independent_fixture_cleanup(self):
        self.started()
        with patch.object(self.guest, "ssh", side_effect=OSError("lost cleanup transport")), \
                self.assertRaisesRegex(service.InputFailure, "cleanup"):
            self.retire_now()
        self.retire_now()
        self.assertTrue(self.owner._retired)

    def test_remote_retirement_failure_preserves_typed_cause_and_original_failure(self):
        self.started()
        primary = service.InputFailure("kernel_sequence")
        self.owner._poison(primary)
        value = {"retired": False, "phase": "birth", "failure": "os_error", "errno": errno.EACCES,
                 "pid": self.owner._birth["pid"], "start_ticks": self.owner._birth["start_ticks"]}
        response = subprocess.CompletedProcess(
            [], 1, json.dumps(value), "private raw stderr must not enter telemetry")
        with patch.object(self.guest, "ssh", return_value=response), \
                self.assertRaises(service.InputFailure) as failed:
            self.retire_now()
        detail, fields = self.retirement_failure_fields(failed.exception)
        self.assertEqual(fields, {
            **{key: value[key] for key in value if key != "retired"}, "exit_status": 1})
        self.assertIn(detail, primary.__notes__)
        self.assertEqual(primary.code, "kernel_sequence")
        self.assertIs(self.owner._failure, primary)
        self.assertIsNotNone(self.owner._process.returncode)
        self.assertFalse(self.owner._retired)
        self.assertNotIn("private", repr(failed.exception.__notes__))

    def test_retirement_refuses_malformed_wrong_birth_and_nonzero_success_replies(self):
        self.started()
        value = {"retired": False, "phase": "birth", "failure": "os_error", "errno": errno.EACCES,
                 "pid": self.owner._birth["pid"], "start_ticks": self.owner._birth["start_ticks"]}
        replies = [(True, {"retired": True}), (1, {"retired": True}), (0, {"retired": 1}),
                   (1, {**value, "pid": value["pid"] + 1}), (1, {**value, "errno": True}),
                   (1, {**value, "phase": ["birth"]}), (1, {**value, "raw": "private contents"})]
        for status, answer in replies:
            with self.subTest(status=status, answer=answer):
                response = subprocess.CompletedProcess([], status, json.dumps(answer), "private raw stderr")
                with patch.object(self.guest, "ssh", return_value=response), \
                        self.assertRaises(service.InputFailure) as failed:
                    self.retire_now()
                detail, fields = self.retirement_failure_fields(failed.exception)
                self.assertEqual(fields["phase"], "reply")
                self.assertEqual(fields["failure"], "invalid")
                self.assertEqual(fields["exit_status"], status if type(status) is int else None)
                self.assertEqual(fields["pid"], self.owner._birth["pid"])
                self.assertFalse(self.owner._retired)
                self.assertIsNotNone(self.owner._process.returncode)
                self.assertNotIn("private", detail)

    def test_failed_kernel_report_preserves_only_typed_helper_diagnostic(self):
        self.started()
        with self.assertRaises(service.InputFailure) as failed:
            # No press preceded this release; the kernel would suppress it.
            self.owner.emit(1, [[1, 42, 0]], deadline=self.deadline)
        self.retire_now()
        self.assertIn("guest physical input failed: kernel_sequence", failed.exception.__notes__)
        self.assertNotIn("42", repr(failed.exception.__notes__))


class PhysicalInputQualificationContracts(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.work = self.root / "disposable-work"
        self.work.mkdir()
        self.clock = ScriptedClock()
        def sleep(seconds):
            self.clock.now += seconds
        self.deadline = Deadline(1, Clock(self.clock, sleep))
        self.authority = ObservationAuthority()
        self.guest = SimpleNamespace(work=self.work, observation_authority=self.authority,
                                     observe_desktop=lambda: self.desktop)
        self.owners = []
        self.fault = None
        self.acknowledged = []
        self.retired = []

        test = self
        class Producer:
            # Script only the guest/kernel adapter. Qualification still uses
            # real OwnedInputJoin admission, receipts, and source removal.
            def __init__(self, guest, *, kind):
                self.kind = kind
                self.offset = 0 if kind == "keyboard" else 100
                self.identity = {**BINDING, "allocation": ("a" if self.offset == 0 else "b") * 32,
                                 "device_incarnation": 4 + self.offset,
                                 "kernel_device": 123 + self.offset,
                                 "kernel_input_id": 789 + self.offset,
                                 "arrival_serial": 7 + self.offset}

            def publish(self, kind, ordinal, micros=None):
                event = {"source_epoch": 2, "serial": 6 + ordinal + self.offset,
                         "device_incarnation": self.identity["device_incarnation"],
                         "device_serial": ordinal, "kernel_device": self.identity["kernel_device"],
                         "kernel_input_id": self.identity["kernel_input_id"],
                         "source_micros": micros, "kind": kind}
                progress = {"event": event, "broker_routed": True, "generation": "applied"}
                test.desktop = {"schema": 1, "session_id": "broker", "input": {
                    "source_epoch": 2, "ordered": True, "history_truncated": True,
                    "events": [progress], "devices": [progress],
                    "settled": {"source_epoch": 2, "serial": event["serial"]}}}

            def start(self, *, deadline):
                self.publish("device_added", 1)
                return {"schema": 1, "allocation": self.identity["allocation"],
                        "kernel_device": self.identity["kernel_device"],
                        "kernel_input_id": self.identity["kernel_input_id"],
                        "clock": "monotonic", "repeat": "disabled", "produced_reports": 0,
                        "device_kind": self.kind}

            def bind(self, join, *, deadline):
                test.assertEqual(join.binding, self.identity)
                self.join = join

            def emit(self, batch, report, *, deadline):
                self.join.admit(batch, report)
                self.witness = {"schema": 1, **self.identity, "batch_id": batch,
                                "clock": "monotonic", "produced_reports": batch,
                                "reports": [[[123456, *edge] for edge in [*report, [0, 0, 0]]]]}
                self.publish("key" if self.kind == "keyboard" else "pointer_motion", batch + 1, 123456)

            def consumed(self, observation):
                return self.join.consumed(observation, self.witness)

            def acknowledge(self, receipt, *, deadline):
                if test.fault == "ack" and self.kind == "relative" and receipt.device_serial == 3:
                    raise service.InputFailure("disconnected")
                self.join.acknowledged(receipt)
                test.acknowledged.append((self.kind, receipt.device_serial))

            def retire(self, *, deadline):
                if test.fault == "retire" and self.kind == "relative":
                    raise service.InputFailure("cleanup")
                self.join.retire()
                test.retired.append(self.kind)
                if test.fault != "removal" or self.kind != "relative":
                    self.publish("device_removed", 4)

        self.enterContext(patch("vm_acceptance.physical_input.PhysicalInputProducer", Producer))

    def document(self):
        return json.loads((self.work / "physical-input-witness.json").read_text())

    def run_faulted(self, fault, expected_exception, regex=None):
        self.fault = fault
        output = io.StringIO()
        assertion = (self.assertRaisesRegex(expected_exception, regex)
                     if regex is not None else self.assertRaises(expected_exception))
        with redirect_stdout(output), assertion:
            qualify_owned_input(self.guest, self.owners, deadline=self.deadline)
        self.assertEqual(output.getvalue(), "")
        document = self.document()
        self.assertEqual(document["stage"], "incomplete")
        relative = document["devices"][1]
        self.assertNotIn("removed_serial", relative)
        return document, relative

    def test_success_receipts_survive_disposable_work_deletion_without_packet_contents(self):
        log = self.root / "output.log"
        with log.open("w") as output, redirect_stdout(output):  # atomic-write: exempt captures stdout, read after the call returns
            qualify_owned_input(self.guest, self.owners, deadline=self.deadline)
        document = self.document()
        shutil.rmtree(self.work)
        lines = log.read_text().splitlines()
        self.assertEqual(len(lines), 1)
        prefix = "physical_input_witness "
        self.assertTrue(lines[0].startswith(prefix))
        self.assertLessEqual(len(lines[0].removeprefix(prefix).encode()), 8192)
        self.assertEqual(json.loads(lines[0].removeprefix(prefix)), document)
        self.assertEqual(document["stage"], "consumed_and_removed")
        self.assertEqual(self.retired, ["keyboard", "relative"])
        self.assertEqual(self.acknowledged, [("keyboard", 2), ("keyboard", 3),
                                            ("relative", 2), ("relative", 3)])
        self.assertEqual(set(document), {"schema", "stage", "devices"})
        for owner, row in zip(self.owners, document["devices"], strict=True):
            with self.subTest(kind=owner.kind):
                self.assertEqual(set(row), set(BINDING) | {
                    "kind", "reports", "stage", "consumed", "last_consumed_serial",
                    "last_device_serial", "removed_serial", "removed_device_serial"})
                self.assertEqual({key: row[key] for key in BINDING}, owner.identity)
                self.assertEqual(row["stage"], "removed")
                self.assertEqual(row["reports"], 2)
                self.assertEqual(row["last_device_serial"], 3)
                self.assertEqual(row["removed_device_serial"], 4)
                self.assertEqual(row["removed_serial"], 10 + owner.offset)
                self.assertEqual(row["consumed"], [
                    {"batch_id": batch, "serial": 7 + owner.offset + batch,
                     "device_serial": batch + 1, "source_micros": 123456,
                     "kind": "key" if owner.kind == "keyboard" else "pointer_motion"}
                    for batch in (1, 2)])
        self.assertNotIn(str(self.work), lines[0])
        self.assertNotIn("\"42\"", lines[0])

    def test_lost_ack_retains_only_prior_completed_stages_without_success_marker(self):
        document, relative = self.run_faulted("ack", service.InputFailure, "disconnected")
        self.assertEqual(document["devices"][0]["stage"], "removed")
        self.assertEqual(relative["stage"], "consumed")
        self.assertEqual([receipt["batch_id"] for receipt in relative["consumed"]], [1])
        self.assertEqual(len(self.owners), 2)

    def test_failed_retirement_has_no_success_marker_or_removal_claim(self):
        _document, relative = self.run_faulted("retire", service.InputFailure, "cleanup")
        self.assertEqual(relative["stage"], "consumed")
        self.assertEqual(len(relative["consumed"]), 2)

    def test_missing_consumed_removal_retains_retirement_without_success_marker(self):
        from vm_acceptance.causal_wait import ConditionExpired
        _document, relative = self.run_faulted("removal", ConditionExpired)
        self.assertEqual(relative["stage"], "retired")
        self.assertEqual(len(relative["consumed"]), 2)
        self.assertEqual(self.retired, ["keyboard", "relative"])

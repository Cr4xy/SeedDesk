#!/usr/bin/env python3
"""Disposable-guest uinput owner sent over one retained SSH channel: opens only the uinput device it
creates and witnesses kernel readback only (not libinput, broker, client, or presentation
completion); caller must retain it until the exact broker-consumed ACK or retirement.
"""
from __future__ import annotations

import fcntl
import json
import math
import os
import select
import signal
import struct
import sys
import time


SCHEMA = 1
MAX_BYTES = 32768
MAX_REPORTS = 64
MAX_BATCH_ID = 2**64 - 1
EV_SYN, EV_KEY, EV_REL, EV_REP = 0, 1, 2, 20
SYN_REPORT, SYN_DROPPED = 0, 3
REL_X, REL_Y = 0, 1
BTN_LEFT = 0x110
EVIOCSCLOCKID = 0x400445A0  # Linux _IOW('E', 0xa0, int).
BIND_FIELDS = {"broker_session", "source_epoch", "device_incarnation",
               "arrival_serial", "arrival_device_serial", "kernel_device",
               "kernel_input_id", "allocation"}
FAILURES = frozenset({"protocol", "identity", "order", "bounds", "deadline",
                      "disconnected", "kernel_sequence", "kernel_overflow",
                      "device_io", "cleanup", "interrupted", "internal"})


#: The signals that end the helper early. None of them may interrupt the
#: release of what the device holds (`serve`).
CLEANUP_SIGNALS = frozenset({signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGALRM})


class InputFailure(RuntimeError):
    """Finite, content-free failure vocabulary; never includes requested keys."""

    def __init__(self, code):
        self.code = code if code in FAILURES else "internal"
        super().__init__("physical input: " + self.code)


def uint(value, *, zero=False):
    return type(value) is int and (0 if zero else 1) <= value <= MAX_BATCH_ID


def allocation_id(value):
    if (type(value) is not str or len(value) != 32
            or any(c not in "0123456789abcdef" for c in value)):
        raise InputFailure("identity")
    return value


def process_birth():
    def birth(pid):
        with open(f"/proc/{pid}/stat") as stream:
            return int(stream.read().rsplit(")", 1)[1].split()[19])
    pid, parent = os.getpid(), os.getppid()
    return {"pid": pid, "start_ticks": birth(pid),
            "parent_pid": parent, "parent_start_ticks": birth(parent)}


def validate_binding(value):
    if (type(value) is not dict or set(value) != BIND_FIELDS
            or type(value["broker_session"]) is not str
            or not 1 <= len(value["broker_session"].encode()) <= 128
            or any(ord(c) < 32 for c in value["broker_session"])
            or any(not uint(value[key]) for key in BIND_FIELDS - {"broker_session", "allocation", "kernel_input_id"})
            or not uint(value["kernel_input_id"], zero=True)
            or value["arrival_device_serial"] != 1):
        raise InputFailure("identity")
    allocation_id(value["allocation"])
    return dict(value)


def validate_reports(reports, kind, held):
    """Refuse no-op/repeat/mixed reports before any write can take effect."""
    if type(reports) is not list or not 1 <= len(reports) <= MAX_REPORTS:
        raise InputFailure("bounds")
    remaining = set(held)
    canonical = []
    for report in reports:
        if type(report) is not list or not 1 <= len(report) <= 2:
            raise InputFailure("protocol")
        edges = []
        for edge in report:
            if (type(edge) is not list or len(edge) != 3
                    or any(type(value) is not int for value in edge)):
                raise InputFailure("protocol")
            event_type, code, value = edge
            if kind == "keyboard":
                if (len(report) != 1 or event_type != EV_KEY or not 1 <= code <= 255
                        or value not in (0, 1) or (code in remaining) == bool(value)):
                    raise InputFailure("kernel_sequence")
                if value:
                    remaining.add(code)
                else:
                    remaining.remove(code)
            elif kind == "relative":
                if (event_type != EV_REL or code not in (REL_X, REL_Y)
                        or not 1 <= abs(value) <= 32767
                        or any(previous[1] == code for previous in edges)):
                    raise InputFailure("kernel_sequence")
            else:
                raise InputFailure("protocol")
            edges.append((event_type, code, value))
        canonical.append(tuple(edges))
    return tuple(canonical), remaining


class Budget:
    def __init__(self, seconds, *, clock=time.monotonic):
        if type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0:
            raise InputFailure("bounds")
        self.clock = clock
        self.expires = clock() + seconds

    def remaining(self):
        left = self.expires - self.clock()
        if left <= 0:
            raise InputFailure("deadline")
        return left


class JsonPipe:
    """One bounded JSON line at a time; partial reads never renew the budget."""

    def __init__(self, reader, writer):
        self.reader, self.writer = reader, writer
        os.set_blocking(reader, False)
        os.set_blocking(writer, False)
        self.buffer = bytearray()

    def check_peer(self):
        poller = select.poll()
        poller.register(self.reader, select.POLLHUP | select.POLLERR | select.POLLNVAL)
        poller.register(self.writer, select.POLLERR | select.POLLHUP | select.POLLNVAL)
        if any(events & (select.POLLHUP | select.POLLERR | select.POLLNVAL)
               for _, events in poller.poll(0)):
            raise InputFailure("disconnected")

    def read(self, budget):
        while True:
            budget.remaining()
            if b"\n" in self.buffer:
                line, _, tail = self.buffer.partition(b"\n")
                self.buffer[:] = tail
                if len(line) > MAX_BYTES or tail:
                    # No pipelined business requests behind an unconsumed ACK.
                    raise InputFailure("protocol")
                try:
                    return json.loads(line)
                except (ValueError, UnicodeError):
                    raise InputFailure("protocol") from None
            if len(self.buffer) > MAX_BYTES:
                raise InputFailure("bounds")
            readable, _, _ = select.select([self.reader], [], [], budget.remaining())
            budget.remaining()
            if readable:
                data = os.read(self.reader, min(4096, MAX_BYTES + 1 - len(self.buffer)))
                if not data:
                    raise InputFailure("disconnected")
                self.buffer.extend(data)

    def write(self, value, budget):
        encoded = json.dumps(value, separators=(",", ":"), allow_nan=False).encode() + b"\n"
        if len(encoded) > MAX_BYTES:
            raise InputFailure("bounds")
        while encoded:
            self.check_peer()
            _, writable, _ = select.select([], [self.writer], [], budget.remaining())
            budget.remaining()
            if writable:
                try:
                    count = os.write(self.writer, encoded)
                except BrokenPipeError:
                    raise InputFailure("disconnected") from None
                encoded = encoded[count:]


class EvdevOwner:
    """The only implementation that opens devices; only executed in the guest."""

    def __init__(self, allocation, kind):
        from evdev import UInput

        capabilities = ({EV_KEY: list(range(1, 256))} if kind == "keyboard" else
                        {EV_KEY: [BTN_LEFT], EV_REL: [REL_X, REL_Y]})
        self.ui = UInput(capabilities, name="SeedDesk finite " + allocation,
                         phys="seeddesk-finite/" + allocation, bustype=6)
        try:
            self.reader = self.ui.device
            if self.reader is None:
                raise InputFailure("device_io")
            # Set before READY, before any edge. Changing clocks with queued
            # input can flush that queue, so this is never repeated later.
            fcntl.ioctl(self.reader.fd, EVIOCSCLOCKID, struct.pack("i", time.CLOCK_MONOTONIC))
            actual = self.reader.capabilities()
            if EV_REP in actual or self.reader.active_keys():
                raise InputFailure("kernel_sequence")
            self.kernel_device = os.fstat(self.reader.fd).st_rdev
            # Resolve inputN while retaining this uinput owner because eventM/dev_t may be reused;
            # the broker joins inputN against libinput's original retained udev syspath, never a
            # later lookup of a possibly reused node.
            parent = os.path.basename(os.path.dirname(os.path.realpath(
                "/sys/dev/char/" + str(os.major(self.kernel_device)) + ":"
                + str(os.minor(self.kernel_device)))))
            suffix = parent.removeprefix("input")
            if (not parent.startswith("input") or not suffix or not suffix.isascii()
                    or not suffix.isdecimal() or len(suffix) > 10):
                raise InputFailure("identity")
            self.kernel_input_id = int(suffix)
            if not uint(self.kernel_device) or self.read_available():
                raise InputFailure("kernel_sequence")
        except BaseException:
            self.ui.close()
            raise

    def write(self, edge):
        self.ui.write(*edge)

    def read_available(self):
        result = []
        while True:
            event = self.reader.read_one()
            if event is None:
                return result
            result.append((event.sec * 1_000_000 + event.usec,
                           event.type, event.code, event.value))
            if len(result) > MAX_REPORTS * 3:
                raise InputFailure("kernel_overflow")

    def wait(self, budget, pipe):
        pipe.check_peer()
        select.select([self.reader.fd, pipe.reader], [], [], budget.remaining())
        budget.remaining()
        pipe.check_peer()
        # Commands cannot overlap readback, including an early ACK.
        if select.select([pipe.reader], [], [], 0)[0]:
            raise InputFailure("order")

    def close(self):
        self.ui.close()


class InputSession:
    def __init__(self, allocation, kind, device):
        self.allocation = allocation_id(allocation)
        if kind not in {"keyboard", "relative"}:
            raise InputFailure("protocol")
        self.kind, self.device = kind, device
        self.binding = None
        self.held = set()
        self.pending = None
        self.completed_batch = 0
        self.last_serial = None
        self.last_device_serial = 1
        self.produced_reports = 0
        self.closed = False
        self.device_removed = False

    def ready(self):
        return {"schema": SCHEMA, "state": "ready", "allocation": self.allocation,
                "kernel_device": self.device.kernel_device, "device_kind": self.kind,
                "kernel_input_id": self.device.kernel_input_id,
                "clock": "monotonic", "repeat": "disabled", "produced_reports": 0,
                **process_birth()}

    def dispatch(self, request, budget, pipe):
        if self.closed:
            raise InputFailure("order")
        if type(request) is not dict or request.get("allocation") != self.allocation:
            raise InputFailure("identity")
        budget.remaining()
        operation = request.get("operation")
        if operation == "bind":
            if self.binding is not None or set(request) != BIND_FIELDS | {"operation"}:
                raise InputFailure("order")
            binding = validate_binding({key: request[key] for key in BIND_FIELDS})
            if (binding["kernel_device"] != self.device.kernel_device
                    or binding["kernel_input_id"] != self.device.kernel_input_id):
                raise InputFailure("identity")
            self.binding = binding
            self.last_serial = binding["arrival_serial"]
            return {"state": "bound", **binding}
        if operation == "close":
            if set(request) != {"operation", "allocation"}:
                raise InputFailure("protocol")
            self.close()
            return {"state": "closed", "allocation": self.allocation}
        if self.binding is None:
            raise InputFailure("order")
        if operation == "remove_held":
            if (self.device_removed or self.pending is not None or self.kind != "keyboard" or not self.held
                    or set(request) != BIND_FIELDS | {"operation", "serial", "device_serial"}
                    or validate_binding({key: request[key] for key in BIND_FIELDS}) != self.binding
                    or not uint(request["serial"]) or request["serial"] != self.last_serial
                    or not uint(request["device_serial"]) or request["device_serial"] != self.last_device_serial):
                raise InputFailure("order")
            # This is the business action under test: unplug the held device.
            # No synthetic key-up is written. Keep the process/control owner
            # alive until the host observes the resulting source removal.
            self.device.close()
            self.device_removed = True
            return {"state": "device_removed", **self.binding,
                    "serial": self.last_serial, "device_serial": self.last_device_serial}
        if self.device_removed:
            raise InputFailure("order")
        if operation == "emit":
            return self._emit(request, budget, pipe)
        if operation == "ack":
            return self._ack(request)
        raise InputFailure("protocol")

    def _emit(self, request, budget, pipe):
        if (set(request) != {"operation", "allocation", "batch_id", "reports"}
                or not uint(request["batch_id"]) or self.pending is not None
                or request["batch_id"] != self.completed_batch + 1):
            raise InputFailure("order")
        reports, final_held = validate_reports(request["reports"], self.kind, self.held)
        if self.device.read_available():
            raise InputFailure("kernel_sequence")
        # Consume the batch before its first possible side effect. No exception
        # or missing reply permits a replay; the outer owner then destroys it.
        self.pending = (request["batch_id"], len(reports))
        self.held.update(code for report in reports for event_type, code, value in report
                         if event_type == EV_KEY and value == 1)
        expected = [edge for report in reports for edge in (*report, (EV_SYN, SYN_REPORT, 0))]
        for edge in expected:
            budget.remaining()
            pipe.check_peer()
            self.device.write(edge)
        observed = []
        while len(observed) < len(expected):
            budget.remaining()
            pipe.check_peer()
            arrived = self.device.read_available()
            for event in arrived:
                if (len(event) != 4 or any(type(value) is not int for value in event)
                        or not uint(event[0], zero=True)):
                    raise InputFailure("kernel_sequence")
                if event[1:3] == (EV_SYN, SYN_DROPPED):
                    raise InputFailure("kernel_overflow")
                index = len(observed)
                if (index >= len(expected) or tuple(event[1:]) != expected[index]
                        or observed and event[0] < observed[-1][0]):
                    raise InputFailure("kernel_sequence")
                observed.append(tuple(event))
            if len(observed) < len(expected):
                self.device.wait(budget, pipe)
        # This is closed by the declared report count, not a later timestamp or
        # fabricated input edge. Repeated microseconds are normal and accepted.
        if self.device.read_available():
            raise InputFailure("kernel_sequence")
        witnessed, cursor = [], 0
        for report in reports:
            end = cursor + len(report) + 1
            witnessed.append([list(event) for event in observed[cursor:end]])
            cursor = end
        self.held = final_held
        self.produced_reports += len(reports)
        return {"schema": SCHEMA, "state": "witness", "allocation": self.allocation,
                **self.binding, "batch_id": request["batch_id"], "produced_reports": self.produced_reports,
                "clock": "monotonic", "reports": witnessed}

    def _ack(self, request):
        if (set(request) != BIND_FIELDS | {"operation", "batch_id", "serial", "device_serial"}
                or self.pending is None or request["batch_id"] != self.pending[0]
                or type(request["batch_id"]) is not int
                or validate_binding({key: request[key] for key in BIND_FIELDS}) != self.binding
                or not uint(request["serial"]) or request["serial"] <= self.last_serial
                or not uint(request["device_serial"])
                or request["device_serial"] != self.last_device_serial + self.pending[1]):
            raise InputFailure("identity")
        self.completed_batch = self.pending[0]
        self.last_serial = request["serial"]
        self.last_device_serial = request["device_serial"]
        self.pending = None
        return {"state": "acknowledged", "allocation": self.allocation,
                "batch_id": self.completed_batch, "serial": self.last_serial,
                "device_serial": self.last_device_serial}

    def close(self):
        if self.closed:
            return
        self.closed = True
        if self.device_removed:
            return
        failed = False
        # Retirement bypasses the consumed-ACK gate and expired action budget.
        # Each release is attempted even when another fails; close is final.
        try:
            for code in sorted(self.held):
                for edge in ((EV_KEY, code, 0), (EV_SYN, SYN_REPORT, 0)):
                    try:
                        self.device.write(edge)
                    except BaseException:
                        failed = True
        finally:
            try:
                self.device.close()
            except BaseException:
                failed = True
        if failed:
            raise InputFailure("cleanup")


def serve(allocation, kind, seconds, pipe, *, factory=EvdevOwner, clock=time.monotonic):
    """One process, one allocation, one device; all exit paths destroy its owner."""
    budget = Budget(seconds, clock=clock)
    session = None
    failure = None
    cleanup_failed = False
    try:
        allocation_id(allocation)
        if kind not in {"keyboard", "relative"}:
            raise InputFailure("protocol")
        pipe.write({"schema": SCHEMA, "state": "starting", "allocation": allocation,
                    **process_birth()}, budget)
        if pipe.read(budget) != {"operation": "create", "allocation": allocation}:
            raise InputFailure("order")
        budget.remaining()
        pipe.check_peer()
        session = InputSession(allocation, kind, factory(allocation, kind))
        pipe.write(session.ready(), budget)
        while not session.closed:
            request = pipe.read(budget)
            result = session.dispatch(request, budget, pipe)
            pipe.write(result, budget)
    except BaseException as error:
        failure = (error.code if isinstance(error, InputFailure) else
                   "device_io" if isinstance(error, OSError) else "internal")
    finally:
        if session is not None:
            # Block CLEANUP_SIGNALS across session.close() because pipe EOF often starts key release
            # right before retirement sends SIGTERM, and an interrupting handler would leave keys
            # held and the device half-closed; unblockable SIGKILL still bounds a hung release.
            previous = signal.pthread_sigmask(signal.SIG_BLOCK, CLEANUP_SIGNALS)
            try:
                session.close()
            except BaseException:
                cleanup_failed = True
            finally:
                # What they asked for has happened: the process is ending.
                while signal.sigtimedwait(CLEANUP_SIGNALS, 0) is not None:
                    pass
                signal.pthread_sigmask(signal.SIG_SETMASK, previous)
    if failure is not None or cleanup_failed:
        # The rich witness travels only on the private pipe. Normal diagnostics
        # retain finite codes/counts, never key codes, device paths or requests.
        print(json.dumps({"physical_input_failure": failure or "cleanup",
                          "cleanup_failed": cleanup_failed}), file=sys.stderr, flush=True)
        return 1
    return 0


def main(arguments):
    if len(arguments) != 3:
        raise InputFailure("protocol")
    def interrupted(_signal, _frame):
        raise InputFailure("interrupted")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    seconds = float(arguments[2])
    Budget(seconds)
    def expired(_signal, _frame):
        raise InputFailure("deadline")
    signal.signal(signal.SIGALRM, expired)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    try:
        return serve(arguments[0], arguments[1], seconds, JsonPipe(0, 1))
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

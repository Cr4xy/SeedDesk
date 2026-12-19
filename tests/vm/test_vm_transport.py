from contextlib import contextmanager, nullcontext
import errno
import itertools
import json
import os
from pathlib import Path
import queue
import socket
import shlex
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

import vm_test
import vm_transport
from scenario_test_support import ManualClock, ssh_result
from scripted_guest import ScriptedClock
from vm_observation import ObservationTiming
import host_pressure
from vm_transport import (
    ACKNOWLEDGED_INPUT_CODES,
    ACKNOWLEDGED_QCODE_TO_EVDEV,
    ACKNOWLEDGED_RELATIVE_CODES,
    GUEST_INPUT_STATE_OBSERVER,
    GUEST_JSON_STATE_OBSERVER,
    InputStateFollower,
    JOURNAL_BARRIER_STALL_SECONDS,
    JOURNAL_BARRIER_TIMEOUT_SECONDS,
    JournalFollower,
    JournalBarrierTimeout,
    JsonStateObserver,
    MultiplexedSsh,
    QmpSession,
    TransportMetrics,
    host_storage_note,
)


@contextmanager
def qmp_test_server(path, serve):
    errors = []
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.bind(str(path))
        listener.listen(1)

        def worker():
            try:
                connection, _ = listener.accept()
            except OSError as error:
                if error.errno != errno.EINVAL:
                    errors.append(error)
                return
            try:
                with connection:
                    serve(connection)
            except Exception as error:
                errors.append(error)

        server = threading.Thread(target=worker)
        server.start()
        try:
            yield server
        finally:
            try:
                listener.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            server.join(timeout=2)
            if server.is_alive():
                raise AssertionError("the QMP test server did not stop")
    if errors:
        raise AssertionError(f"the QMP test server failed: {errors}")


class FakeProcess:
    def __init__(self) -> None:
        self.returncode: int | None = None
        self.terminated = 0
        self.killed = 0

    def poll(self) -> int | None:
        return self.returncode

    def wait(self, timeout: float | None = None) -> int:
        del timeout
        if self.returncode is None:
            self.returncode = 0
        return self.returncode

    def terminate(self) -> None:
        self.terminated += 1
        self.returncode = -15

    def kill(self) -> None:
        self.killed += 1
        self.returncode = -9


class QueueOutput:
    def __init__(self) -> None:
        self.lines: queue.Queue[str | None] = queue.Queue()

    def __iter__(self):
        return self

    def __next__(self) -> str:
        # Until the next line or the process's end (`close`), whatever real
        # time passes: a reader is never told a channel failed because the
        # machine was slow to give the test its turn.
        line = self.lines.get()
        if line is None:
            raise StopIteration
        return line

    def feed(self, message: str, cursor: str) -> None:
        self.lines.put(json.dumps({"MESSAGE": message, "__CURSOR": cursor}) + "\n")

    def close(self) -> None:
        self.lines.put(None)


class FollowerProcess(FakeProcess):
    def __init__(self) -> None:
        super().__init__()
        self.stdout = QueueOutput()
        self.finished = threading.Event()

    def finish(self, returncode: int) -> None:
        self.returncode = returncode
        self.stdout.close()
        self.finished.set()

    def wait(self, timeout: float | None = None) -> int:
        if not self.finished.wait(timeout):
            raise subprocess.TimeoutExpired(["journalctl"], timeout)
        assert self.returncode is not None
        return self.returncode

    def terminate(self) -> None:
        self.terminated += 1
        self.finish(-15)

    def kill(self) -> None:
        self.killed += 1
        self.finish(-9)


def click_follower(cleanup, *, gap_ns=5_000_000, receipt_ns=200_000, release_bracket_ns=2_000, code=0x110):
    """Real InputStateFollower with 1 acknowledged USB mouse click (kernel input 7) as written by
    the in-guest observer: monotonic press_ns, receipt receipt_ns later, release gap_ns after press
    within release_bracket_ns; cleanup is addCleanup.
    """
    from types import SimpleNamespace

    follower = vm_transport.InputStateFollower(None, vm_transport.TransportMetrics(), Path("unused"))
    follower._edge_epoch = 1
    follower._process = FollowerProcess()
    cleanup(follower._process.terminate)
    follower._accept_identity_locked({
        "allocation": follower._identity_allocation, "pid": 99, "start_ticks": 123,
        "devices": [
            {"ordinal": 1, "kernel_device": 456, "kernel_input_id": 7, "device_class": "virtio_relative"},
            {"ordinal": 2, "kernel_device": 457, "kernel_input_id": 9, "device_class": "tablet"},
        ]})
    realtime = 4_000_000_000_000  # how far the guest's realtime clock is ahead of its monotonic one
    press_ns = 1_000_000_000
    release_ns = press_ns + gap_ns

    def edge(sequence, value, stamp, received, bracket):
        return {"sequence": sequence, "device_class": "virtio_relative", "device_ordinal": 1, "type": 1,
                "code": code, "value": value, "kernel_realtime_ns": stamp + realtime,
                "observer_monotonic_ns": received, "observer_realtime_ns": received + realtime + bracket // 2,
                "observer_monotonic_after_realtime_ns": received + bracket}

    with follower._condition:
        follower._retain_edge_locked({"edge": edge(1, 1, press_ns, press_ns + receipt_ns, 2_000)})
        follower._retain_edge_locked({"edge": edge(2, 0, release_ns, release_ns + 150_000, release_bracket_ns)})
    return SimpleNamespace(follower=follower, device=7, press_ns=press_ns, receipt_ns=press_ns + receipt_ns,
                           release_ns=release_ns)


class ChannelWaits:
    """Fake transport channel-wait contract: blocks until channels open or the reader's _thread
    stops, with no wall-clock bound (a hung reader is caught by its job's bound rather than flaking
    on slow hosts).
    """

    CHANNELS = "channels"
    condition: threading.Condition
    processes: list

    def wait_for_processes(self, count: int, reader) -> None:
        thread = reader._thread
        stopped = threading.Event()

        def watch() -> None:
            thread.join()
            with self.condition:
                stopped.set()
                self.condition.notify_all()

        threading.Thread(target=watch, name="fake-transport-reader", daemon=True).start()
        with self.condition:
            while len(self.processes) < count:
                if stopped.is_set():
                    raise AssertionError(f"the reader stopped with {len(self.processes)} {self.CHANNELS} open, "
                                         f"not {count}")
                self.condition.wait()


class FakeJournalTransport(ChannelWaits):
    CHANNELS = "journal channels"

    def __init__(self, metrics: TransportMetrics) -> None:
        self.metrics = metrics
        self.condition = threading.Condition()
        self.processes: list[FollowerProcess] = []
        self.commands: list[str] = []
        self.control_commands: list[str] = []
        #: Lines a command wrote before the follower opened its first channel,
        #: which that channel then streams, as the journal would.
        self.unread: list[tuple[str, str]] = []

    def open_channel(self, command: str, **_kwargs) -> FollowerProcess:
        process = FollowerProcess()
        with self.condition:
            self.commands.append(command)
            self.processes.append(process)
            for message, cursor in self.unread:
                process.stdout.feed(message, cursor)
            self.unread.clear()
            self.condition.notify_all()
        return process

    def command(self, command: str) -> subprocess.CompletedProcess[str]:
        with self.condition:
            marker = command.split("-- ", 1)[1].split(";", 1)[0]
            self.control_commands.append(command)
            lines = [(marker, f"cursor-{len(self.control_commands) + 1}")]
            if len(self.control_commands) == 1:
                lines.insert(0, ("initial-event", "cursor-1"))
            for message, cursor in lines:
                if self.processes:
                    self.processes[-1].stdout.feed(message, cursor)
                else:
                    self.unread.append((message, cursor))
        return ssh_result()


class StalledJournalTransport(FakeJournalTransport):
    """FakeJournalTransport that withholds barrier markers until the stream reopens."""

    def __init__(
        self,
        metrics: TransportMetrics,
        *,
        extra_before_marker: tuple[tuple[str, str], ...] = (),
        marker_cursor: str = "cursor-3",
    ) -> None:
        super().__init__(metrics)
        self.deferred_marker: str | None = None
        self._extra_before_marker = extra_before_marker
        self._marker_cursor = marker_cursor

    def open_channel(self, command: str, **kwargs) -> FollowerProcess:
        process = super().open_channel(command, **kwargs)
        with self.condition:
            if len(self.processes) > 1 and self.deferred_marker is not None:
                for message, cursor in self._extra_before_marker:
                    process.stdout.feed(message, cursor)
                process.stdout.feed(self.deferred_marker, self._marker_cursor)
                self.deferred_marker = None
        return process

    def command(self, command: str, **_kwargs) -> subprocess.CompletedProcess[str]:
        if not self.control_commands:
            return super().command(command)
        marker = command.split("-- ", 1)[1].split(";", 1)[0]
        with self.condition:
            self.control_commands.append(command)
            self.deferred_marker = marker
        return ssh_result()


class AbsentBarrierJournalTransport(FakeJournalTransport):
    """FakeJournalTransport whose whole reads and later barriers never publish the barrier."""

    def command(self, command: str, **_kwargs) -> subprocess.CompletedProcess[str]:
        if "--output=json" in command:
            return ssh_result(
                json.dumps({"MESSAGE": "initial-event", "__CURSOR": "cursor-1"}) + "\n"
            )
        if len(self.control_commands) < 1:
            return super().command(command)
        with self.condition:
            self.control_commands.append(command)
        return ssh_result()


class AcknowledgedKeyGuest:
    """Guest double recording QMP key batches and evdev acknowledgment waits."""

    def __init__(
        self,
        code_map: dict[int, str],
        *,
        record_single_qmp_transitions: bool = True,
    ) -> None:
        self._code_map = dict(code_map)
        self._record_single = record_single_qmp_transitions
        self.input_state_follower = self
        self.held_keys: set[str] = set()
        self.states: dict[str, bool] = {qcode: False for qcode in code_map.values()}
        self.waits: list[tuple[int, bool, bool]] = []
        self.transition_waits: list[tuple[int, bool, int, bool]] = []
        self.transitions: list[tuple[str, bool]] = []
        self.batches: list[list[tuple[str, bool]]] = []

    def _apply_command(
        self, execute: str, arguments: dict[str, object], *, record_transitions: bool
    ) -> dict[str, object]:
        if execute != "input-send-event":
            raise AssertionError(execute)
        batch: list[tuple[str, bool]] = []
        for event in arguments["events"]:
            qcode = event["data"]["key"]["data"]
            held = event["data"]["down"]
            self.states[qcode] = held
            batch.append((qcode, held))
            if record_transitions:
                self.transitions.append((qcode, held))
        self.batches.append(batch)
        return {"return": {}}

    def qmp(self, execute: str, arguments: dict[str, object]) -> dict[str, object]:
        return self._apply_command(
            execute, arguments, record_transitions=self._record_single
        )

    def qmp_many(
        self,
        commands: list[tuple[str, dict[str, object]]],
        **_kwargs,
    ) -> list[dict[str, object]]:
        return [
            self._apply_command(execute, arguments, record_transitions=True)
            for execute, arguments in commands
        ]

    def wait_for_input_state(
        self, code: int, held: bool, _seconds: float
    ) -> tuple[bool, bool]:
        qcode = self._code_map[code]
        current = self.states[qcode]
        self.waits.append((code, held, current))
        return True, current == held

    def transition_cursor(self) -> int:
        return len(self.transitions)

    def wait_for_transition(
        self, code: int, held: bool, after: int, _seconds: float
    ) -> tuple[bool, int | None]:
        qcode = self._code_map[code]
        self.transition_waits.append((code, held, after, self.states[qcode]))
        for sequence, transition in enumerate(self.transitions, 1):
            if sequence > after and transition == (qcode, held):
                return True, sequence
        return True, None


def mock_key_guest(follower: object) -> mock.Mock:
    guest = mock.Mock()
    guest.input_state_follower = follower
    guest.held_keys = set()
    guest.qmp.return_value = {"return": {}}
    guest.qmp_many.return_value = [{"return": {}}, {"return": {}}]
    guest.wait_for_input_state.return_value = (True, True)
    return guest


def relative_qmp_command(
    dx: int | None = None, dy: int | None = None
) -> tuple[str, dict[str, object]]:
    events: list[dict[str, object]] = []
    if dx is not None:
        events.append({"type": "rel", "data": {"axis": "x", "value": dx}})
    if dy is not None:
        events.append({"type": "rel", "data": {"axis": "y", "value": dy}})
    return ("input-send-event", {"events": events})


class FakeInputTransport(ChannelWaits):
    CHANNELS = "input channels"

    def __init__(self) -> None:
        self.condition = threading.Condition()
        self.processes: list[FollowerProcess] = []
        self.states = {0x110: False, 0x112: False}
        self.relative = {code: (0, 0) for code in ACKNOWLEDGED_RELATIVE_CODES}

    @staticmethod
    def _emit(process: FollowerProcess, payload: dict[str, object]) -> None:
        process.stdout.lines.put(json.dumps(payload) + "\n")

    def open_channel(self, _command: str, **_kwargs) -> FollowerProcess:
        process = FollowerProcess()
        with self.condition:
            self.processes.append(process)
            allocation = shlex.split(_command)[-1]
            self._emit(process, {"observer_ready": {
                "allocation": allocation, "pid": 100 + len(self.processes), "start_ticks": len(self.processes),
                "devices": [{"ordinal": 1, "kernel_device": 1, "kernel_input_id": 2, "device_class": "virtio_relative"}],
            }})
            for code, held in self.states.items():
                self._emit(process, {"code": code, "available": True, "held": held, "transitioned": False})
            self._emit(process, {"relative": {"available": True, "dx": 0, "dy": 0}})
            for code in self.relative:
                self._emit(process, {"code": code, "available": True, "sequence": 0, "value": 0})
                self.relative[code] = (0, 0)
            self.condition.notify_all()
        return process

    def set_state(self, code: int, held: bool) -> None:
        with self.condition:
            self.states[code] = held
            self._emit(self.processes[-1], {"code": code, "available": True, "held": held, "transitioned": True})

    def move_relative(self, delta_x: int, delta_y: int) -> None:
        with self.condition:
            self._emit(self.processes[-1], {"relative": {"available": True, "dx": delta_x, "dy": delta_y}})

    def relative_event(self, code: int, value: int) -> None:
        with self.condition:
            sequence = self.relative[code][0] + 1
            self.relative[code] = (sequence, value)
            self._emit(self.processes[-1], {"code": code, "available": True, "sequence": sequence, "value": value})

class FakeJsonStateTransport(ChannelWaits):
    CHANNELS = "JSON-state channels"

    def __init__(self) -> None:
        self.condition = threading.Condition()
        self.processes: list[FollowerProcess] = []
        self.states: dict[str, dict[str, object]] = {}

    def open_channel(self, _command: str, **_kwargs) -> FollowerProcess:
        process = FollowerProcess()
        with self.condition:
            self.processes.append(process)
            for name, state in self.states.items():
                process.stdout.lines.put(
                    json.dumps({"name": name, "state": state}) + "\n"
                )
            process.stdout.lines.put('{"ready":true}\n')
            self.condition.notify_all()
        return process

    def publish(self, name: str, state: dict[str, object]) -> None:
        with self.condition:
            self.states[name] = state
            self.processes[-1].stdout.lines.put(
                json.dumps({"name": name, "state": state}) + "\n"
            )


class VmTransportTests(unittest.TestCase):
    def setUp(self) -> None:
        # Pin dilation to 1 so assertions test exact transport-reported budgets regardless of host
        # load; scripts/host_pressure.py owns stretching and tests/vm/test_host_pressure.py tests
        # it.
        pin = mock.patch.dict(
            os.environ, {host_pressure.PINNED_DILATION_VARIABLE: "1"}
        )
        pin.start()
        self.addCleanup(pin.stop)
        host_pressure.reset_cache()
        self.addCleanup(host_pressure.reset_cache)

    @staticmethod
    def make_ssh(
        root: Path = Path("/"),
        *,
        port: int = 22022,
        known_hosts: str = "known-hosts",
        control: str = "control",
        log: str = "ssh.log",
        metrics: TransportMetrics | None = None,
        **kwargs,
    ) -> tuple[MultiplexedSsh, TransportMetrics]:
        metrics = metrics if metrics is not None else TransportMetrics()
        transport = MultiplexedSsh(
            root / "key",
            port,
            root / known_hosts,
            root / control,
            root / log,
            metrics,
            **kwargs,
        )
        return transport, metrics

    @contextmanager
    def started_journal_follower(
        self,
        transport_factory=FakeJournalTransport,
        *,
        timing_enabled: bool = False,
    ):
        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = transport_factory(metrics)
            follower = JournalFollower(
                transport,
                metrics,
                Path(directory) / "journal-errors.log",
                timing_enabled=timing_enabled,
            )
            follower.start()
            try:
                yield follower, transport, metrics
            finally:
                follower.close()

    def test_fake_transports_wait_for_their_channels_however_real_time_runs(self) -> None:
        """Advances the fake clock by 1 hour per read to prove fake-transport channel opening
        depends on reader events alone rather than a 2s real-time cap.
        """

        # The real clock, bound before the module's name is replaced below.
        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic() -> float:
                return clock.monotonic() + 3600 * next(readings)

        for scenario in (self.test_journal_wait_is_notified_and_reconnects_after_its_exact_cursor,
                         self.test_journal_wait_takes_in_a_record_the_stream_passed_over,
                         self.test_input_state_waits_on_one_event_channel_and_recovers_current_state,
                         self.test_json_states_share_one_event_channel_and_resume_with_latest_values):
            with self.subTest(scenario.__name__), mock.patch.object(sys.modules[__name__], "time", Clock()):
                scenario()

    def test_a_reader_that_stops_without_opening_its_channel_ends_the_wait_in_words(self) -> None:
        """Waiting for a channel needs no clock to end: the reader that would
        open it stopping is the event that ends the wait, at once and by name."""

        class Stopped:
            _thread = threading.Thread(target=lambda: None)

        Stopped._thread.start()
        Stopped._thread.join()
        for transport, channels in ((FakeJournalTransport(TransportMetrics()), "journal channels"),
                                    (FakeInputTransport(), "input channels"),
                                    (FakeJsonStateTransport(), "JSON-state channels")):
            with self.subTest(channels), self.assertRaisesRegex(
                    AssertionError, f"the reader stopped with 0 {channels} open"):
                transport.wait_for_processes(1, Stopped())

    def test_input_observer_watches_every_acknowledged_pointer_button(self) -> None:
        compile(GUEST_INPUT_STATE_OBSERVER, "guest-input-state-observer", "exec")
        self.assertTrue(
            {0x110, 0x111, 0x112}.issubset(ACKNOWLEDGED_INPUT_CODES)
        )
        self.assertIn(
            "device.info.bustype == ecodes.BUS_VIRTUAL",
            GUEST_INPUT_STATE_OBSERVER,
        )
        self.assertEqual(ACKNOWLEDGED_RELATIVE_CODES, (6, 8))
        self.assertEqual(ACKNOWLEDGED_QCODE_TO_EVDEV["f12"], 88)

    def test_ssh_master_owns_one_connection_and_closes_it(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            process = FakeProcess()
            popen = mock.Mock(return_value=process)

            def run(command, **_kwargs):
                if "check" in command:
                    return ssh_result(args=command)
                if "exit" in command:
                    process.returncode = 0
                    return ssh_result(args=command)
                return ssh_result("answer", args=command)

            transport, metrics = self.make_ssh(
                Path(directory), popen=popen, runner=run, pass_fds=(91,)
            )
            transport.start()
            completed = transport.command("printf answer")
            transport.close()

        self.assertEqual(completed.stdout, "answer")
        self.assertEqual(metrics.ssh_master_connections, 1)
        self.assertEqual(metrics.ssh_command_channels, 1)
        self.assertEqual(popen.call_count, 1)
        self.assertEqual(popen.call_args.kwargs["pass_fds"], (91,))
        self.assertEqual(process.returncode, 0)

    def test_ssh_master_is_reestablished_after_the_guest_ends_its_session(self) -> None:
        for disconnect_at in ("stop command", "master close"):
            with self.subTest(disconnect_at=disconnect_at), tempfile.TemporaryDirectory() as directory:
                first = FakeProcess()
                second = FakeProcess()
                opened = []
                commands = []

                def spawn(*_args, **_kwargs):
                    process = (first, second)[len(opened)]
                    opened.append(process)
                    return process

                popen = mock.Mock(side_effect=spawn)

                def run(command, **_kwargs):
                    if "check" in command:
                        return ssh_result(args=command)
                    if "exit" in command:
                        # The control socket names the opened master. A guest
                        # exit between poll() and this request must never close
                        # the fixture's not-yet-opened replacement instead.
                        if opened[-1] is first:
                            first.returncode = 255
                        process = opened[-1]
                        if process.returncode is None:
                            process.returncode = 0
                        return ssh_result(args=command)
                    commands.append(command[-1])
                    if command[-1] == "stop session" and disconnect_at == "stop command":
                        first.returncode = 255
                    return ssh_result("after-stop", args=command)

                transport, metrics = self.make_ssh(
                    Path(directory), popen=popen, runner=run
                )
                self.addCleanup(transport.close)
                # These are ordered lifecycle cases, not deadline tests. Drive
                # both disconnect boundaries without thread scheduling or a
                # loaded host consuming the fake connection's half-second cap.
                with mock.patch("vm_transport.time.monotonic", return_value=0.0):
                    transport.start()
                    stopped = transport.command_ending_remote_session(
                        "stop session",
                        reconnect_timeout=0.5,
                    )
                    completed = transport.command("printf after-stop")
                    transport.close()

                self.assertEqual(stopped.stdout, "after-stop")
                self.assertEqual(completed.stdout, "after-stop")
                self.assertEqual(commands, ["stop session", "true", "printf after-stop"])
                self.assertEqual(popen.call_count, 2)
                self.assertEqual(metrics.ssh_master_connections, 2)
                self.assertEqual(metrics.ssh_master_reconnections, 1)
                self.assertEqual(metrics.ssh_command_channels, 3)
                # The old master is retired with the guest's own status and the
                # replacement is closed normally, so a reconnect never leaves the
                # fake queue's next process standing in for the one that ended.
                self.assertEqual(first.returncode, 255)
                self.assertEqual(second.returncode, 0)

    def test_a_guest_that_stopped_answering_names_what_the_host_had_left(self) -> None:
        # A full host disk stops guests with bare "exited with status 255" and failing post-mortems,
        # so the error must report host disk state.
        with tempfile.TemporaryDirectory() as directory:
            process = FakeProcess()
            process.returncode = 255
            transport, _ = self.make_ssh(
                Path(directory),
                popen=mock.Mock(return_value=process),
                runner=mock.Mock(return_value=ssh_result(returncode=1)),
            )
            self.addCleanup(transport.close)
            with self.assertRaises(RuntimeError) as raised:
                transport.start()
        message = str(raised.exception)
        self.assertIn("exited with status 255", message)
        self.assertIn("GiB free", message)
        self.assertIn("% used", message)

    def test_the_storage_note_says_nothing_about_a_machine_that_will_not_answer(
        self,
    ) -> None:
        self.assertEqual(
            host_storage_note(Path("/no/such/place/on/this/host")), ""
        )

    def test_ssh_master_readiness_timeout_closes_every_lifecycle_resource(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            process = FakeProcess()
            runner = mock.Mock(
                side_effect=subprocess.TimeoutExpired(["ssh", "-O", "check"], 0.5)
            )
            transport, _ = self.make_ssh(
                Path(directory),
                popen=mock.Mock(return_value=process),
                runner=runner,
            )
            with (
                mock.patch.object(time, "monotonic", side_effect=[0.0, 0.0, 1.0]),
                self.assertRaisesRegex(RuntimeError, "not ready within 0.5 seconds"),
            ):
                transport.start(timeout=0.5)

        self.assertIsNone(transport._master)
        self.assertIsNone(transport._log)
        self.assertEqual(process.terminated, 1)

    def test_ssh_retries_a_replacement_killed_before_session_cleanup(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            first = FakeProcess()
            doomed = FakeProcess()
            stable = FakeProcess()
            processes = (first, doomed, stable)
            popen = mock.Mock(side_effect=processes)
            probe_attempts = 0

            def run(command, **_kwargs):
                nonlocal probe_attempts
                if "check" in command:
                    return ssh_result(args=command)
                if "exit" in command:
                    for process in processes[:popen.call_count]:
                        if process.returncode is None:
                            process.returncode = 0
                            break
                    return ssh_result(args=command)
                if command[-1] == "session cleanup complete":
                    probe_attempts += 1
                    if probe_attempts == 1:
                        doomed.returncode = 255
                        return ssh_result("", "connection closed", 255, args=command)
                    return ssh_result("ready", args=command)
                return ssh_result("stopped", args=command)

            transport, metrics = self.make_ssh(Path(directory), popen=popen, runner=run)
            with (
                mock.patch.object(time, "monotonic", return_value=100.0),
                mock.patch.object(time, "sleep") as retry_sleep,
            ):
                try:
                    transport.start()
                    stopped = transport.command_ending_remote_session(
                        "stop session",
                        reconnect_timeout=0.5,
                        reconnect_probe="session cleanup complete",
                    )
                    completed = transport.command("printf after-stop")
                finally:
                    transport.close()

        self.assertEqual(stopped.stdout, "stopped")
        self.assertEqual(completed.stdout, "stopped")
        retry_sleep.assert_called_once_with(0.05)
        self.assertEqual(probe_attempts, 2)
        self.assertEqual(popen.call_count, 3)
        self.assertEqual(metrics.ssh_master_connections, 3)
        self.assertEqual(metrics.ssh_master_reconnections, 2)
        self.assertEqual(metrics.ssh_command_channels, 4)

    def test_ssh_command_preserves_error_attribution_and_timeout(self) -> None:
        failed = ssh_result("partial", "guest detail", 7, args=["ssh"])
        transport, metrics = self.make_ssh(
            known_hosts="known", log="log", runner=mock.Mock(return_value=failed)
        )
        transport._master = FakeProcess()  # The connection lifecycle is tested above.
        with self.assertRaisesRegex(
            RuntimeError, "(?s)exit status 7: failing command.*guest detail"
        ):
            transport.command("failing command")

        transport._runner = mock.Mock(
            side_effect=subprocess.TimeoutExpired(["ssh"], 0.25)
        )
        with self.assertRaisesRegex(
            RuntimeError, "0.25-second deadline: slow command"
        ) as expired:
            transport.command("slow command", timeout=0.25)
        # A wait the operation capped tells this expiry from a broken
        # transport by its type, and a stop grace by its cause.
        self.assertIsInstance(expired.exception, vm_transport.GuestCommandExpired)
        self.assertIsInstance(expired.exception.__cause__, subprocess.TimeoutExpired)
        self.assertEqual(metrics.ssh_command_channels, 2)

    def test_lingering_command_uses_a_distinct_ssh_login_scope(self) -> None:
        completed = ssh_result("31337\n", args=["ssh"])
        runner = mock.Mock(return_value=completed)
        transport, metrics = self.make_ssh(
            known_hosts="known", control="shared-control", log="log", runner=runner
        )

        result = transport.command_in_isolated_login("leave one descendant")

        self.assertIs(result, completed)
        invocation = runner.call_args.args[0]
        self.assertEqual(invocation[1:3], ["-F", "/dev/null"])
        self.assertIn("ControlMaster=no", invocation)
        self.assertIn("ControlPath=none", invocation)
        self.assertNotIn("/shared-control", invocation)
        self.assertEqual(invocation[-1], "leave one descendant")
        self.assertEqual(metrics.ssh_isolated_connections, 1)
        self.assertEqual(metrics.ssh_master_connections, 0)
        self.assertEqual(metrics.ssh_command_channels, 0)

    def test_isolated_channel_preserves_its_streams_and_inherited_descriptors(self):
        process = FakeProcess()
        popen = mock.Mock(return_value=process)
        transport, metrics = self.make_ssh(
            port=1, known_hosts="hosts", control="shared-control", log="log",
            popen=popen, pass_fds=(91,),
        )
        self.assertIs(transport.open_channel('held owner', stdin=73, stdout=74, stderr=75,
                                             isolated_login=True), process)
        invocation = popen.call_args.args[0]
        self.assertIn('ControlPath=none', invocation)
        self.assertIn('ControlMaster=no', invocation)
        self.assertNotIn('/shared-control', invocation)
        self.assertEqual(invocation[-1], 'held owner')
        self.assertEqual(popen.call_args.kwargs, dict(text=True, stdin=73, stdout=74, stderr=75,
                                                    bufsize=1, pass_fds=(91,)))
        self.assertIsNone(transport._master)
        self.assertEqual(metrics.ssh_isolated_connections, 1)
        for invalid in (1, 'true', None):
            with self.subTest(value=invalid), self.assertRaises(ValueError):
                transport.open_channel('held owner', isolated_login=invalid)
        self.assertEqual(popen.call_count, 1)

    def test_session_ending_command_timeout_still_reestablishes_transport(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            first = FakeProcess()
            second = FakeProcess()
            popen = mock.Mock(side_effect=[first, second])

            def run(command, **_kwargs):
                if "check" in command:
                    return ssh_result(args=command)
                if command[-1] == "stop session":
                    first.returncode = 255
                    raise subprocess.TimeoutExpired(command, 0.01)
                if "exit" in command:
                    second.returncode = 0
                return ssh_result("after", args=command)

            transport, metrics = self.make_ssh(Path(directory), popen=popen, runner=run)
            transport.start()
            with self.assertRaisesRegex(RuntimeError, "deadline: stop session"):
                transport.command_ending_remote_session(
                    "stop session",
                    timeout=0.01,
                    reconnect_timeout=0.1,
                )
            completed = transport.command("printf after")
            transport.close()

        self.assertEqual(completed.stdout, "after")
        self.assertEqual(popen.call_count, 2)
        self.assertEqual(metrics.ssh_master_connections, 2)
        self.assertEqual(metrics.ssh_master_reconnections, 1)

    def test_journal_wait_is_notified_and_reconnects_after_its_exact_cursor(self) -> None:
        with self.started_journal_follower() as (follower, transport, metrics):
            self.assertEqual(follower.snapshot(), "initial-event\n")

            first = transport.processes[0]
            first.stdout.feed("first-live-event", "cursor-3")
            journal, observed = follower.wait(
                lambda value: "first-live-event" in value, 1
            )
            self.assertTrue(observed)
            self.assertIn("first-live-event", journal)

            first.finish(255)
            transport.wait_for_processes(2, follower)
            self.assertIn("--after-cursor=cursor-3", transport.commands[1])
            transport.processes[1].stdout.feed("event-during-reconnect", "cursor-4")
            journal, observed = follower.wait(
                lambda value: "event-during-reconnect" in value, 1
            )
            self.assertTrue(observed)
            self.assertEqual(journal.count("initial-event"), 1)
            self.assertEqual(journal.count("event-during-reconnect"), 1)
            _, observed = follower.wait(lambda _value: False, 0)
            self.assertFalse(observed)

        self.assertEqual(metrics.journal_connections, 2)
        self.assertEqual(metrics.journal_reconnections, 1)
        self.assertEqual(metrics.journal_waits, 3)
        self.assertEqual(metrics.journal_wait_matches, 2)
        self.assertEqual(metrics.journal_wait_timeouts, 1)
        self.assertEqual(transport.processes[1].terminated, 1)

    def test_a_follower_keeps_asking_while_the_guest_refuses_its_channel_for_a_while(self) -> None:
        """A refusal costs milliseconds, so how often one comes says nothing
        about how long the guest needs: more refusals than a count once
        allowed still end in a working follower."""

        class RefusingJournalTransport(FakeJournalTransport):
            def __init__(self, metrics: TransportMetrics, refusals: int) -> None:
                super().__init__(metrics)
                self.refusals = refusals

            def open_channel(self, command: str, **kwargs) -> FollowerProcess:
                with self.condition:
                    if self.refusals:
                        self.refusals -= 1
                        raise OSError("session open refused by peer")
                return super().open_channel(command, **kwargs)

        with self.started_journal_follower(
            lambda m: RefusingJournalTransport(m, refusals=6)
        ) as (follower, transport, metrics):
            self.assertEqual(follower.snapshot(), "initial-event\n")

        self.assertEqual(transport.refusals, 0)
        self.assertEqual(metrics.journal_connections, 1)

    def test_every_follower_cancels_each_owned_channel_open_phase(self):
        for kind in (JournalFollower, InputStateFollower, JsonStateObserver):
            for phase in ("lock", "probe", "backoff", "ready", "channel"):
                with self.subTest(follower=kind.__name__, phase=phase), tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    entered = threading.Event()
                    processes = []
                    class Process:
                        def __init__(self, role):
                            self.role = role
                            self.returncode = None
                            self.terminated = 0
                            self.waited = 0
                            self.stdout = None
                        def poll(self):
                            return self.returncode
                        def terminate(self):
                            self.terminated += 1
                            self.returncode = -15
                        def kill(self):
                            self.returncode = -9
                        def wait(self, timeout=None):
                            self.waited += 1
                            if self.returncode is None:
                                raise subprocess.TimeoutExpired(self.role, timeout)
                            return self.returncode
                        def communicate(self, timeout):
                            if phase == "probe":
                                entered.set()
                                follower._cancel.wait()
                                raise subprocess.TimeoutExpired(self.role, timeout)
                            self.returncode = 1 if phase == "backoff" else 0
                            if phase == "ready":
                                follower._cancel.set()
                                entered.set()
                            return "", ""
                    master = Process("master")
                    def popen(command, **_kwargs):
                        if "-M" in command:
                            result = master
                        elif "-O" in command:
                            result = Process("probe")
                        else:
                            result = Process("channel")
                            entered.set()
                            follower._cancel.wait()
                            with follower._condition:
                                follower._condition.wait_for(lambda: follower._closed)
                        processes.append(result)
                        return result
                    runner = mock.Mock()
                    transport = MultiplexedSsh(root / "key", 1, root / "known", root / "control", root / "ssh-log",
                                               TransportMetrics(), popen=popen, runner=runner)
                    args = (transport, transport.metrics, root / "errors")
                    follower = kind(*args, **({"directory": "/run/user/1000", "filename_prefix": "fixture-"}
                                              if kind is JsonStateObserver else {}))
                    lock = threading.RLock()
                    class TimedLock:
                        def acquire(self, *, timeout):
                            entered.set()
                            return lock.acquire(timeout=timeout)
                        def release(self):
                            lock.release()
                    if phase == "lock":
                        lock.acquire()
                        transport._master_lock = TimedLock()
                    if phase in ("lock", "channel"):
                        transport._master = master
                    wait = follower._cancel.wait
                    def backoff(seconds=None):
                        entered.set()
                        return wait(seconds)
                    failures = []
                    def follow():
                        try:
                            follower._follow()
                        except BaseException as error:
                            failures.append(error)
                    follower._thread = threading.Thread(target=follow)
                    try:
                        with mock.patch.object(follower._cancel, "wait", side_effect=backoff) if phase == "backoff" else nullcontext():
                            follower._thread.start()
                            self.assertTrue(entered.wait(timeout=30), "the opener did not reach its controlled phase")
                            follower.close()
                        self.assertFalse(follower._thread.is_alive())
                        self.assertEqual(failures, [])
                        self.assertIsNone(follower._fatal_error)
                        runner.assert_not_called()
                        if phase in ("lock", "ready", "channel"):
                            self.assertIs(transport._master, master)
                            self.assertIsNone(master.poll())
                            self.assertEqual(master.terminated, 0)
                        else:
                            self.assertIsNone(transport._master)
                            self.assertEqual(master.terminated, 1)
                            self.assertGreater(master.waited, 0)
                        if phase == "probe":
                            probe = next(p for p in processes if p.role == "probe")
                            self.assertEqual(probe.terminated, 1)
                            self.assertGreater(probe.waited, 0)
                        if phase == "channel":
                            channel = next(p for p in processes if p.role == "channel")
                            self.assertEqual(channel.terminated, 1)
                            self.assertGreater(channel.waited, 0)
                    finally:
                        follower._cancel.set()
                        if phase == "lock":
                            lock.release()
                        if follower._thread.ident is not None:
                            follower.close()
                            follower._thread.join(timeout=30)
                        if transport._master is master:
                            transport._retire_unready_master(master)

    def test_journal_close_cancels_a_blocked_follower(self) -> None:
        with self.started_journal_follower() as (_follower, transport, _metrics):
            process = transport.processes[0]

        self.assertEqual(process.terminated, 1)

    def test_journal_snapshot_barrier_includes_every_prior_record(self) -> None:
        with self.started_journal_follower() as (follower, transport, metrics):
            transport.processes[0].stdout.feed("just-before-snapshot", "cursor-live")
            snapshot = follower.synchronized_snapshot()

        self.assertIn("just-before-snapshot", snapshot)
        self.assertNotIn("seeddesk_vm_journal_barrier", snapshot)
        self.assertEqual(metrics.journal_barriers, 1)

    def test_a_barrier_crossed_after_a_minute_on_a_loaded_guest_is_taken(self) -> None:
        # The guest's journal delivers the barrier seventy seconds after it was
        # written: slow, not hung. Only that arrival decides; the follower's
        # clock and condition are the test's.
        clock = ManualClock()
        follower = JournalFollower(mock.Mock(), TransportMetrics(), Path("/unused/journal-errors.log"))

        class Delivered:
            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                return False

            def wait(self, seconds):
                if clock.advance(seconds) >= 70.0:
                    follower._pending_barriers.clear()

        follower._condition = Delivered()
        follower._process = mock.Mock(**{"poll.return_value": None})
        follower.reconcile = mock.Mock(return_value=0)
        follower._snapshot_locked = mock.Mock(return_value="journal after the barrier")
        with mock.patch.object(vm_transport.time, "monotonic", clock.monotonic), \
                mock.patch.dict(os.environ, {"SEEDDESK_BUDGET_DILATION": "4"}):
            self.assertEqual(follower.synchronized_snapshot(), "journal after the barrier")
        self.assertGreaterEqual(clock.now, 70.0)

    def test_journal_snapshot_budget_covers_the_loaded_transport_envelope(self) -> None:
        default = JournalFollower.synchronized_snapshot.__defaults__

        self.assertEqual(default, (None, JOURNAL_BARRIER_STALL_SECONDS),
                         "the default budget is JOURNAL_BARRIER_TIMEOUT_SECONDS made generous")
        self.assertGreaterEqual(JOURNAL_BARRIER_TIMEOUT_SECONDS, 60.0)

    def test_journal_snapshot_reopens_a_live_stream_stalled_before_its_barrier(
        self,
    ) -> None:
        """The retry resumes after the exact cursor and drains the held marker."""
        with self.started_journal_follower(StalledJournalTransport) as (follower, transport, metrics):
            first = transport.processes[0]
            snapshot = follower.synchronized_snapshot(
                timeout=0.5, stalled_after=0.01
            )

        self.assertEqual(snapshot, "initial-event\n")
        self.assertEqual(first.terminated, 1)
        self.assertEqual(metrics.journal_connections, 2)
        self.assertEqual(metrics.journal_reconnections, 1)
        self.assertEqual(metrics.journal_barriers, 1)
        self.assertEqual(metrics.journal_snapshots, 1)

    def test_journal_wait_reopens_a_live_stream_stalled_before_its_event(self) -> None:
        """A wait uses a barrier without extending its caller's deadline."""
        with self.started_journal_follower(
            lambda m: StalledJournalTransport(
                m,
                extra_before_marker=(("event-during-stall", "cursor-3"),),
                marker_cursor="cursor-4",
            ),
            timing_enabled=True,
        ) as (follower, transport, metrics):
            first = transport.processes[0]
            prior = follower.snapshot()
            timing = ObservationTiming()
            journal, observed = follower.wait(
                lambda value: "event-during-stall" in value,
                0.5,
                stalled_after=0.01,
                timing=timing,
            )

        self.assertNotIn("event-during-stall", prior)
        self.assertGreater(timing.snapshot_builds, 0)
        self.assertGreater(timing.snapshot_reuses, 0)
        self.assertEqual(timing.recovery_barriers, 1)
        self.assertEqual(timing.stream_restarts, 1)
        self.assertEqual(timing.frontier_sequence, 2)
        self.assertGreater(timing.host_barrier_arrival_ns, 0)
        self.assertGreater(timing.host_match_ns, timing.host_request_ns)
        self.assertEqual(metrics.journal_wait_matches, 1)
        self.assertTrue(observed)
        self.assertIn("event-during-stall", journal)
        self.assertEqual(first.terminated, 1)
        self.assertEqual(metrics.journal_connections, 2)
        self.assertEqual(metrics.journal_reconnections, 1)
        self.assertEqual(metrics.journal_barriers, 1)
        self.assertEqual(metrics.journal_snapshots, 2)

    def test_journal_wait_takes_in_a_record_the_stream_passed_over(self) -> None:
        """`journalctl --follow` never delivers records made readable behind its cursor (mutator
        window-control waited 45s for `session_authentication_prompt` stamped 55 ms after baseline
        while the barrier arrived 10s later).
        """

        class PassingOverJournalTransport(FakeJournalTransport):
            def command(self, command: str, **_kwargs) -> subprocess.CompletedProcess[str]:
                if "--output=json" not in command:
                    return super().command(command)
                with self.condition:
                    self.complete_reads = getattr(self, "complete_reads", 0) + 1
                    barriers = [
                        control.split("-- ", 1)[1].split(";", 1)[0]
                        for control in self.control_commands
                    ]
                # The journal's own order: the late record stands between two
                # records the stream delivered, and the markers stand in it too.
                entries = [
                    ("initial-event", "cursor-1"),
                    (barriers[0], "cursor-2"),
                    ("published-late", "cursor-late"),
                    ("after-it", "cursor-after"),
                    *((barrier, f"cursor-barrier-{index}") for index, barrier in enumerate(barriers[1:])),
                ]
                return subprocess.CompletedProcess([], 0, "".join(
                    json.dumps({"MESSAGE": message, "__CURSOR": cursor}) + "\n"
                    for message, cursor in entries
                ) + "not a journal record\n", "")

        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = PassingOverJournalTransport(metrics)
            follower = JournalFollower(transport, metrics, Path(directory) / "journal-errors.log")
            follower.start()
            transport.processes[-1].stdout.feed("after-it", "cursor-after")
            prior, _ = follower.wait(lambda value: "after-it" in value, 2)
            journal, observed = follower.wait(
                lambda value: "published-late" in value, 2, stalled_after=0.01
            )
            # The stream reaches the same entry after all, as it does for a
            # record that was only in flight when the whole read was taken. The
            # fence reopened the stream, so that is the channel it arrives on.
            transport.wait_for_processes(2, follower)
            transport.processes[-1].stdout.feed("published-late", "cursor-late")
            transport.processes[-1].stdout.feed("newest", "cursor-newest")
            later, reached = follower.wait(lambda value: "newest" in value, 2)
            follower.close()

        self.assertNotIn("published-late", prior)
        self.assertTrue(observed, "the wait never took in the record the stream passed over")
        self.assertEqual(
            journal.splitlines(), ["initial-event", "published-late", "after-it"],
            "a skipped record stands where the journal has it, and no marker is a record",
        )
        self.assertTrue(reached)
        self.assertEqual(later.splitlines(), ["initial-event", "published-late", "after-it", "newest"])
        self.assertEqual(metrics.journal_reconciled_records, 1)
        self.assertEqual(metrics.journal_records, 4)
        self.assertGreaterEqual(metrics.journal_reconciliations, 1)
        self.assertEqual(metrics.journal_reconciliation_failures, 0)
        self.assertEqual(metrics.journal_wait_matches, 3)

    def test_reconciliation_requires_a_retained_payload_or_empty_history_stream_anchor(self):
        for payload, anchored in ((True, False), (True, True), (False, True), (False, False)):
            with self.subTest(payload=payload, anchored=anchored), tempfile.TemporaryDirectory() as directory:
                metrics = TransportMetrics()
                transport = mock.Mock()
                follower = JournalFollower(transport, metrics, Path(directory) / "journal")
                follower._accept_line(json.dumps({"MESSAGE": follower.marker, "__CURSOR": "ready"}))
                if payload:
                    follower._accept_line(json.dumps({"MESSAGE": "A", "__CURSOR": "A"}))
                marker = "pending-barrier"
                follower._internal_markers.add(marker)
                follower._pending_barriers.add(marker)
                entries = []
                if anchored:
                    entries.append(("A" if payload else follower.marker, "A" if payload else "ready"))
                entries.extend((("B", "B"), (marker, "barrier"), ("C", "C")))
                transport.command.return_value = subprocess.CompletedProcess([], 0, "".join(
                    json.dumps({"MESSAGE": message, "__CURSOR": cursor}) + "\n" for message, cursor in entries), "")
                before = (list(follower._records), set(follower._known_cursors), set(follower._pending_barriers))
                self.assertEqual(follower.reconcile(1), 2 if anchored else 0)
                if anchored:
                    self.assertEqual(follower.snapshot().splitlines(), (["A"] if payload else []) + ["B", "C"])
                    self.assertEqual(metrics.journal_reconciled_barriers, 1)
                    self.assertEqual(metrics.journal_reconciliation_failures, 0)
                else:
                    self.assertEqual((follower._records, follower._known_cursors, follower._pending_barriers), before)
                    self.assertEqual(metrics.journal_reconciliation_failures, 1)
                    self.assertEqual(metrics.journal_reconciled_barriers, 0)
        # Even an empty history needs an actual stream cursor, not just a read.
        with tempfile.TemporaryDirectory() as directory:
            follower = JournalFollower(transport, TransportMetrics(), Path(directory) / "journal")
            self.assertEqual(follower.reconcile(1), 0)
            self.assertEqual(follower.snapshot(), "")
            self.assertEqual(follower.metrics.journal_reconciliation_failures, 1)

    def test_relative_totals_are_fenced_during_a_gap_and_after_replacement(self):
        with tempfile.TemporaryDirectory() as directory:
            follower = InputStateFollower(None, TransportMetrics(), Path(directory) / "input")
            process = mock.Mock()
            process.poll.return_value = None
            follower._process = process
            follower._relative_available = True
            ready = {"allocation": follower._identity_allocation, "pid": 10, "start_ticks": 20,
                     "devices": [{"ordinal": 1, "kernel_device": 1, "kernel_input_id": 2,
                                  "device_class": "virtio_relative"}]}
            follower._accept_identity_locked(ready)
            identity = follower.relative_identity()
            self.assertEqual(follower.relative_snapshot(identity), (0, 0))
            # A waiter wakes in the actual gap, before any replacement report.
            def retire(_seconds):
                follower._process = None
            with mock.patch.object(follower._condition, "wait", side_effect=retire):
                with self.assertRaisesRegex(RuntimeError, "observer.*replaced"):
                    follower.wait_for_relative_delta(identity, (0, 0), 7, -3, 30)
            with self.assertRaisesRegex(RuntimeError, "observer.*replaced"):
                follower.relative_snapshot(identity)
            follower._edge_epoch += 1
            follower._identity = None
            follower._process = process
            follower._accept_identity_locked(dict(ready, pid=11, start_ticks=21))
            follower._relative_x, follower._relative_y = 7, -3
            for observe in (lambda: follower.relative_snapshot(identity),
                            lambda: follower.wait_for_relative_delta(identity, (0, 0), 7, -3, 0)):
                with self.assertRaisesRegex(RuntimeError, "observer.*replaced"):
                    observe()
            current = follower.relative_identity()
            self.assertNotEqual(current, identity)
            self.assertEqual(follower.wait_for_relative_delta(current, (0, 0), 7, -3, 0), (True, True))

    @contextmanager
    def scripted_skipped_barrier(self, *, present):
        clock = ScriptedClock()

        class Condition:
            def __enter__(self):
                return self

            def __exit__(self, *_args):
                pass

            def notify_all(self):
                pass

            def wait(self, seconds):
                if seconds <= 0:
                    raise AssertionError("the scripted condition needs a positive wait")
                clock.charge("condition wait", seconds)

        class Transport:
            complete_reads = 0
            marker = ""

            def command(self, command, **_kwargs):
                if "--output=json" not in command:
                    self.marker = command.split("-- ", 1)[1].split(";", 1)[0]
                    return subprocess.CompletedProcess([], 0, "", "")
                self.complete_reads += 1
                clock.charge("whole journal read", min(0.05, _kwargs["timeout"]))
                entries = [
                    ("initial-event", "cursor-1"),
                    (follower.marker, "cursor-2"),
                ]
                if present:
                    entries.extend([
                        ("written-before-the-barrier", "cursor-before"),
                        (self.marker, "cursor-barrier"),
                    ])
                entries.append(("delivered-ahead-of-it", "cursor-ahead"))
                return subprocess.CompletedProcess([], 0, "".join(
                    json.dumps({"MESSAGE": message, "__CURSOR": cursor}) + "\n"
                    for message, cursor in entries
                ), "")

        with tempfile.TemporaryDirectory() as directory, clock.drives(vm_transport):
            metrics = TransportMetrics()
            transport = Transport()
            follower = JournalFollower(transport, metrics, Path(directory) / "errors")
            follower._condition = Condition()
            for message, cursor in (
                ("initial-event", "cursor-1"),
                (follower.marker, "cursor-2"),
                ("delivered-ahead-of-it", "cursor-ahead"),
            ):
                follower._accept_line(json.dumps({"MESSAGE": message, "__CURSOR": cursor}))
            baseline = metrics.journal_reconciliations
            yield follower, transport, metrics, clock, baseline

    def test_a_snapshot_barrier_the_stream_passed_over_is_crossed_by_a_whole_read(self) -> None:
        for present in (True, False):
            with self.subTest(present=present), self.scripted_skipped_barrier(present=present) as fixture:
                follower, transport, metrics, clock, baseline = fixture
                if not present:
                    with self.assertRaises(JournalBarrierTimeout):
                        follower.synchronized_snapshot(timeout=5, stalled_after=0.1)
                    self.assertEqual(clock.now, 5)
                    self.assertEqual(metrics.journal_reconciled_barriers, 0)
                    continue
                journal = follower.synchronized_snapshot(timeout=5, stalled_after=0.1)
                self.assertEqual(journal.splitlines(), [
                    "initial-event", "written-before-the-barrier", "delivered-ahead-of-it",
                ])
                self.assertGreater(clock.now, 0)
                self.assertLess(clock.now, 5)
                self.assertEqual(transport.complete_reads, 1)
                self.assertEqual(metrics.journal_reconciliations - baseline, 1)
                self.assertEqual(metrics.journal_reconciled_barriers, 1)
                self.assertEqual(metrics.journal_reconciled_records, 1)
                self.assertEqual(metrics.journal_records, 3)
                self.assertEqual(metrics.journal_snapshots, metrics.journal_barriers)
                self.assertEqual(metrics.journal_reconciliation_failures, 0)

    def test_a_barrier_no_read_holds_still_stands_out_its_deadline(self) -> None:
        # A whole read is evidence only of what it holds. A barrier journald
        # has not made readable at all is lag, and the deadline still decides.
        with self.started_journal_follower(AbsentBarrierJournalTransport) as (follower, _transport, metrics):
            with self.assertRaisesRegex(RuntimeError, "did not cross its snapshot barrier"):
                follower.synchronized_snapshot(timeout=0.3, stalled_after=0.01)
        self.assertGreaterEqual(metrics.journal_reconciliations, 1)
        self.assertEqual(metrics.journal_reconciled_barriers, 0)

    def test_a_wait_whose_recovery_runs_out_is_unanswered_rather_than_a_barrier_failure(self) -> None:
        # vm-desktop-session-chain: journald wrote nothing for 39
        # seconds, the wait's recovery barrier was handed its last five, and
        # the barrier's own error replaced the caller's unanswered result.
        with self.started_journal_follower(AbsentBarrierJournalTransport) as (follower, _transport, metrics):
            journal, observed = follower.wait(lambda value: "never-written" in value, 0.4, stalled_after=0.01)
        self.assertFalse(observed)
        self.assertEqual(journal.splitlines(), ["initial-event"])
        self.assertEqual(metrics.journal_wait_timeouts, 1)
        self.assertGreaterEqual(metrics.journal_reconciliations, 1,
                                "the whole read fell outside the wait that fenced with it")

    def test_a_barrier_a_short_wait_fences_with_is_still_crossed_by_a_whole_read(self) -> None:
        for present in (True, False):
            with self.subTest(present=present), self.scripted_skipped_barrier(present=present) as fixture:
                follower, transport, metrics, clock, baseline = fixture
                journal, observed = follower.wait(
                    lambda value: "written-before-the-barrier" in value, 3, stalled_after=0.1)
                self.assertEqual(observed, present)
                if not present:
                    self.assertEqual(clock.now, 3)
                    self.assertEqual(metrics.journal_reconciled_barriers, 0)
                    self.assertEqual(metrics.journal_wait_timeouts, 1)
                    continue
                self.assertEqual(journal.splitlines(), [
                    "initial-event", "written-before-the-barrier", "delivered-ahead-of-it",
                ])
                self.assertGreater(clock.now, 0)
                self.assertLess(clock.now, 3)
                self.assertEqual(transport.complete_reads, 1)
                self.assertEqual(metrics.journal_reconciliations - baseline, 1)
                self.assertEqual(metrics.journal_reconciled_barriers, 1)
                self.assertEqual(metrics.journal_reconciled_records, 1)
                self.assertEqual(metrics.journal_records, 3)
                self.assertEqual(metrics.journal_reconciliation_failures, 0)

    def test_a_whole_read_that_fails_costs_the_wait_nothing_it_had(self) -> None:
        class UnreadableJournalTransport(FakeJournalTransport):
            def command(self, command: str, **_kwargs) -> subprocess.CompletedProcess[str]:
                if "--output=json" in command:
                    raise subprocess.TimeoutExpired(["journalctl"], 1)
                return super().command(command)

        with self.started_journal_follower(UnreadableJournalTransport) as (follower, transport, metrics):
            journal, observed = follower.wait(
                lambda value: "never-written" in value, 0.3, stalled_after=0.01
            )
            self.assertFalse(observed)
            self.assertEqual(journal.splitlines(), ["initial-event"])
            self.assertEqual(metrics.journal_reconciliation_failures, 1)
            # The stream is still the follower's: a record it delivers is seen.
            transport.processes[-1].stdout.feed("arrives-anyway", "cursor-arrives")
            self.assertTrue(follower.wait(lambda value: "arrives-anyway" in value, 2)[1])
        self.assertEqual(metrics.journal_reconciled_records, 0)

    def test_input_state_waits_on_one_event_channel_and_recovers_current_state(self) -> None:
        compile(GUEST_INPUT_STATE_OBSERVER, "guest-input-state-observer", "exec")
        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = FakeInputTransport()
            follower = InputStateFollower(
                transport,
                metrics,
                Path(directory) / "input-errors.log",
                codes=(0x110, 0x112),
            )
            follower.start()
            identity = follower.relative_identity()
            baseline = follower.relative_snapshot(identity)
            self.assertEqual(baseline, (0, 0))
            transport.move_relative(70, -35)
            assert baseline is not None
            self.assertEqual(
                follower.wait_for_relative_delta(identity, baseline, 70, -35, 1),
                (True, True),
            )
            self.assertEqual(follower.relative_snapshot(identity), (70, -35))
            self.assertEqual(follower.wait(0x112, False, 0), (True, True))
            self.assertEqual(follower.acknowledged_state(0x112), (True, False))
            self.assertIsNone(follower.acknowledged_state(0x111))
            self.assertEqual(follower.relative_cursor(8), (True, 0))
            transport.relative_event(8, -1)
            self.assertEqual(follower.wait_relative(8, 0, 1), (True, True, 1))

            transition_cursor = follower.transition_cursor()
            transport.set_state(0x112, True)
            self.assertEqual(
                follower.wait_for_transition(
                    0x112, True, transition_cursor, 1
                ),
                (True, transition_cursor + 1),
            )
            transport.set_state(0x112, False)
            self.assertEqual(
                follower.wait_for_transition(
                    0x112, False, transition_cursor + 1, 1
                ),
                (True, transition_cursor + 2),
            )
            # The current level is released, but the intervening press remains
            # in the ordered history for a fence whose host reader was delayed.
            self.assertEqual(
                follower.wait_for_transition(0x112, True, transition_cursor, 0),
                (True, transition_cursor + 1),
            )
            self.assertEqual(follower.acknowledged_state(0x112), (True, False))
            transport.processes[0].finish(255)
            transport.wait_for_processes(2, follower)
            # Reopening samples current EVIOCGKEY state before it waits for a
            # later event, so no held transition can disappear in the gap.
            self.assertEqual(follower.wait(0x112, False, 1), (True, True))
            self.assertEqual(follower.relative_cursor(8), (True, 1))
            transport.relative_event(8, 1)
            self.assertEqual(follower.wait_relative(8, 1, 1), (True, True, 2))
            self.assertEqual(follower.wait(0x111, False, 0), (False, False))
            self.assertEqual(follower.wait(0x110, True, 0), (True, False))
            self.assertEqual(
                follower.wait_for_transition(0x111, True, transition_cursor, 0),
                (False, None),
            )
            self.assertEqual(
                follower.wait_for_transition(
                    0x110, True, transition_cursor + 1, 0
                ),
                (True, None),
            )
            follower.close()

            diagnostic = (Path(directory) / "input-errors.log").read_text(
                encoding="utf-8"
            )
            self.assertIn('"transitioned": true', diagnostic)

        self.assertEqual(metrics.input_connections, 2)
        self.assertEqual(metrics.input_reconnections, 1)
        self.assertEqual(metrics.input_state_waits, 6)
        self.assertEqual(metrics.input_state_wait_matches, 4)
        self.assertEqual(metrics.input_state_wait_timeouts, 1)
        self.assertEqual(metrics.input_state_wait_unavailable, 1)
        self.assertEqual(metrics.input_transition_waits, 5)
        self.assertEqual(metrics.input_transition_wait_matches, 3)
        self.assertEqual(metrics.input_transition_wait_timeouts, 1)
        self.assertEqual(metrics.input_transition_wait_unavailable, 1)
        self.assertEqual(metrics.input_relative_waits, 1)
        self.assertEqual(metrics.input_relative_wait_matches, 1)
        self.assertEqual(metrics.input_relative_wait_timeouts, 0)
        self.assertEqual(metrics.input_relative_wait_unavailable, 0)
        self.assertGreaterEqual(metrics.input_relative_notifications, 2)

    def test_input_state_close_cancels_a_blocked_follower(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = FakeInputTransport()
            follower = InputStateFollower(
                transport,
                metrics,
                Path(directory) / "input-errors.log",
                codes=(0x110, 0x112),
            )
            follower.start()
            process = transport.processes[0]
            follower.close()

        self.assertEqual(process.terminated, 1)

    def test_json_states_share_one_event_channel_and_resume_with_latest_values(
        self,
    ) -> None:
        compile(GUEST_JSON_STATE_OBSERVER, "guest-json-state-observer", "exec")
        nonce = "a" * 32
        name = f"seeddesk-portal-vm-{nonce}.json"
        path = f"/run/user/1000/{name}"
        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = FakeJsonStateTransport()
            observer = JsonStateObserver(
                transport,
                metrics,
                Path(directory) / "json-state-errors.log",
                "/run/user/1000",
                "seeddesk-portal-vm-",
            )
            observer.start()
            transport.publish(name, {"phase": "picker", "frames": 0})
            state, reached = observer.wait(
                path, lambda value: value.get("phase") == "picker", 1
            )
            self.assertTrue(reached)
            self.assertEqual(state["frames"], 0)

            # Mutate only the reconnect snapshot (never sent on the old channel) so observing it
            # proves the resumed channel replayed the latest atomic state instead of reusing a
            # cached copy.
            with transport.condition:
                transport.states[name] = {"phase": "approved", "frames": 1}
            transport.processes[0].finish(255)
            transport.wait_for_processes(2, observer)
            state, reached = observer.wait(
                path, lambda value: value.get("phase") == "approved", 1
            )
            self.assertTrue(reached)
            self.assertEqual(state["frames"], 1)
            self.assertEqual(observer.snapshot(path)["phase"], "approved")
            _, reached = observer.wait(
                path, lambda value: value.get("phase") == "finished", 0
            )
            self.assertFalse(reached)
            observer.close()

        self.assertEqual(metrics.json_state_connections, 2)
        self.assertEqual(metrics.json_state_reconnections, 1)
        self.assertGreaterEqual(metrics.json_state_records, 2)
        self.assertEqual(metrics.json_state_waits, 3)
        self.assertEqual(metrics.json_state_wait_matches, 2)
        self.assertEqual(metrics.json_state_wait_timeouts, 1)
        self.assertEqual(metrics.json_state_snapshots, 1)

    def test_acknowledged_key_is_released_before_delayed_transition_waits(self) -> None:
        # Sampling happens only on wait_for_input_state; both packets have already
        # reached QEMU before the first delayed observer wait begins.
        guest = AcknowledgedKeyGuest({4: "3"}, record_single_qmp_transitions=False)
        with mock.patch("vm_test.time.sleep") as sleep:
            vm_test.press_key_after_guest_acknowledges(guest, "3", 4)

        self.assertEqual(guest.waits, [(4, False, False)])
        self.assertEqual(
            guest.transition_waits,
            [(4, True, 0, False), (4, False, 1, False)],
        )
        self.assertEqual(
            guest.batches,
            [[("3", False)], [("3", True)], [("3", False)]],
        )
        self.assertFalse(guest.states["3"])
        self.assertEqual(guest.held_keys, set())
        sleep.assert_not_called()

    def test_acknowledged_chord_preserves_modifier_order(self) -> None:
        guest = AcknowledgedKeyGuest({42: "shift", 102: "home"})
        vm_test.press_key(guest, "shift-home")

        self.assertEqual(
            guest.transitions,
            [
                ("shift", False),
                ("home", False),
                ("shift", True),
                ("home", True),
                ("home", False),
                ("shift", False),
            ],
        )
        self.assertEqual(
            guest.batches,
            [
                [("shift", False), ("home", False)],
                [("shift", True), ("home", True)],
                [("home", False), ("shift", False)],
            ],
        )
        self.assertEqual(guest.held_keys, set())

    def test_acknowledged_chord_accepts_sibling_releases_in_guest_order(self) -> None:
        class Follower:
            def __init__(self) -> None:
                self.waits: list[tuple[int, bool, int]] = []
                # QEMU accepted Home-up then Shift-up in one synchronized
                # phase. Linux exposed Shift-up first; both still followed
                # every press, so this remains one valid chord.
                self.sequences = {
                    (42, True): 11,
                    (102, True): 12,
                    (42, False): 13,
                    (102, False): 14,
                }

            def transition_cursor(self) -> int:
                return 10

            def wait_for_transition(
                self, code: int, held: bool, after: int, _seconds: float
            ) -> tuple[bool, int | None]:
                self.waits.append((code, held, after))
                sequence = self.sequences[(code, held)]
                return True, sequence if sequence > after else None

        follower = Follower()
        guest = mock_key_guest(follower)

        vm_test.press_key(guest, "shift-home")

        self.assertEqual(
            follower.waits,
            [
                (42, True, 10),
                (102, True, 10),
                (102, False, 12),
                (42, False, 12),
            ],
        )
        self.assertEqual(guest.held_keys, set())

    def test_less_key_never_falls_back_to_delayed_sendkey(self) -> None:
        follower = mock.Mock()
        follower.transition_cursor.return_value = 0
        follower.wait_for_transition.side_effect = [
            (True, 1),
            (True, 2),
            (True, 4),
            (True, 3),
        ]
        guest = mock_key_guest(follower)

        vm_test.press_key(guest, "shift-less")

        self.assertEqual(ACKNOWLEDGED_QCODE_TO_EVDEV["less"], 86)
        guest.hmp.assert_not_called()
        guest.qmp_many.assert_called_once()
        self.assertEqual(guest.held_keys, set())

    def test_observed_keyboard_rejects_an_unacknowledged_key(self) -> None:
        guest = mock.Mock()
        guest.input_state_follower = object()
        guest.held_keys = set()

        with self.assertRaisesRegex(RuntimeError, "cannot acknowledge.*mystery"):
            vm_test.press_key(guest, "shift-mystery")

        guest.hmp.assert_not_called()
        guest.qmp.assert_not_called()
        guest.qmp_many.assert_not_called()

    def test_qmp_negotiates_once_and_ignores_interleaved_events(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "qmp.sock"
            received: list[dict[str, object]] = []

            def serve(connection) -> None:
                with connection, connection.makefile("rw", encoding="utf-8") as stream:
                    stream.write(json.dumps({"QMP": {"version": {}}}) + "\n")
                    stream.flush()
                    for _ in range(3):
                        request = json.loads(stream.readline())
                        received.append(request)
                        if request["execute"] == "query-status":
                            stream.write(json.dumps({"event": "STOP"}) + "\n")
                        stream.write(
                            json.dumps({"return": request["execute"], "id": request["id"]})
                            + "\n"
                        )
                        stream.flush()

            with qmp_test_server(path, serve) as server:
                metrics = TransportMetrics()
                session = QmpSession(path, metrics)
                try:
                    first = session.execute("query-status")
                    second = session.execute("human-monitor-command", {"command-line": "info mice"})
                finally:
                    session.close()

        self.assertFalse(server.is_alive())
        self.assertEqual([item["execute"] for item in received], [
            "qmp_capabilities",
            "query-status",
            "human-monitor-command",
        ])
        self.assertEqual(first["return"], "query-status")
        self.assertEqual(second["return"], "human-monitor-command")
        self.assertEqual(metrics.qmp_connections, 1)
        self.assertEqual(metrics.qmp_commands, 2)
        self.assertEqual(metrics.qmp_exchanges, 2)

    def test_qmp_batch_pipelines_commands_and_attributes_reordered_replies(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "qmp.sock"
            received: list[dict[str, object]] = []

            def serve(connection) -> None:
                with connection, connection.makefile("rw", encoding="utf-8") as stream:
                    stream.write(json.dumps({"QMP": {"version": {}}}) + "\n")
                    stream.flush()
                    capability = json.loads(stream.readline())
                    stream.write(
                        json.dumps({"return": {}, "id": capability["id"]}) + "\n"
                    )
                    stream.flush()
                    for _ in range(3):
                        received.append(json.loads(stream.readline()))
                    stream.write(json.dumps({"event": "INPUT_EVENT"}) + "\n")
                    for request in reversed(received):
                        stream.write(
                            json.dumps(
                                {
                                    "return": request["execute"],
                                    "id": request["id"],
                                }
                            )
                            + "\n"
                        )
                    stream.flush()

            with qmp_test_server(path, serve) as server:
                metrics = TransportMetrics()
                session = QmpSession(path, metrics)
                try:
                    responses = session.execute_many(
                        [
                            ("first", None),
                            ("second", {"value": 2}),
                            ("third", None),
                        ]
                    )
                finally:
                    session.close()

        self.assertFalse(server.is_alive())
        self.assertEqual(
            [request["execute"] for request in received],
            ["first", "second", "third"],
        )
        self.assertEqual(
            [response["return"] for response in responses],
            ["first", "second", "third"],
        )
        self.assertEqual(metrics.qmp_connections, 1)
        self.assertEqual(metrics.qmp_commands, 3)
        self.assertEqual(metrics.qmp_exchanges, 1)

    def test_qmp_preconnect_failure_retires_the_accepting_server(self):
        for batch in (False, True):
            with self.subTest(batch=batch), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "qmp.sock"
                failure = OSError(errno.EMFILE, "fixture descriptor exhaustion")
                with self.assertRaises(RuntimeError) as failed:
                    with qmp_test_server(path, lambda connection: self.fail("the client never connects")) as server:
                        session = QmpSession(path, TransportMetrics(),
                                             socket_factory=mock.Mock(side_effect=failure))
                        try:
                            if batch:
                                session.execute_many([("query-status", None)])
                            else:
                                session.execute("query-status")
                        finally:
                            session.close()
                self.assertIs(failed.exception.__cause__, failure)
                self.assertFalse(server.is_alive())

    def test_qmp_timeout_names_the_command_and_discards_the_session(self) -> None:
        # Inject the command read timeout only after successful negotiation.
        # A 30 ms real socket deadline also raced the server thread's greeting
        # under a loaded gate, testing connection failure instead of this case.
        connection = mock.Mock()
        connection.recv.side_effect = [
            (json.dumps({"QMP": {"version": {}}}) + "\n").encode(),
            (json.dumps({"return": {}, "id": 1}) + "\n").encode(),
            TimeoutError("command deadline expired"),
        ]
        socket_factory = mock.Mock(return_value=connection)
        metrics = TransportMetrics()
        session = QmpSession(
            Path("/unused/qmp.sock"), metrics, timeout=0.03,
            socket_factory=socket_factory,
        )
        with self.assertRaisesRegex(
            RuntimeError, "QMP query-status failed: command deadline expired"
        ) as failure:
            session.execute("query-status")

        self.assertIsInstance(failure.exception.__cause__, TimeoutError)
        socket_factory.assert_called_once_with(socket.AF_UNIX, socket.SOCK_STREAM)
        connection.settimeout.assert_called_once_with(0.03)
        self.assertEqual(
            [json.loads(call.args[0]) for call in connection.sendall.call_args_list],
            [
                {"execute": "qmp_capabilities", "id": 1},
                {"execute": "query-status", "id": 2},
            ],
        )
        connection.makefile.assert_not_called()
        connection.close.assert_called_once_with()
        self.assertIsNone(session._connection)
        self.assertEqual(session._incoming, b"")
        self.assertEqual(metrics.qmp_connections, 1)
        self.assertEqual(metrics.qmp_commands, 1)

    def test_qmp_connection_failure_is_attributed_to_the_requested_command(self) -> None:
        metrics = TransportMetrics()
        session = QmpSession(
            Path("/missing/qmp.sock"),
            metrics,
            socket_factory=mock.Mock(side_effect=OSError("socket unavailable")),
        )

        with self.assertRaisesRegex(
            RuntimeError, "QMP query-status failed: socket unavailable"
        ):
            session.execute("query-status")

        self.assertIsNone(session._connection)
        self.assertEqual(metrics.qmp_connections, 0)
        self.assertEqual(metrics.qmp_commands, 1)

    def test_fenced_pointer_correction_keeps_one_pixel_physical_packets(self) -> None:
        guest = mock.Mock()
        guest.qmp.return_value = {"return": {}}
        sleep = mock.Mock()
        vm_test.move_mouse_relative(
            guest,
            3,
            -2,
            maximum_step=1,
            packet_gap=0.005,
            settle=0,
            clock=vm_test.Clock(lambda: 0.0, sleep),
        )

        expected = [
            relative_qmp_command(1, -1),
            relative_qmp_command(1, -1),
            relative_qmp_command(1),
        ]
        self.assertEqual(guest.qmp.call_args_list, [mock.call(*cmd) for cmd in expected])
        self.assertEqual(sleep.call_args_list, [mock.call(0.005)] * 3)

    def test_real_guest_pointer_correction_pipelines_distinct_packets(self) -> None:
        class BatchedGuest:
            def __init__(self) -> None:
                self.batches: list[tuple[list[tuple[str, dict[str, object] | None]], float]] = []

            def qmp_many(
                self,
                commands: list[tuple[str, dict[str, object] | None]],
                *,
                _packet_gap: float = 0.0,
            ) -> list[dict[str, object]]:
                self.batches.append((commands, _packet_gap))
                return [{"return": {}} for _ in commands]

        guest = BatchedGuest()
        vm_test.move_mouse_relative(
            guest,
            3,
            -2,
            maximum_step=1,
            packet_gap=0.005,
            settle=0,
        )

        self.assertEqual(
            guest.batches,
            [
                (
                    [
                        relative_qmp_command(1, -1),
                        relative_qmp_command(1, -1),
                        relative_qmp_command(1),
                    ],
                    0.005,
                )
            ],
        )

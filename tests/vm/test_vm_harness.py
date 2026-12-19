import argparse
import ast
import contextlib
import copy
from dataclasses import replace
import errno
import functools
import inspect
import itertools
import json
import os
from pathlib import Path
import re
import seeddesk_locations as locations
import select
import shlex
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest import mock

import fake_provider_timing
import scripted_guest
import directory_watch
import vm_test
from host_pressure import dilated  # noqa: E402  (vm_test puts scripts/ on the path)
import host_pressure  # noqa: E402
from process_scope import pin_process  # noqa: E402
from vm_acceptance.guest import QEMU_EXIT_SECONDS
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
from vm_acceptance import ubuntu_guest
from vm_acceptance.guest_facts import GuestHostKey
from vm_acceptance import appearance_fixture_backend
from vm_acceptance import capture_portals
from vm_acceptance import causal_wait
from vm_acceptance import core
from vm_acceptance import desktop_process
from vm_acceptance import failure_artifacts
from vm_acceptance import focused_desktop_experiments
from vm_acceptance import full_shell_input_source
from idle_guest import idle_guest
from vm_acceptance import guest as guest_lifecycle
from vm_acceptance import interactive
from vm_acceptance import interactive_exchange
from vm_acceptance import journal as journal_observation
from vm_acceptance import keyboard
from vm_acceptance import launch as launch_module
from vm_acceptance import mutator_chat
from vm_acceptance import mutator_pointer
from vm_acceptance import network_attribution
from vm_acceptance import package_store
from vm_acceptance import pointer
from vm_acceptance.configuration import Clock
from vm_acceptance import configuration
from vm_acceptance.observation_epoch import ObservationEpoch
from vm_acceptance.operation import Deadline, ObservationAuthority, operation_scope
from vm_acceptance import portals
from vm_acceptance import provisioning
from vm_acceptance import screenshots
from vm_acceptance import shell_session
from vm_acceptance import terminal
from vm_acceptance import visual
from vm_acceptance import visual_constants
from vm_acceptance import vm_config
from vm_acceptance import xwayland
import atomic_file
import private_directories
from provisioning_shell_fixture import install_service_mask_stub

MUTATOR_PREAMBLE = "SeedDesk Mutator acceptance contract v1"
def setUpModule():
    from guest_recipe_fixture import use_noble_recipe
    use_noble_recipe()


#: The guests' host key pair as a test's seed carries it; no real guest boots with it.
TEST_GUEST_HOST_KEY = GuestHostKey(
    private="not a real host key\nfixture\nend of fixture\n",
    public="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGuestHostFixture",
)


class QmpBatchMixin:

    def qmp_many(
        self,
        commands: list[tuple[str, dict | None]],
        *,
        _packet_gap: float = 0.0,
        **_kwargs: object,
    ) -> list[dict]:
        return [self.qmp(execute, arguments) for execute, arguments in commands]


CLAUDE_SESSION = "01234567-89ab-cdef-0123-456789abcdef"


def ready_observation_epoch():
    epoch = ObservationEpoch(ObservationAuthority())
    epoch.publish()
    return epoch


def key_transitions(qmp: mock.Mock) -> list[tuple[str, bool]]:
    transitions = []
    for call in qmp.call_args_list:
        execute, arguments = call.args
        assert execute == "input-send-event", execute
        for event in arguments["events"]:
            assert event["type"] == "key", event
            transitions.append((event["data"]["key"]["data"], event["data"]["down"]))
    return transitions


class EmulatedKeyboard(QmpBatchMixin):
    """Models QEMU's key delivery divergence: monitor sendkey queues press/hold/release drained
    asynchronously on a timer, while input-send-event jumps ahead immediately. Driven by a
    caller-advanced clock instead of sleeping.
    """

    def __init__(self) -> None:
        self.work = Path("/tmp/test-seeddesk-vm-work")
        self.now = 0.0
        self.queue: list[tuple[str, object]] = []
        self.ready_at = 0.0
        self.held: set[str] = set()
        self.held_keys: set[str] = set()
        # Every key the guest was handed, and what was down while it was.
        self.seen: list[tuple[str, bool, frozenset[str]]] = []

    def _deliver(self, key: str, down: bool) -> None:
        if down:
            self.held.add(key)
        else:
            self.held.discard(key)
        self.seen.append((key, down, frozenset(self.held)))

    def _fire(self) -> None:
        self.queue.pop(0)
        while self.queue:
            kind, payload = self.queue[0]
            if kind == "delay":
                self.ready_at = self.now + float(payload)
                return
            self.queue.pop(0)
            key, down = payload
            self._deliver(key, down)

    def _enqueue_key(self, key: str, down: bool) -> None:
        if self.queue:
            self.queue.append(("key", (key, down)))
        else:
            self._deliver(key, down)

    def _enqueue_delay(self, seconds: float) -> None:
        arm = not self.queue
        self.queue.append(("delay", seconds))
        if arm:
            self.ready_at = self.now + seconds

    def sleep(self, seconds: float) -> None:
        target = self.now + seconds
        while self.queue and self.ready_at <= target:
            self.now = self.ready_at
            self._fire()
        self.now = target

    def hmp(self, command: str) -> None:
        name, keys, hold = command.split()
        assert name == "sendkey", command
        seconds = int(hold) / 1000
        for down in (True, False):
            for key in keys.split("-"):
                self._enqueue_key(key, down)
                self._enqueue_delay(seconds)

    def qmp(self, execute: str, arguments: dict) -> dict:
        assert execute == "input-send-event", execute
        for event in arguments["events"]:
            data = event["data"]
            self._deliver(data["key"]["data"], data["down"])
        return {"return": {}}


class VirtualClock:

    def __init__(self) -> None:
        self.now = 0.0
        self.pauses: list[float] = []

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        if seconds < 0:
            raise AssertionError(f"the harness tried to wait {seconds} seconds")
        self.pauses.append(seconds)
        self.now += seconds

    def timing(self) -> vm_test.Clock:
        return vm_test.Clock(self.monotonic, self.sleep)

    @contextlib.contextmanager
    def patch_time(self, *modules: object):
        with contextlib.ExitStack() as stack:
            for module in modules:
                stack.enter_context(
                    mock.patch.object(module.time, "monotonic", side_effect=self.monotonic)
                )
                stack.enter_context(
                    mock.patch.object(module.time, "sleep", side_effect=self.sleep)
                )
            yield self


def completed(
    stdout: str = "",
    stderr: str = "",
    returncode: int = 0,
    args: list[str] | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args or [], returncode, stdout=stdout, stderr=stderr)


def write_ppm(path: Path, width: int, height: int, pixels: bytes | bytearray) -> Path:
    atomic_file.write_bytes(path, f"P6\n{width} {height}\n255\n".encode("ascii") + pixels)
    return path


class PpmCanvas:

    def __init__(
        self,
        width: int,
        height: int,
        background: tuple[int, int, int] = (10, 10, 10),
    ) -> None:
        self.width = width
        self.height = height
        self.data = bytearray(bytes(background) * (width * height))

    def set_pixel(self, x: int, y: int, color: tuple[int, int, int]) -> "PpmCanvas":
        if not (0 <= x < self.width and 0 <= y < self.height):
            raise IndexError((x, y))
        offset = (y * self.width + x) * 3
        self.data[offset : offset + 3] = bytes(color)
        return self

    def fill_rect(
        self,
        left: int,
        top: int,
        right: int,
        bottom: int,
        color: tuple[int, int, int],
    ) -> "PpmCanvas":
        if left >= right or top >= bottom:
            return self
        row_bytes = bytes(color) * (right - left)
        for y in range(top, bottom):
            start = (y * self.width + left) * 3
            self.data[start : start + len(row_bytes)] = row_bytes
        return self

    def fill_box(
        self,
        left: int,
        top: int,
        right: int,
        bottom: int,
        color: tuple[int, int, int],
    ) -> "PpmCanvas":
        return self.fill_rect(left, top, right + 1, bottom + 1, color)

    def paint_cursor(
        self,
        hotspot: tuple[int, int],
        fill: tuple[int, int, int] = vm_test.CURSOR_FILL_COLOR,
        outline: tuple[int, int, int] = vm_test.CURSOR_OUTLINE_COLOR,
        base: int = vm_test.CURSOR_BOTTOM_ROW,
    ) -> "PpmCanvas":
        """Draws only the cursor's fully covered pixels as scanned out, omitting anti-aliased edges
        whose blended colors vary with the background. base sets the bottom row of the widening
        wedge.
        """
        x, y = hotspot
        for row in range(vm_test.CURSOR_TOP_ROW, base + 1):
            self.set_pixel(x - 1, y + row, outline)
            self.set_pixel(x + row + 1, y + row, outline)
            self.fill_rect(x, y + row, x + row, y + row + 1, fill)
        return self

    def write(self, path: Path) -> Path:
        return write_ppm(path, self.width, self.height, self.data)


def journal_line(
    event: str,
    *,
    prefix: str = "",
    timestamp: str | None = None,
    level: str | None = None,
    target: str | None = None,
    span: dict[str, object] | None = None,
    spans: list[dict[str, object]] | None = None,
    compact: bool = True,
    **fields: object,
) -> str:
    record = {
        k: v
        for k, v in (
            ("timestamp", timestamp),
            ("level", level),
            ("fields", {"event": event, **fields}),
            ("target", target),
            ("span", span),
            ("spans", spans),
        )
        if v is not None
    }
    return prefix + json.dumps(record, separators=(",", ":") if compact else (", ", ": "))


def mapped_window_event(
    application_id: str, x: int, y: int, *, width: int = 980, height: int = 720,
    window: int | None = None, timestamp: str | None = None, level: str | None = None,
) -> str:
    extra = {} if window is None else {"window": window}
    return journal_line(
        "application_mapped", timestamp=timestamp, level=level,
        application_id=application_id, **extra, x=x, y=y, width=width, height=height,
    )


def unmapped_window_event(
    application_id: str, *, window: int | None = None, windows: int | None = None,
    timestamp: str | None = None, level: str | None = None,
) -> str:
    extra = {k: v for k, v in (("window", window), ("windows", windows)) if v is not None}
    return journal_line(
        "application_unmapped", timestamp=timestamp, level=level,
        application_id=application_id, **extra,
    )


def ssh_guest(
    ssh: object = None,
    *,
    stdout: str = "",
    stderr: str = "",
    returncode: int = 0,
    work: Path | None = None,
    **attrs: object,
) -> types.SimpleNamespace:
    ssh_fn: object = (
        mock.Mock(return_value=completed(stdout=stdout, stderr=stderr, returncode=returncode))
        if ssh is None
        else ssh
    )
    fields: dict[str, object] = {"ssh": ssh_fn, **attrs}
    if work is not None:
        fields["work"] = work
    return types.SimpleNamespace(**fields)


def perf_sample(**overrides: object) -> vm_test.ExpandedTranscriptPerformanceSample:
    fields: dict[str, object] = {
        "movements": 144,
        "seconds": 2.5,
        "event": 80,
        "layout": 0,
        "paint": 75,
        "present": 74,
        "paint_mean_ms": 3.5,
        "refresh_period_ms": 13.334,
        "page_flips": 74,
    }
    fields.update(overrides)
    return vm_test.ExpandedTranscriptPerformanceSample(**fields)


def assert_relative_motion(execute: str, arguments: dict | None) -> dict[str, int]:
    if (
        execute != "input-send-event"
        or not arguments
        or "device" in arguments
        or not arguments.get("events")
        or any(event.get("type") != "rel" for event in arguments["events"])
    ):
        raise AssertionError((execute, arguments))
    return {
        event["data"]["axis"]: int(event["data"]["value"])
        for event in arguments["events"]
    }


class RelativeObserverGuest:

    def __init__(self, follower: object | None = None) -> None:
        self.relative_pointer_expected = (0, 0)
        self.relative_pointer_identity = object()
        self.acknowledged = (0, 0)
        self.input_state_follower = self if follower is None else follower
        self.sent: list[tuple[list[tuple[int, int]], float]] = []

    def relative_snapshot(self, _identity: object) -> tuple[int, int]:
        return self.acknowledged

    def qmp(self, execute: str, arguments: dict | None = None) -> dict:
        delta = assert_relative_motion(execute, arguments)
        dx, dy = delta.get("x", 0), delta.get("y", 0)
        self.sent.append(([(dx, dy)], 0.0))
        self.relative_pointer_expected = (
            self.relative_pointer_expected[0] + dx,
            self.relative_pointer_expected[1] + dy,
        )
        return {"return": {}}

    def qmp_many(
        self,
        commands: list[tuple[str, dict | None]],
        *,
        _packet_gap: float = 0.0,
    ) -> list[dict]:
        deltas: list[tuple[int, int]] = []
        for execute, arguments in commands:
            delta = assert_relative_motion(execute, arguments)
            dx, dy = delta.get("x", 0), delta.get("y", 0)
            deltas.append((dx, dy))
            self.relative_pointer_expected = (
                self.relative_pointer_expected[0] + dx,
                self.relative_pointer_expected[1] + dy,
            )
        self.sent.append((deltas, _packet_gap))
        return [{"return": {}} for _ in commands]


@contextlib.contextmanager
def background_cgroup_env(
    environment: dict[str, str],
    control_group: Path | None = None,
    *,
    priority: int = 10,
):
    with contextlib.ExitStack() as stack:
        stack.enter_context(mock.patch.dict(core.os.environ, environment, clear=True))
        patched_priority = stack.enter_context(
            mock.patch.object(core.os, "getpriority", return_value=priority)
        )
        if control_group is not None:
            stack.enter_context(
                mock.patch.object(core, "BACKGROUND_WORK_CONTROL_GROUP", control_group)
            )
        yield patched_priority


def codex_session_messages(
    *extra: dict,
    thread: dict | None = None,
    turns: tuple[tuple[int, str], ...] = (),
) -> list[dict]:
    messages: list[dict] = [
        {"method": "initialize", "id": 1, "params": {}},
        {"method": "initialized", "params": {}},
    ]
    if thread is not None:
        messages.append(thread)
    messages.extend(extra)
    messages.extend(
        {
            "method": "turn/start",
            "id": identifier,
            "params": {"input": [{"type": "text", "text": text}]},
        }
        for identifier, text in turns
    )
    return messages


def codex_thread_start(
    *,
    request_id: int = 2,
    model: str | None = "gpt-5.6-sol",
    preamble: str = MUTATOR_PREAMBLE,
) -> dict:
    params: dict[str, str] = {"developerInstructions": preamble}
    if model is not None:
        params["model"] = model
    return {"method": "thread/start", "id": request_id, "params": params}


def codex_thread_resume(
    thread_id: str,
    *,
    request_id: int = 3,
    model: str = "gpt-5.6-sol",
    preamble: str = MUTATOR_PREAMBLE,
) -> dict:
    return {
        "method": "thread/resume",
        "id": request_id,
        "params": {
            "threadId": thread_id,
            "model": model,
            "developerInstructions": preamble,
        },
    }


def claude_session_messages(*texts: str) -> list[dict]:
    return [
        {
            "type": "control_request",
            "request_id": "initialize",
            "request": {"subtype": "initialize"},
        },
        *(
            {
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": text}],
                },
            }
            for text in texts
        ),
    ]


class RepeatPty:

    def __init__(self, directory):
        import fcntl
        import pty
        import termios
        import uuid
        self.state = Path(directory)
        self.allocation = uuid.uuid4().hex
        atomic_file.write_text(self.state / "reader.py", interactive_exchange.TERMINAL_REPEAT_READER)
        self.master, slave = pty.openpty()
        self.previous = termios.tcgetattr(self.master)
        self.child = None
        self.child_fd = None
        self.output = bytearray()
        self.prompt = self.state / "prompts"
        self.shell = subprocess.Popen(
            ["bash", "--noprofile", "--norc", "--noediting", "-i"],
            stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
            preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0),
            env={**os.environ, "PS1": "", "PROMPT_COMMAND":
                 "printf p >> " + shlex.quote(str(self.prompt))})
        os.close(slave)
        os.set_blocking(self.master, False)
        try:
            self.wait(lambda: self.prompts() == 1)
        except BaseException:
            self.close()
            raise

    def prompts(self):
        return len(self.prompt.read_bytes()) if self.prompt.exists() else 0

    def wait(self, condition):
        """Keeps the PTY drained until condition holds or the shell exits; bash writes the prompt
        counter only after reaping its child. Unbounded by real time so hangs are caught by the
        job's own bound.
        """

        def reached():
            self.drain()
            if condition():
                return True
            if self.shell.poll() is not None:
                raise AssertionError("the shell ended before the owned PTY reached its receipt: "
                                     + self.output[-4096:].decode(errors="replace"))
            return False

        exits = [self.shell.pid] + ([self.child["pid"]] if self.child is not None else [])
        directory_watch.wait_until(reached, seconds=None, what="the owned PTY's receipt", watching=(self.state,),
                                   readable=(self.master,), exits=exits)

    def drain(self):
        """Everything the PTY has written so far, keeping its last 8 KiB."""

        while select.select([self.master], [], [], 0)[0]:
            try:
                chunk = os.read(self.master, 4096)
            except OSError as error:
                if error.errno != 5:  # PTY hangup
                    raise
                return
            if not chunk:
                return
            self.output.extend(chunk)
            del self.output[:-8192]

    def read(self, name):
        return json.loads((self.state / name).read_text())

    def publish(self, name, value):
        pending = self.state / (name + ".new")
        atomic_file.write_text(pending, json.dumps(value))
        pending.replace(self.state / name)

    def launch(self, *, expected=None):
        mode = ""
        if expected is not None:
            atomic_file.write_bytes(self.state / "expected", expected)
            mode = " exact-ascii"
        command = (f"{shlex.quote(sys.executable)} {shlex.quote(str(self.state / 'reader.py'))} "
                   f"{shlex.quote(str(self.state))} {self.allocation}{mode}\n")
        os.write(self.master, command.encode())
        self.wait(lambda: (self.state / "admitted").exists())
        self.child = self.read("admitted")["process"]
        self.child_fd = os.pidfd_open(self.child["pid"])
        return self.read("admitted")

    def control(self, name, **changes):
        value = {"allocation": self.allocation, "process": self.child, "command": name}
        value.update(changes)
        self.publish(name, value)

    def start(self):
        self.control("start")
        self.wait(lambda: (self.state / "ready").exists())

    def repeated(self, byte=b"\x7f"):
        os.write(self.master, byte * 2)
        self.wait(lambda: (self.state / "repeated").exists())

    def launch_repeated(self, byte=b"\x7f"):
        identity = self.launch()
        self.start()
        self.repeated(byte)
        return identity

    def finish_released(self, delimiter=b"\x04", *, success=True):
        self.control("released")
        os.write(self.master, delimiter)
        self.finished(success=success)

    def gone(self):
        try:
            fields = Path(f"/proc/{self.child['pid']}/stat").read_text().rsplit(")", 1)[1].split()
            return int(fields[19]) != self.child["start_ticks"]
        except (FileNotFoundError, ProcessLookupError):
            return True

    def finished(self, *, success):
        import termios
        self.wait(lambda: (self.state / "restored").exists() and self.prompts() == 2)
        self.wait(self.gone)  # Bash reaped the original child, not merely a zombie.
        assert select.select([self.child_fd], [], [], 0)[0], "no child exit receipt"
        assert termios.tcgetattr(self.master) == self.previous, "terminal settings leaked"
        assert (self.state / "completed").exists() is success

    def close(self):
        import signal
        failures = []
        # Own a startup whose publication was delayed or whose reply was lost.
        # This file survives until the original shell has reaped its late child.
        try:
            self.publish("cancelled", {"allocation": self.allocation})
            if self.child is None and (self.state / "admitted").exists():
                identity = self.read("admitted")
                if identity["allocation"] != self.allocation or identity["shell"]["pid"] != self.shell.pid:
                    raise AssertionError("foreign raw reader admission during cleanup")
                self.child = identity["process"]
                try:
                    self.child_fd = pin_process(self.child["pid"])
                except ProcessLookupError:
                    pass
        except BaseException as error:
            failures.append(error)
        if self.child_fd is not None:
            try:
                if not self.gone():
                    signal.pidfd_send_signal(self.child_fd, signal.SIGTERM)
                    self.wait(self.gone)
            except BaseException as error:
                failures.append(error)
            finally:
                os.close(self.child_fd)
        try:
            if self.shell.poll() is None:
                os.write(self.master, b"exit\n")
                self.shell.wait(timeout=10)
        except BaseException as error:
            failures.append(error)
        finally:
            if self.shell.poll() is None:
                os.killpg(self.shell.pid, signal.SIGKILL)
            self.shell.wait(timeout=10)
            os.close(self.master)
        if failures:
            raise ExceptionGroup("PTY fixture retirement failed", failures)


class InstalledTerminalRepeatTests(unittest.TestCase):
    def terminal(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        terminal = RepeatPty(temporary.name)
        self.addCleanup(terminal.close)
        return terminal

    def assert_held(self, terminal):
        import termios
        self.assertFalse(terminal.gone())
        self.assertFalse(select.select([terminal.child_fd], [], [], 0)[0])
        self.assertFalse((terminal.state / "restored").exists())
        self.assertFalse((terminal.state / "completed").exists())
        self.assertEqual(terminal.prompts(), 1)
        self.assertFalse(termios.tcgetattr(terminal.master)[3] & termios.ICANON)

    def test_the_owned_pty_is_waited_for_by_its_events_however_real_time_runs(self):
        """Advances the mocked clock by an hour per read to verify `RepeatPty` completion depends
        only on reader events rather than a 10s wall-clock polling cap.
        """

        # The real clock, bound before the module's name is replaced below.
        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with mock.patch.object(sys.modules[__name__], "time", Clock()):
            self.test_delayed_release_drains_repeats_until_ordered_delimiter_and_later_prompt()

    def test_delayed_release_drains_repeats_until_ordered_delimiter_and_later_prompt(self):
        import termios
        for byte in (b"\x7f", b"\x08"):
            with self.subTest(byte=byte):
                terminal = self.terminal()
                identity = terminal.launch()
                self.assertEqual(identity["shell"]["pid"], terminal.shell.pid)
                self.assertEqual(identity["tty"], identity["shell"]["tty"])
                self.assertEqual(termios.tcgetattr(terminal.master), terminal.previous)
                self.assertFalse((terminal.state / "ready").exists())
                terminal.start()
                terminal.repeated(byte)
                self.assertEqual(terminal.read("repeated")["count"], 2)
                self.assert_held(terminal)
                os.write(terminal.master, byte * 7)
                terminal.control("released")
                self.assert_held(terminal)  # release receipt alone does not end raw input
                os.write(terminal.master, b"\x04")
                terminal.finished(success=True)
                self.assertEqual(terminal.read("completed")["count"], 9)

    def _complete_other_exchange(self):
        other = self.terminal()
        other.launch_repeated()
        other.finish_released()

    @contextlib.contextmanager
    def _repeat_bridge_context(
        self, *, tty: int, receipt, release_side_effect=None, patch_press_key: bool = False
    ):
        from vm_acceptance.terminal_command import ShellIdentity

        shell = ShellIdentity(21, 43, tty)
        identity = {
            "allocation": "a" * 32, "process": {"pid": 24, "start_ticks": 44},
            "shell": {"pid": 21, "start_ticks": 43, "tty": tty}, "tty": tty,
        }
        guest = ssh_guest(mock.Mock(return_value=types.SimpleNamespace(stdout="retired")))
        bridge = mock.Mock()
        bridge.terminal_custody_record.return_value.receipt.shell = shell
        result = bridge.submit_terminal_pending.return_value.finish.return_value
        result.completion.status, result.completion.prompt_ordinal = 0, 1
        result.prompt.ordinal, result.prompt.shell = 2, shell
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch("uuid.uuid4", return_value=types.SimpleNamespace(hex="a" * 32)))
            stack.enter_context(mock.patch.object(interactive_exchange, "_exchange_receipt", side_effect=receipt(identity)))
            write = stack.enter_context(mock.patch.object(interactive_exchange, "_exchange_write"))
            edge = stack.enter_context(mock.patch.object(interactive_exchange, "_backspace_edge"))
            if patch_press_key:
                stack.enter_context(mock.patch.object(interactive_exchange, "press_key"))
            release = stack.enter_context(
                mock.patch.object(interactive_exchange, "send_key_transition", side_effect=release_side_effect)
            )
            yield guest, bridge, types.SimpleNamespace(instance=object()), write, edge, release

    def test_owner_starvation_at_admission_and_repeat_does_not_advance_the_reader(self):
        import termios
        held = self.terminal()
        held.launch()
        for raw in (False, True):
            if raw:
                held.start()
                held.repeated()
            # Complete an independent real shell/reader lifetime while this
            # allocation's owner withholds its next control, without a timer.
            self._complete_other_exchange()
            if raw:
                self.assert_held(held)
            else:
                self.assertFalse((held.state / "ready").exists())
                self.assertEqual(termios.tcgetattr(held.master), held.previous)
        held.finish_released()

    def test_same_allocation_restart_cannot_overwrite_its_original_reader_receipts(self):
        held = self.terminal()
        identity = held.launch_repeated()
        saved = held.read("repeated")
        restarted = subprocess.run(
            [sys.executable, str(held.state / "reader.py"), str(held.state), held.allocation],
            stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
        self.assertNotEqual(restarted.returncode, 0)
        self.assertEqual(held.read("admitted"), identity)
        self.assertEqual(held.read("repeated"), saved)
        self.assert_held(held)
        held.finish_released()

    def test_exact_ascii_consumption_precedes_release_and_one_enter_delimiter(self):
        import hashlib
        for framed in (False, True):
            with self.subTest(framed=framed):
                terminal = self.terminal()
                payload = b"SEEDDESK clipboard witness 123"
                identity = terminal.launch(expected=payload)
                self.assertEqual(identity["input_kind"], "exact_ascii")
                terminal.start()
                wire = b"\x1b[200~" + payload + b"\x1b[201~" if framed else payload
                os.write(terminal.master, wire)
                terminal.wait(lambda: (terminal.state / "consumed").exists())
                receipt = {**identity, "count": len(payload), "sha256": hashlib.sha256(payload).hexdigest(),
                           "framing": "bracketed" if framed else "plain"}
                self.assertEqual(terminal.read("consumed"), receipt)
                self.assert_held(terminal)
                terminal.control("released")
                self.assert_held(terminal)
                os.write(terminal.master, b"\r")
                terminal.finished(success=True)
                self.assertEqual(terminal.read("completed"), receipt)

    def test_exact_ascii_rejects_wrong_extra_or_early_enter_bytes(self):
        for sent in (b"abX", b"abcx", b"ab\r", b"\x1b[200~abc\x1b[201x"):
            with self.subTest(sent=sent):
                terminal = self.terminal()
                terminal.launch(expected=b"abc"); terminal.start()
                os.write(terminal.master, sent)
                terminal.finished(success=False)

    def test_bracketed_paste_cannot_publish_consumption_before_its_closing_frame(self):
        terminal = self.terminal()
        terminal.launch(expected=b"abc")
        terminal.start()
        os.write(terminal.master, b"\x1b[200~abc\x1b[201")
        # Another allocation completes while this producer's closing byte is
        # withheld. No duration is used to infer either reader's progress.
        self._complete_other_exchange()
        self.assertFalse((terminal.state / "consumed").exists())
        self.assert_held(terminal)
        os.write(terminal.master, b"~")
        terminal.wait(lambda: (terminal.state / "consumed").exists())
        terminal.finish_released(b"\r")

    def test_exact_ascii_requires_its_own_release_after_consumption(self):
        terminal = self.terminal()
        terminal.launch(expected=b"abc"); terminal.start()
        os.write(terminal.master, b"abc")
        terminal.wait(lambda: (terminal.state / "consumed").exists())
        terminal.control("released", process={**terminal.child, "start_ticks": terminal.child["start_ticks"] + 1})
        os.write(terminal.master, b"\r")
        terminal.finished(success=False)

    def test_delimiter_without_release_is_failure_and_restores_the_real_pty(self):
        terminal = self.terminal()
        terminal.launch_repeated()
        os.write(terminal.master, b"\x04")
        terminal.finished(success=False)

    def test_foreign_release_and_successive_allocation_receipts_are_rejected(self):
        first = self.terminal()
        first.launch_repeated()
        first.finish_released()
        second = self.terminal()
        second.launch_repeated()
        second.publish("released", first.read("released"))
        os.write(second.master, b"\x04")
        second.finished(success=False)
        third = self.terminal()
        third.launch()
        third.control("start", process={**third.child, "start_ticks": third.child["start_ticks"] + 1})
        third.finished(success=False)

    def test_unexpected_byte_cannot_publish_repeat_or_success(self):
        terminal = self.terminal()
        terminal.launch(); terminal.start()
        os.write(terminal.master, b"x")
        terminal.finished(success=False)
        self.assertFalse((terminal.state / "repeated").exists())

    def test_cancellation_before_raw_admission_and_after_repeat_restores_and_reaps(self):
        import signal
        for raw in (False, True):
            with self.subTest(raw=raw):
                terminal = self.terminal()
                terminal.launch()
                if raw:
                    terminal.start(); terminal.repeated()
                    self.assert_held(terminal)
                signal.pidfd_send_signal(terminal.child_fd, signal.SIGTERM)
                terminal.finished(success=False)

    def test_pre_admission_cancellation_cannot_later_enter_raw_mode(self):
        terminal = self.terminal()
        terminal.publish("cancelled", {"allocation": terminal.allocation})
        # A late command still runs once but must stop before raw admission.
        command = (f"{shlex.quote(sys.executable)} {shlex.quote(str(terminal.state / 'reader.py'))} "
                   f"{shlex.quote(str(terminal.state))} {terminal.allocation}\n")
        os.write(terminal.master, command.encode())
        terminal.wait(lambda: terminal.prompts() == 2)
        self.assertFalse((terminal.state / "admitted").exists())
        self.assertFalse((terminal.state / "ready").exists())
        self.assertTrue((terminal.state / "restored").exists())
        self.assertFalse((terminal.state / "completed").exists())

    def retire(self, terminal, *, shell=None):
        identity = terminal.read("admitted")
        return subprocess.run(
            [sys.executable, str(terminal.state / "reader.py"), "retire", str(terminal.state),
             terminal.allocation, json.dumps(shell or identity["shell"]), "10"],
            capture_output=True, text=True, timeout=15)

    def test_independent_retirement_reaps_raw_reader_and_preserves_original_settings(self):
        terminal = self.terminal()
        terminal.launch_repeated()
        result = self.retire(terminal)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "retired")
        terminal.finished(success=False)

    def test_reader_exit_between_pinning_and_signal_still_retires_and_reaps(self):
        import signal
        terminal = self.terminal()
        identity = terminal.launch_repeated()
        namespace = {"__name__": "owned_reader_test"}
        exec(compile(interactive_exchange.TERMINAL_REPEAT_READER, "owned-reader", "exec"), namespace)
        send = signal.pidfd_send_signal
        def exits_before_signal(descriptor, value):
            send(descriptor, value)
            terminal.wait(terminal.gone)
            raise ProcessLookupError("the pinned reader already exited")
        with mock.patch.object(signal, "pidfd_send_signal", side_effect=exits_before_signal):
            self.assertEqual(namespace["retire_reader"](
                terminal.state, terminal.allocation, identity["shell"], 10), "retired")
        terminal.finished(success=False)

    def test_abrupt_reader_death_restores_exact_original_pty_and_rejects_replaced_shell(self):
        import signal
        import termios
        terminal = self.terminal()
        identity = terminal.launch_repeated()
        foreign = {**identity["shell"], "start_ticks": identity["shell"]["start_ticks"] + 1}
        rejected = self.retire(terminal, shell=foreign)
        self.assertNotEqual(rejected.returncode, 0)
        self.assert_held(terminal)  # a foreign shell never authorizes a signal
        signal.pidfd_send_signal(terminal.child_fd, signal.SIGKILL)
        terminal.wait(terminal.gone)
        terminal.wait(lambda: terminal.prompts() == 2)
        self.assertFalse((terminal.state / "restored").exists())
        result = self.retire(terminal)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(termios.tcgetattr(terminal.master), terminal.previous)
        self.assertFalse((terminal.state / "completed").exists())

    def test_reader_retirement_rejects_numeric_aliases_before_signalling(self):
        terminal = self.terminal()
        identity = terminal.launch_repeated()
        # Equal-as-Python float values must not authorize even this owned child.
        floated_shell = {**identity["shell"], "pid": float(identity["shell"]["pid"])}
        rejected = self.retire(terminal, shell=floated_shell)
        self.assertNotEqual(rejected.returncode, 0)
        self.assert_held(terminal)
        for field in ("tty", "shell", "process"):
            altered = json.loads(json.dumps(identity))
            if field == "tty":
                altered["tty"] = float(altered["tty"])
            elif field == "shell":
                altered["shell"]["start_ticks"] = float(altered["shell"]["start_ticks"])
            else:
                altered["process"]["unknown"] = 1
            terminal.publish("admitted", altered)
            try:
                rejected = self.retire(terminal, shell=identity["shell"])
                self.assertNotEqual(rejected.returncode, 0)
                self.assert_held(terminal)
            finally:
                terminal.publish("admitted", identity)
        # Also reject a malformed but internally equal boolean shell/TTY before
        # touching the retained real child; the fallback never kills that shell.
        altered = {**identity, "shell": {"pid": True, "start_ticks": 1, "tty": True}, "tty": True}
        terminal.publish("admitted", altered)
        try:
            rejected = self.retire(terminal, shell=altered["shell"])
            self.assertNotEqual(rejected.returncode, 0)
            self.assert_held(terminal)
        finally:
            terminal.publish("admitted", identity)

    def test_raw_reader_admission_and_completion_reject_bool_and_float_identity_aliases(self):
        for phase, field, alias in (("admitted", "tty", True), ("admitted", "shell", 21.0),
                                    ("completed", "tty", True), ("completed", "shell", 21.0)):
            with self.subTest(phase=phase, field=field):
                def make_receipt(identity):
                    def receipt(_guest, _state, name, _deadline, **_kwargs):
                        value = json.loads(json.dumps(identity))
                        if name in {"repeated", "completed"}:
                            value["count"] = 2
                        if name == phase:
                            if field == "shell":
                                value["shell"]["pid"] = alias
                            else:
                                value["tty"] = alias
                        return value
                    return receipt

                with self._repeat_bridge_context(
                    tty=1, receipt=make_receipt, patch_press_key=True
                ) as (guest, bridge, terminal, write, edge, _release):
                    with self.assertRaisesRegex(RuntimeError, "retained terminal shell|changed its identity"):
                        with operation_scope(Deadline.after(10)):
                            interactive_exchange.verify_installed_terminal_repeat_bridge(
                                guest, bridge=bridge, terminal=terminal
                            )
                    bridge.submit_terminal_pending.return_value.finish.assert_not_called()
                    if phase == "admitted":
                        write.assert_not_called()
                        edge.assert_not_called()

    def test_focused_binding_lends_its_existing_fixture_bridge(self):
        from vm_acceptance import focused_mutator_experiments as experiments
        from vm_acceptance.focused_mutator_fixtures import FocusedMutatorExperiment, NoParameters
        guest = types.SimpleNamespace()
        backend = types.SimpleNamespace(_bridge=object())
        bindings = experiments.bind_focused_mutator_experiments(guest, backend)
        with mock.patch.object(experiments, "verify_interactive_exchange_primitives") as run:
            bindings[FocusedMutatorExperiment.INTERACTIVE_EXCHANGE].handler(
                NoParameters(), deadline=Deadline.after(10))
        run.assert_called_once_with(guest, bridge=backend._bridge)

    def test_a_missing_keyup_ack_never_replays_the_transition(self):
        guest = types.SimpleNamespace(input_state_follower=mock.Mock())
        guest.input_state_follower.transition_cursor.return_value = 31
        guest.input_state_follower.wait_for_transition.return_value = (True, None)
        with mock.patch.object(interactive_exchange, "send_key_transition") as transition:
            with self.assertRaisesRegex(RuntimeError, "one issued"):
                interactive_exchange._backspace_edge(guest, False, Deadline.after(10))
            transition.assert_called_once_with(guest, "backspace", False, settle=0)
        guest.input_state_follower.wait_for_transition.assert_called_once()
        self.assertEqual(guest.input_state_follower.wait_for_transition.call_args.args[:3], (14, False, 31))

    def test_expired_repeat_and_failed_key_release_still_retire_the_owned_reader(self):
        from vm_acceptance.operation import OperationExpired, current_deadline
        now = [0.0]
        deadline = Deadline(5, types.SimpleNamespace(monotonic=lambda: now[0]))

        def make_receipt(identity):
            def receipt(_guest, _state, name, _deadline, **_kwargs):
                if name == "repeated":
                    now[0] = 6
                    raise OperationExpired("repeat was never consumed")
                return identity
            return receipt

        def failed_release(*_args, **_kwargs):
            self.assertGreater(current_deadline().remaining, 0)
            raise RuntimeError("the key-up reply was lost")

        with self._repeat_bridge_context(
            tty=9, receipt=make_receipt, release_side_effect=failed_release
        ) as (guest, bridge, terminal, _write, edge, release):
            with self.assertRaisesRegex(OperationExpired, "repeat was never consumed") as raised:
                with operation_scope(deadline):
                    interactive_exchange.verify_installed_terminal_repeat_bridge(
                        guest, bridge=bridge, terminal=terminal
                    )
            edge.assert_called_once_with(guest, True, deadline)
            release.assert_called_once_with(guest, "backspace", False, settle=0)
            self.assertTrue(any("reader.py retire" in call.args[0] for call in guest.ssh.call_args_list))
            self.assertIn("cleanup also failed", str(raised.exception.__notes__))
            bridge.submit_terminal_pending.assert_called_once()
            bridge.submit_terminal_pending.return_value.finish.assert_not_called()


class VmHarnessTests(unittest.TestCase):
    def _temp_dir(self) -> Path:
        return Path(self.enterContext(tempfile.TemporaryDirectory()))

    @staticmethod
    def _sample_perf(samples, *, deadline_seconds: float, step: float = 1.0):
        clock = VirtualClock()
        sequence = (
            itertools.repeat(samples)
            if isinstance(samples, vm_test.ExpandedTranscriptPerformanceSample)
            else iter(samples)
        )

        def measure() -> vm_test.ExpandedTranscriptPerformanceSample:
            clock.sleep(step)
            return next(sequence)

        measured = vm_test.sample_expanded_transcript_until_responsive(
            measure, deadline_seconds=deadline_seconds, clock=clock.timing()
        )
        return measured, clock

    @contextlib.contextmanager
    def _patch_provisioning_ssh(self, response, *, clock: VirtualClock | None = None):
        kwargs = (
            {"side_effect": response}
            if callable(response) or isinstance(response, list)
            else {"return_value": response}
        )
        with contextlib.ExitStack() as stack:
            run = stack.enter_context(mock.patch.object(provisioning, "run", **kwargs))
            if clock is not None:
                stack.enter_context(
                    mock.patch.object(provisioning, "SYSTEM_CLOCK", clock.timing())
                )
            yield run

    def test_gpu_canary_distinguishes_hardware_from_cpu_vulkan(self) -> None:
        self.assertFalse(focused_desktop_experiments._has_hardware_vulkan_device(""))
        self.assertFalse(
            focused_desktop_experiments._has_hardware_vulkan_device(
                "deviceType = PHYSICAL_DEVICE_TYPE_CPU\n"
            )
        )
        self.assertTrue(
            focused_desktop_experiments._has_hardware_vulkan_device(
                "deviceType = PHYSICAL_DEVICE_TYPE_CPU\n"
                "deviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n"
            )
        )
        self.assertTrue(
            focused_desktop_experiments._has_hardware_vulkan_device(
                "deviceType         = PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU"
            )
        )

    def test_authoritative_vm_process_keeps_the_gate_priority(self) -> None:
        with background_cgroup_env({}) as priority:
            core.require_background_work_process_priority(123)
        priority.assert_not_called()

        environment = {core.BACKGROUND_WORK_MINIMUM_NICE_ENV: "10"}
        with background_cgroup_env(environment, priority=10) as priority:
            core.require_background_work_process_priority(123)
        priority.assert_called_once_with(os.PRIO_PROCESS, 123)

        with background_cgroup_env(environment, priority=9):
            with self.assertRaisesRegex(RuntimeError, "below its required background value"):
                core.require_background_work_process_priority(123)

        root = self._temp_dir()
        control_group = root / "seeddesk-background-work.service"
        control_group.mkdir()
        atomic_file.write_text(control_group / "cpu.idle", "1\n")
        atomic_file.write_text(control_group / "cpu.max", "max 100000\n")
        atomic_file.write_text(control_group / "cpuset.cpus.effective", "2-3,6-7\n")
        # Mutator worker sandboxes unshare their cgroup namespace, making /proc read 0::/;
        # membership must be checked via cgroup.procs, where PIDs outside the reader's PID namespace
        # appear as 0.
        atomic_file.write_text(control_group / "cgroup.procs", "0\n0\n123\n456\n")
        aggregate_environment = {
            core.BACKGROUND_WORK_MINIMUM_NICE_ENV: "10",
            core.BACKGROUND_WORK_CPU_IDLE_ENV: "1",
            core.BACKGROUND_WORK_ALLOWED_CPUS_ENV: "2,3,6,7",
        }
        with background_cgroup_env(aggregate_environment, control_group):
            core.require_background_work_process_priority(123)

            atomic_file.write_text(control_group / "cgroup.procs", "0\n456\n1234\n")
            with self.assertRaisesRegex(RuntimeError, "escaped its shared idle-class"):
                core.require_background_work_process_priority(123)

            # Once the group gives each job a child of its own, the group itself
            # holds no process: the broker enrolls into its `work` child, and a
            # job's processes move on into the job's child. Both are members.
            atomic_file.write_text(control_group / "cgroup.procs", "")
            (control_group / "work").mkdir()
            (control_group / "job-3").mkdir()
            atomic_file.write_text(control_group / "work" / "cgroup.procs", "456\n")
            atomic_file.write_text(control_group / "job-3" / "cgroup.procs", "1234\n")
            with self.assertRaisesRegex(RuntimeError, "escaped its shared idle-class"):
                core.require_background_work_process_priority(123)
            for child in ("work", "job-3"):
                atomic_file.write_text(control_group / child / "cgroup.procs", "0\n123\n")
                core.require_background_work_process_priority(123)
                atomic_file.write_text(control_group / child / "cgroup.procs", "")

            atomic_file.write_text(control_group / "cgroup.procs", "0\n0\n123\n456\n")
            atomic_file.write_text(control_group / "cpu.max", "100000 100000\n")
            with self.assertRaisesRegex(RuntimeError, "escaped its shared idle-class"):
                core.require_background_work_process_priority(123)

            atomic_file.write_text(control_group / "cpu.max", "max 100000\n")
            atomic_file.write_text(control_group / "cpu.idle", "0\n")
            with self.assertRaisesRegex(RuntimeError, "escaped its shared idle-class"):
                core.require_background_work_process_priority(123)

            # A program given cores of its own takes them from background work
            # while the gate runs, and gives them back when it ends: the group's
            # CPUs are allowed to differ from those it had when the gate started.
            atomic_file.write_text(control_group / "cpu.idle", "1\n")
            for live in ("2,6-7\n", "1-3,6-7\n"):
                atomic_file.write_text(control_group / "cpuset.cpus.effective", live)
                core.require_background_work_process_priority(123)

            atomic_file.write_text(control_group / "cpuset.cpus.effective", "\n")
            with self.assertRaisesRegex(RuntimeError, "CPU controls could not be read"):
                core.require_background_work_process_priority(123)

    def test_a_test_cgroup_removed_while_its_members_are_read_holds_none(self) -> None:
        # Rust's test runtime rapidly creates and removes per-test cgroups while restores walk the
        # tree; kernfs returns ENODEV rather than ENOENT for files looked up right before removal.
        control_group = self._temp_dir() / "background"
        test_group = control_group / "job-3" / "test-7"
        for directory in (control_group / "work", test_group):
            directory.mkdir(parents=True)
        for name, contents in (("cpu.idle", "1\n"), ("cpu.max", "max 100000\n"),
                               ("cpuset.cpus.effective", "2-3\n"), ("cgroup.procs", ""),
                               ("work/cgroup.procs", "0\n123\n"), ("job-3/cgroup.procs", ""),
                               ("job-3/test-7/cgroup.procs", "")):
            atomic_file.write_text(control_group / name, contents)
        roll = test_group / "cgroup.procs"
        read_text = Path.read_text
        environment = {
            core.BACKGROUND_WORK_MINIMUM_NICE_ENV: "10",
            core.BACKGROUND_WORK_CPU_IDLE_ENV: "1",
            core.BACKGROUND_WORK_ALLOWED_CPUS_ENV: "2-3",
        }
        # The group gone with the read is a test that ended; one that still
        # stands, or any other failure, is a group that cannot be read.
        for number, removed, refused in ((errno.ENODEV, True, False), (errno.ENOENT, True, False),
                                         (errno.ENODEV, False, True), (errno.EIO, True, True)):
            test_group.mkdir(exist_ok=True)
            atomic_file.write_text(roll, "")

            def interrupted(path, *arguments, **keywords):
                if path == roll:
                    if removed:
                        roll.unlink()
                        test_group.rmdir()
                    raise OSError(number, os.strerror(number), os.fspath(path))
                return read_text(path, *arguments, **keywords)

            with (
                self.subTest(error=errno.errorcode[number], removed=removed),
                background_cgroup_env(environment, control_group),
                mock.patch.object(Path, "read_text", interrupted),
            ):
                if refused:
                    with self.assertRaisesRegex(RuntimeError, "CPU controls could not be read"):
                        core.require_background_work_process_priority(123)
                else:
                    core.require_background_work_process_priority(123)

    def fake_guest(self) -> vm_test.Guest:
        # Its own constructor builds the guest, never started; the commands it builds name
        # these fixed paths and port.
        guest = idle_guest(self.addCleanup)
        guest.key = Path("/tmp/test-seeddesk-vm-key")
        guest.port = 22022
        guest.work = Path("/tmp/test-seeddesk-vm-work")
        return guest

    def test_expanded_activity_waits_past_four_recovering_starved_windows(self) -> None:
        starved = perf_sample(
            seconds=2.523, event=48, paint=70, present=19, paint_mean_ms=3.345, page_flips=19
        )
        responsive = perf_sample()
        measured, _ = self._sample_perf(
            (starved, starved, starved, starved, responsive), deadline_seconds=5.0
        )

        self.assertIs(measured[-1], responsive)
        self.assertEqual(measured, [starved, starved, starved, starved, responsive])

    def test_cpu_steal_accounting_excludes_duplicate_guest_ticks(self) -> None:
        from vm_acceptance.mutator_ui import cpu_steal_fraction
        self.assertEqual(cpu_steal_fraction(
            "cpu 10 0 0 0 0 0 0 10 500 0", "cpu 20 0 0 0 0 0 0 100 900 0"), 0.9)
        for after in ("cpu 1 0 0 0 0 0 0 0", "cpu 10 0 0 0 0 0 0 10", "cpu 1"):
            with self.assertRaises(ValueError):
                cpu_steal_fraction("cpu 10 0 0 0 0 0 0 10", after)

    def test_measured_cpu_starvation_retries_slow_wall_time_without_accepting_it(self) -> None:
        starved = perf_sample(
            movements=78, seconds=2.583, event=18, paint=11, present=10,
            paint_mean_ms=47.835, page_flips=36, stolen_cpu_fraction=0.9,
        )
        responsive = replace(
            starved, event=80, paint=75, present=74, paint_mean_ms=3.5, stolen_cpu_fraction=0.0
        )
        measured, _ = self._sample_perf((starved, responsive), deadline_seconds=5.0)
        self.assertEqual(measured, [starved, responsive])
        self.assertFalse(starved.meets_budget())
        self.assertFalse(replace(responsive, stolen_cpu_fraction=0.9).meets_budget())
        # CPU starvation never excuses a structural layout regression.
        broken = replace(starved, layout=2)
        self.assertEqual(vm_test.sample_expanded_transcript_until_responsive(
            lambda: broken, deadline_seconds=5.0), [broken])

    def test_a_window_the_guest_never_ran_retries_without_being_accepted(self) -> None:
        # Measured on a contended host: a healthy 2-core burst hits 164-169%, whereas an unrun
        # window idled at 118.8% with 4.3% steal because an unscheduled halted vCPU counts as idle,
        # not steal.
        unrun = perf_sample(
            movements=158, seconds=2.530, event=0, paint=14, present=14,
            paint_mean_ms=0.878, page_flips=30, stolen_cpu_fraction=0.043,
            cpu_busy_percent=118.757, cpu_cores=2,
        )
        self.assertTrue(unrun.guest_underran)
        self.assertFalse(unrun.cpu_starved)
        responsive = replace(
            unrun, event=80, paint=75, present=74, paint_mean_ms=3.5, cpu_busy_percent=167.0
        )
        measured, _ = self._sample_perf((unrun, responsive), deadline_seconds=5.0)
        self.assertEqual(measured, [unrun, responsive])
        self.assertFalse(unrun.meets_budget())
        self.assertTrue(responsive.meets_budget())

    def test_an_unrun_window_is_reported_as_the_hosts_shortfall_not_the_transcripts(self) -> None:
        # Measured under a stalled host disk: twenty-four windows near 108% of
        # two cores with 0.2% steal, every rendering relation holding, and the
        # report said the transcript had missed its budget.
        unrun = perf_sample(
            movements=158, seconds=2.507, event=154, paint=161, present=161,
            paint_mean_ms=0.210, page_flips=677, stolen_cpu_fraction=0.002,
            cpu_busy_percent=109.8, cpu_cores=2,
        )
        self.assertTrue(unrun.guest_underran)
        self.assertTrue(unrun.non_cadence_budgets_hold())
        headline, repair = vm_test.expanded_transcript_shortfall(unrun)
        self.assertIn("ran below the contention this check imposes", headline)
        self.assertNotIn("missed its interaction budget", headline)
        self.assertIn("restore host scheduling capacity", repair)
        starved = replace(unrun, stolen_cpu_fraction=0.4)
        self.assertIn("lacked CPU time", vm_test.expanded_transcript_shortfall(starved)[0])
        slow = replace(unrun, cpu_busy_percent=167.0, present=30, paint=30)
        self.assertFalse(slow.guest_underran)
        headline, repair = vm_test.expanded_transcript_shortfall(slow)
        self.assertIn("missed its interaction budget", headline)
        self.assertIn("retained transcript snapshot", repair)

    def test_a_gate_run_requires_functional_structure_but_not_throughput(self) -> None:
        """Shared-host make check and authoritative gates cannot time benchmarks, so they enforce
        only functional/structural budgets; throughput is captured but judged only during dedicated
        measurement runs.
        """
        from vm_acceptance.vm_config import (
            PERFORMANCE_MEASUREMENT_VARIABLE,
            measuring_performance,
        )
        # Every movement, event and coherent frame, but at a frame rate a busy
        # host held below the throughput floor.
        functional = perf_sample(
            paint=15, present=15, page_flips=15, cpu_busy_percent=167.0, cpu_cores=2
        )
        self.assertFalse(functional.cpu_starved)
        self.assertFalse(functional.guest_underran)
        self.assertTrue(functional.functional_budgets_hold())
        self.assertFalse(functional.meets_budget())
        self.assertFalse(
            replace(functional, movements=0, event=0).functional_budgets_hold())
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(PERFORMANCE_MEASUREMENT_VARIABLE, None)
            self.assertFalse(measuring_performance())
        with mock.patch.dict(os.environ, {PERFORMANCE_MEASUREMENT_VARIABLE: "1"}):
            self.assertTrue(measuring_performance())

    def test_input_lost_while_the_guest_ran_is_still_a_product_defect(self) -> None:
        # The same lost input, with the imposed contention actually running.
        # No product defect makes those separate processes consume less CPU,
        # so this window measured the candidate and must not be repeated.
        lost = perf_sample(
            movements=158, seconds=2.530, event=0, paint=14, present=14,
            paint_mean_ms=0.878, page_flips=30, stolen_cpu_fraction=0.0,
            cpu_busy_percent=167.0, cpu_cores=2,
        )
        self.assertFalse(lost.guest_underran)
        self.assertFalse(lost.meets_budget())
        self.assertEqual(vm_test.sample_expanded_transcript_until_responsive(
            lambda: lost, deadline_seconds=5.0), [lost])
        # An unrun window never excuses a structural layout regression either.
        broken = replace(lost, layout=2, cpu_busy_percent=118.757)
        self.assertTrue(broken.guest_underran)
        self.assertEqual(vm_test.sample_expanded_transcript_until_responsive(
            lambda: broken, deadline_seconds=5.0), [broken])

    def test_a_window_without_cpu_evidence_is_judged_on_its_own_numbers(self) -> None:
        # Older snapshots carry no system tally. Absent evidence must never
        # become a reason to repeat a sample.
        blind = perf_sample(
            movements=158, seconds=2.530, event=0, paint=14, present=14,
            paint_mean_ms=0.878, page_flips=30,
        )
        self.assertFalse(blind.guest_underran)
        self.assertEqual(vm_test.sample_expanded_transcript_until_responsive(
            lambda: blind, deadline_seconds=5.0), [blind])

    def test_continuous_cpu_starvation_exhausts_the_fixed_budget_without_a_pass(self) -> None:
        starved = perf_sample(
            movements=78, seconds=2.583, event=18, paint=11, present=10,
            paint_mean_ms=47.835, page_flips=36, stolen_cpu_fraction=0.9,
        )
        samples, _ = self._sample_perf(starved, deadline_seconds=3.0)
        self.assertEqual(samples, [starved] * 3)
        self.assertFalse(samples[-1].meets_budget())

    def test_expanded_activity_does_not_retry_a_structural_failure(self) -> None:
        structurally_slow = perf_sample(layout=2)
        responsive = perf_sample()
        remaining = iter((structurally_slow, responsive))

        measured = vm_test.sample_expanded_transcript_until_responsive(
            lambda: next(remaining), deadline_seconds=5.0
        )

        self.assertEqual(measured, [structurally_slow])

    def test_expanded_activity_never_averages_starved_windows_into_a_pass(self) -> None:
        starved = perf_sample(
            event=48, paint=70, present=19, paint_mean_ms=3.345, page_flips=19
        )
        measured, _ = self._sample_perf(starved, deadline_seconds=3.0)
        self.assertEqual(measured, [starved, starved, starved])

    def test_detached_guest_process_closes_every_ssh_descriptor(self) -> None:
        command = vm_test.detached_guest_process(
            ["xmessage", "two words", "#00ff00"],
            "/tmp/overlap fixture.log",
        )

        self.assertEqual(
            command,
            "setsid -f xmessage 'two words' '#00ff00' </dev/null "
            ">'/tmp/overlap fixture.log' 2>&1",  # atomic-write: exempt expected text of a detached process's captured output log
        )

    def test_typed_y_and_z_use_the_german_keys_that_produce_them(self) -> None:
        guest = mock.Mock()
        guest.held_keys = set()
        guest.input_state_follower = None
        guest.qmp.return_value = {"return": {}}
        with mock.patch.object(vm_test.time, "sleep"):
            vm_test.type_text(guest, "yYzZ")

        self.assertEqual(
            key_transitions(guest.qmp),
            [
                ("z", True), ("z", False),
                ("shift", True), ("z", True), ("z", False), ("shift", False),
                ("y", True), ("y", False),
                ("shift", True), ("y", True), ("y", False), ("shift", False),
            ],
        )

    def test_read_only_journal_fetch_waits_out_a_loaded_transport(self) -> None:
        dropped = completed(stderr="connection reset", returncode=255, args=["ssh"])
        recovered = completed(stdout="journal", args=["ssh"])
        clock = VirtualClock()
        dropped_attempts = 11

        def run_ssh(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
            if run.call_count <= dropped_attempts:
                clock.now += 5.0
                return dropped
            return recovered

        with self._patch_provisioning_ssh(run_ssh, clock=clock) as run:
            result = self.fake_guest().ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat"
            )

        self.assertEqual(result.stdout, "journal")
        self.assertEqual(run.call_count, dropped_attempts + 1)
        self.assertGreater(clock.now, 55.0)
        self.assertEqual(
            clock.pauses,
            [vm_test.SSH_TRANSPORT_RETRY_INTERVAL_SECONDS] * dropped_attempts,
        )

    def test_read_only_transport_retry_stops_at_its_deadline(self) -> None:
        dropped = completed(stderr="connection reset", returncode=255, args=["ssh"])
        clock = VirtualClock()
        with self._patch_provisioning_ssh(dropped) as run:
            result = vm_test.ssh_command(
                Path("/tmp/test-seeddesk-vm-key"),
                22022,
                Path("/tmp/test-seeddesk-vm-work/known_hosts"),
                "sudo journalctl -t seeddesk --no-pager -o cat",
                check=False,
                transport_retry_seconds=2.0,
                clock=clock.timing(),
            )

        self.assertEqual(result.returncode, 255)
        self.assertEqual(run.call_count, 3)
        self.assertEqual(clock.pauses, [1.0, 1.0])

    def test_a_loaded_guest_gets_another_complete_performance_sample(self) -> None:
        """One slow emulated interval cannot weaken the product's frame budget."""
        samples, _ = self._sample_perf(
            (
                perf_sample(movements=140, event=60, paint=96, present=32, paint_mean_ms=2.1, page_flips=32),
                perf_sample(movements=140, event=60, paint=96, present=60, paint_mean_ms=2.1, page_flips=60),
            ),
            deadline_seconds=30.0,
            step=5.0,
        )

        self.assertEqual([item.presented_fps for item in samples], [12.8, 24.0])
        self.assertFalse(samples[0].meets_budget())
        self.assertTrue(samples[1].meets_budget())

    def test_a_non_cadence_performance_failure_is_not_retried(self) -> None:
        """Repeating must not hide an expensive paint or layout regression."""
        samples, clock = self._sample_perf(
            perf_sample(
                movements=140, event=60, layout=2, paint=60, present=60, paint_mean_ms=2.1, page_flips=60
            ),
            deadline_seconds=30.0,
        )

        self.assertEqual(clock.now, 1.0)
        self.assertEqual(len(samples), 1)
        self.assertFalse(samples[0].non_cadence_budgets_hold())

    def test_slow_performance_samples_stop_on_the_loaded_guest_deadline(self) -> None:
        samples, clock = self._sample_perf(
            perf_sample(
                movements=140, event=60, paint=96, present=32, paint_mean_ms=2.1, page_flips=32
            ),
            deadline_seconds=25.0,
            step=10.0,
        )

        self.assertEqual(len(samples), 3)
        self.assertEqual(clock.now, 30.0)
        self.assertFalse(samples[-1].meets_budget())

    def test_an_explicit_read_only_probe_retries_a_transport_drop(self) -> None:
        dropped = completed(stderr="connection reset", returncode=255, args=["ssh"])
        recovered = completed(args=["ssh"])
        clock = VirtualClock()
        with self._patch_provisioning_ssh([dropped, recovered], clock=clock) as run:
            result = self.fake_guest().ssh(
                "cmp -s /tmp/source /tmp/copy",
                check=False,
                retry_read_only_transport=True,
            )

        self.assertEqual(result.returncode, 0)
        self.assertEqual(run.call_count, 2)
        self.assertEqual(clock.pauses, [1.0])

    def test_read_only_journal_transport_recovery_is_bounded(self) -> None:
        dropped = completed(stderr="connection timed out", returncode=255, args=["ssh"])
        clock = VirtualClock()

        def run_ssh(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
            clock.now += 5.0
            return dropped

        with (
            self._patch_provisioning_ssh(run_ssh, clock=clock) as run,
            self.assertRaisesRegex(
                RuntimeError,
                "SSH transport remained unavailable after .* attempts over .* seconds",
            ),
        ):
            self.fake_guest().ssh("sudo journalctl -t seeddesk --no-pager -o cat")

        self.assertGreaterEqual(
            clock.now, vm_test.READ_ONLY_TRANSPORT_RETRY_SECONDS
        )
        self.assertLess(
            clock.now, vm_test.READ_ONLY_TRANSPORT_RETRY_SECONDS + 6.0
        )
        self.assertGreater(run.call_count, 1)

    def test_caret_settling_waits_for_two_blinks_on_a_loaded_guest(self) -> None:
        # Budget must leave headroom beyond 11 slow frames so a caret that blinks on frame 11 still
        # has budget for the second sighting that proves settling.
        guest = mock.Mock()
        guest.work = Path("/tmp/test-seeddesk-loaded-caret")
        clock = VirtualClock()
        caret = (580, 697, 581, 720)

        def capture(_command: str) -> None:
            clock.now += 1.7

        sightings = [None] * 10 + [caret, caret]
        guest.hmp.side_effect = capture
        with (
            clock.patch_time(visual),
            mock.patch.object(visual, "caret_bounds", side_effect=sightings),
        ):
            frame, settled = visual.settle_caret(guest, "loaded-caret")

        self.assertEqual(settled, caret)
        self.assertEqual(frame.name, "loaded-caret-11.ppm")
        self.assertEqual(guest.hmp.call_count, 12)
        self.assertGreater(clock.now, 20.0)

    def test_read_only_journal_fetch_retries_a_transport_timeout(self) -> None:
        timed_out = subprocess.TimeoutExpired(["ssh"], timeout=60)
        recovered = completed(stdout="journal", args=["ssh"])
        clock = VirtualClock()

        def run_ssh(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
            if run.call_count == 1:
                clock.now += 60.0
                raise timed_out
            return recovered

        with self._patch_provisioning_ssh(run_ssh, clock=clock) as run:
            result = self.fake_guest().ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat"
            )

        self.assertEqual(result.stdout, "journal")
        self.assertEqual(run.call_count, 2)
        self.assertEqual(
            clock.pauses, [vm_test.SSH_TRANSPORT_RETRY_INTERVAL_SECONDS]
        )

    def test_journal_event_count_never_joins_fields_from_separate_records(self) -> None:
        journal = "\n".join(
            [
                '{"event":"application_mapped","application_id":"calculator"}',
                '{"event":"xwayland_started","application_id":"terminal"}',
            ]
        )

        self.assertEqual(
            vm_test.journal_event_count(
                journal, "application_mapped", application_id="terminal"
            ),
            0,
        )
        journal += '\n{"event":"application_mapped","application_id":"terminal"}'
        self.assertEqual(
            vm_test.journal_event_count(
                journal, "application_mapped", application_id="terminal"
            ),
            1,
        )

    def test_journal_events_keep_fields_separate_from_span_metadata(self) -> None:
        record = {
            "fields": {
                "event": "application_process_started",
                "application_id": "seedterm",
                "pid": 2352,
            },
            "span": {"pid": 1720},
        }
        for separators in ((",", ":"), (", ", ": ")):
            with self.subTest(separators=separators):
                journal = ('42\nnull\ntrue\n[]\n"driver output"\n'
                           'Sep 02 seeddesk[1720]: ' + json.dumps(record, separators=separators))
                self.assertEqual(
                    vm_test.journal_events(journal, "application_process_started"),
                    [{"event": "application_process_started", "application_id": "seedterm", "pid": "2352"}],
                )

    def test_crash_investigation_waits_for_capsule_and_published_chat(self) -> None:
        incident = "a" * 32
        origin = f"{'b' * 32}.prepared-from-application-crash"
        started = (
            '{"event":"application_crash_capsule_started",'
            f'"incident":"{incident}"}}'
        )
        completed = (
            '{"event":"application_crash_capsule_completed",'
            f'"incident":"{incident}"}}'
        )

        self.assertIsNone(
            journal_observation.completed_application_crash_origin(
                started, incident, [], chat_published=False
            )
        )
        self.assertIsNone(
            journal_observation.completed_application_crash_origin(
                started, incident, [origin], chat_published=True
            )
        )
        self.assertIsNone(
            journal_observation.completed_application_crash_origin(
                completed, incident, [], chat_published=True
            )
        )
        self.assertIsNone(
            journal_observation.completed_application_crash_origin(
                completed,
                incident,
                [origin, f"duplicate-{origin}"],
                chat_published=True,
            )
        )
        # The origin sidecar is intentionally durable before the transcript's
        # final name, so seeing it must not let the VM read that name early.
        self.assertIsNone(
            journal_observation.completed_application_crash_origin(
                completed, incident, [origin], chat_published=False
            )
        )
        self.assertEqual(
            journal_observation.completed_application_crash_origin(
                completed, incident, [origin], chat_published=True
            ),
            origin,
        )

    def test_guest_mutation_is_never_retried_after_a_transport_drop(self) -> None:
        dropped = completed(stderr="connection reset", returncode=255, args=["ssh"])
        recovered = completed(args=["ssh"])
        with self._patch_provisioning_ssh([dropped, recovered]) as run:
            result = self.fake_guest().ssh(
                "touch /tmp/one-shot-side-effect", check=False
            )

        self.assertEqual(result.returncode, 255)
        run.assert_called_once()

    def test_session_ending_transport_waits_for_systemd_final_state(self) -> None:
        guest = self.fake_guest()
        guest.ssh_transport = mock.Mock()
        stopped = completed("stopped")
        guest.ssh_transport.command_ending_remote_session.return_value = stopped

        result = guest.ssh_ending_session("sudo systemctl stop seeddesk.service")

        self.assertIs(result, stopped)
        call = guest.ssh_transport.command_ending_remote_session.call_args
        self.assertEqual(
            call.args,
            ("sudo systemctl stop seeddesk.service",),
        )
        probe = call.kwargs["reconnect_probe"]
        self.assertIn("--property=ActiveState --value", probe)
        self.assertIn("inactive|failed", probe)
        self.assertIn("/sys/class/tty/tty0/active", probe)
        self.assertNotIn("/run/seeddesk/login-session", probe)

    def test_a_static_portal_source_is_live_without_fabricated_motion(self) -> None:
        static = {"phase": "streaming", "frames": 3, "distinct_frames": 1}
        changing = {"phase": "streaming", "frames": 3, "distinct_frames": 2}

        self.assertTrue(
            vm_test.portal_stream_is_ready(
                static, require_changing_pixels=False
            )
        )
        self.assertFalse(
            vm_test.portal_stream_is_ready(
                static, require_changing_pixels=True
            )
        )
        self.assertTrue(
            vm_test.portal_stream_is_ready(
                changing, require_changing_pixels=True
            )
        )

    def test_portal_state_wait_uses_the_persistent_observer(self) -> None:
        class ObservedGuest:
            def __init__(self) -> None:
                self.waits: list[tuple[str, float]] = []

            def wait_for_json_state(
                self,
                path: str,
                predicate,
                seconds: float,
            ) -> tuple[dict[str, object], bool]:
                state: dict[str, object] = {"phase": "picker"}
                self.waits.append((path, seconds))
                return state, predicate(state)

            def ssh(self, _command: str, **_kwargs: object) -> None:
                raise AssertionError("an observed portal state must not be polled over SSH")

        guest = ObservedGuest()
        client = {"state": "/run/client.json", "log": "/run/client.log"}

        state = vm_test.await_portal_client(
            guest,
            client,
            lambda value: value.get("phase") == "picker",
            "the picker",
            timeout=9.0,
        )

        self.assertEqual(state, {"phase": "picker"})
        self.assertEqual(guest.waits, [(client["state"], 9.0)])

    def test_network_byte_wait_rejects_a_partial_burst_publication(self) -> None:

        identity = 4941
        expected_payload = 4096 * 1200
        documents = iter(
            [
                {
                    "groups": [
                        {"cgroup_id": identity, "sent_bytes": 229636}
                    ]
                },
                {
                    "groups": [
                        {
                            "cgroup_id": identity,
                            "sent_bytes": 4096 * 1228,
                        }
                    ]
                },
            ]
        )
        reads = mock.Mock(side_effect=documents)

        def group_sample(
            document: dict[str, object], wanted: int
        ) -> dict[str, object] | None:
            groups = document.get("groups", [])
            assert isinstance(groups, list)
            return next(
                (
                    group
                    for group in groups
                    if isinstance(group, dict)
                    and group.get("cgroup_id") == wanted
                ),
                None,
            )

        virtual_clock = VirtualClock()
        sent, final_document = network_attribution._wait_for_cgroup_sent_bytes(
            reads,
            group_sample,
            identity,
            0,
            minimum_increase=expected_payload,
            seconds=1.0,
            clock=virtual_clock.timing(),
        )

        self.assertEqual(sent, 4096 * 1228)
        self.assertEqual(final_document["groups"][0]["sent_bytes"], sent)
        self.assertEqual(reads.call_count, 2)
        self.assertEqual(virtual_clock.pauses, [0.25])

    def test_a_chord_reaches_the_guest_as_the_chord_it_was_sent_as(self) -> None:
        """Guards against QEMU key reordering: input-send-event jumps ahead of sendkey's timer
        queue, corrupting chords and earlier typed letters unless sendkey drains its queue and chord
        transitions share one path.
        """
        keyboard = EmulatedKeyboard()
        with mock.patch.object(vm_test.time, "sleep", keyboard.sleep):
            vm_test.type_text(keyboard, "discard-this")
            vm_test.send_key_transition(keyboard, "ctrl", True)
            try:
                vm_test.tap_key(keyboard, "u")
            finally:
                vm_test.send_key_transition(keyboard, "ctrl", False)

        pressed = [held for key, down, held in keyboard.seen if key == "u" and down]
        self.assertEqual(len(pressed), 1, "the U was pressed exactly once")
        self.assertIn(
            "ctrl", pressed[0], "and Ctrl was still down when the guest saw it"
        )
        typed = [
            key
            for key, down, held in keyboard.seen
            if down and key not in ("u", "ctrl") and "ctrl" in held
        ]
        self.assertEqual(
            typed, [], "nothing typed before the chord arrived inside it"
        )

    @contextlib.contextmanager
    def _record_qmp_keys(self, guest: vm_test.Guest):
        recorded: list[tuple[str, bool]] = []

        def record_qmp(execute, arguments=None, **_kwargs):
            assert execute == "input-send-event"
            for event in arguments["events"]:
                recorded.append((event["data"]["key"]["data"], event["data"]["down"]))
            return {"return": {}}

        def record_many(commands, **_kwargs):
            return [record_qmp(execute, arguments) for execute, arguments in commands]

        with (
            mock.patch.object(guest, "hmp") as hmp,
            mock.patch.object(guest, "qmp", side_effect=record_qmp),
            mock.patch.object(guest, "qmp_many", side_effect=record_many),
            mock.patch.object(vm_test.time, "sleep"),
        ):
            yield recorded, hmp

    def test_typed_text_translates_qwerty_y_and_z_for_the_german_layout(self) -> None:
        guest = self.fake_guest()
        with self._record_qmp_keys(guest) as (sent, hmp):
            vm_test.type_text(guest, "yYzZ")

        hmp.assert_not_called()
        self.assertEqual(
            sent,
            [
                ("z", True), ("z", False),
                ("shift", True), ("z", True), ("z", False), ("shift", False),
                ("y", True), ("y", False),
                ("shift", True), ("y", True), ("y", False), ("shift", False),
            ],
        )

    def test_print_waits_out_only_the_running_brokers_unfinished_picture_saver(self) -> None:
        # Print does nothing while a picture is still being saved, and a busy
        # guest can still be saving after the tool has visibly gone.
        started = journal_line(
            "application_process_started", prefix="seeddesk[1]: ", compact=False,
            application_id="picture-saver", pid=40,
        )
        exited = journal_line(
            "application_process_exited", prefix="seeddesk[1]: ", compact=False,
            application_id="picture-saver", pid=40,
        )
        ready = journal_line("ready", prefix="seeddesk[1]: ", compact=False, devices=2)
        other = journal_line(
            "application_process_started", prefix="seeddesk[1]: ", compact=False,
            application_id="seedterm", pid=41,
        )
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([ready, started, other])), {"40"})
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([ready, started, exited])), set())
        # A saver a restarted broker never saw end owns nothing afterwards.
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([started, ready])), set())

    def test_print_waits_for_a_save_the_desktop_began_before_its_saver_started(self) -> None:
        # On a busy guest the broker logs the copy before it starts the
        # saver; the desktop's own decision to save already holds Print.
        ready = journal_line("ready", prefix="seeddesk[1]: ", compact=False, devices=2)
        began = "seeddesk[2]: picture_save_started capture=3"
        copied = journal_line("clipboard_capture", prefix="seeddesk[1]: ", compact=False, held_frame=1)
        started = journal_line(
            "application_process_started", prefix="seeddesk[1]: ", compact=False,
            application_id="picture-saver", pid=40,
        )
        exited = journal_line(
            "application_process_exited", prefix="seeddesk[1]: ", compact=False,
            application_id="picture-saver", pid=40,
        )
        ended = "seeddesk[2]: picture_save_ended capture=3 saved=true"
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([ready, began, copied])), {"capture 3"})
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([ready, began, copied, started])),
                         {"capture 3", "40"})
        self.assertEqual(screenshots.picture_saves_in_flight("\n".join([ready, began, copied, started, exited])),
                         {"capture 3"})
        self.assertEqual(
            screenshots.picture_saves_in_flight("\n".join([ready, began, copied, started, exited, ended])), set())

    def test_typed_key_uses_the_acknowledged_physical_path(self) -> None:
        guest = self.fake_guest()
        guest.input_state_follower = object()
        with (
            mock.patch.object(guest, "hmp") as hmp,
            mock.patch.object(
                keyboard, "press_key_chord_after_guest_acknowledges"
            ) as acknowledged,
        ):
            vm_test.press_key(guest, "3")

        hmp.assert_not_called()
        acknowledged.assert_called_once_with(guest, ["3"])

    def test_desktop_worker_probe_follows_snapshots_and_requires_one_child(self) -> None:
        initial = "/home/seedtest/.local/share/seeddesk/runtime/artifact/seeddesk-desktop"
        snapshot = "/home/seedtest/.local/share/seeddesk/runtime/artifact/generation-snapshots/fixture/seeddesk-desktop"
        for workers, expected in [
            ({201: initial}, 201),
            ({202: snapshot}, 202),
            ({}, None),
            ({201: initial, 202: snapshot}, None),
        ]:
            with self.subTest(workers=workers), tempfile.TemporaryDirectory() as directory:
                proc = Path(directory) / "proc"
                children = proc / "100/task/100/children"
                children.parent.mkdir(parents=True)
                atomic_file.write_text(children, " ".join(map(str, [*workers, 203])))
                # An unrelated child and a matching grandchild must never
                # substitute for the desktop worker owned by this broker.
                for pid, executable in {
                    **workers, 203: "/opt/seeddesk/seeddesk-desktop", 204: initial,
                }.items():
                    (proc / str(pid)).mkdir(parents=True, exist_ok=True)
                    (proc / str(pid) / "exe").symlink_to(executable)

                def ssh(command, check=True):
                    # Execute the real guest probe against a proc fixture;
                    # only its filesystem root and privilege prefix differ.
                    command = command.replace("/proc/", shlex.quote(str(proc)) + "/")
                    command = command.replace("sudo ", "")
                    return subprocess.run(
                        ["/bin/sh", "-c", command], capture_output=True,
                        text=True, check=check,
                    )

                guest = ssh_guest(ssh)
                if expected is None:
                    with self.assertRaisesRegex(
                        RuntimeError, "exactly one identifiable worker"
                    ):
                        desktop_process.desktop_worker_pid(guest, 100)
                else:
                    self.assertEqual(
                        desktop_process.desktop_worker_pid(guest, 100), expected
                    )

    def test_portal_exit_resolves_the_broker_tracked_seedterm_launch(self) -> None:
        guest = mock.Mock()
        connected = journal_line(
            "wayland_client_connected",
            pid=2357,
            application_id='Some("seedterm")',
            launch_pid="Some(2352)",
            span={"pid": 1720},
        )
        journal = (
            journal_line(
                "application_process_started",
                application_id="seedterm",
                pid=2352,
                span={"pid": 1720},
            )
            + "\n"
            + connected
            + "\n"
        )
        with mock.patch.object(capture_portals, "journal_snapshot", return_value=journal):
            launch = capture_portals.broker_tracked_launch_for_client(
                guest, 2357, "seedterm"
            )

        self.assertEqual(launch, 2352)
        guest.ssh.assert_not_called()

        mismatched = (
            journal_line(
                "application_process_started",
                application_id="seedterm",
                pid=9999,
                span={"pid": 1720},
            )
            + "\n"
            + connected
            + "\n"
        )
        with (
            mock.patch.object(capture_portals, "journal_snapshot", return_value=mismatched),
            self.assertRaisesRegex(RuntimeError, "no broker-tracked launch identity"),
        ):
            capture_portals.broker_tracked_launch_for_client(guest, 2357, "seedterm")

    @staticmethod
    def _surveyed_guest(survey, recorded=None):

        def ssh(command, check=True):
            if recorded is not None:
                recorded.append(command)
            return completed(survey)

        return ssh_guest(ssh)

    def test_application_bus_address_ignores_a_reload_identity_probe(self) -> None:
        """Covers `reload-vt`: brief build-identity probes match the app pattern, are newer than the
        real launch, carry no private bus, and exit before a second command can read
        `/proc/<pid>/environ`.
        """
        recorded = []
        guest = self._surveyed_guest(
            "9871 94815 \n"
            "4102 91200 unix:path=/run/user/1000/seeddesk/bus/3-seedterm\n",
            recorded,
        )

        address = portals.application_bus_address(guest, "/app-seedterm( |$)")

        self.assertEqual(address, "unix:path=/run/user/1000/seeddesk/bus/3-seedterm")
        self.assertEqual(len(recorded), 1)
        self.assertIn("pgrep -U seedtest -f", recorded[0])
        self.assertIn("/proc/$pid/environ", recorded[0])
        self.assertNotIn("pgrep -n", recorded[0])

    def test_application_bus_address_takes_the_newest_launch_on_a_bus(self) -> None:
        guest = self._surveyed_guest(
            "4102 91200 unix:path=/run/user/1000/seeddesk/bus/3-seedterm\n"
            "8140 93044 unix:path=/run/user/1000/seeddesk/bus/7-seedterm\n"
            "8210 92008 unix:path=/run/user/1000/seeddesk/bus/5-seedterm\n"
        )

        self.assertEqual(
            portals.application_bus_address(guest, "/app-seedterm( |$)"),
            "unix:path=/run/user/1000/seeddesk/bus/7-seedterm",
        )

    def test_application_bus_address_names_what_it_found_when_none_is_a_launch(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "no launched process matched"):
            portals.application_bus_address(self._surveyed_guest(""), "/app-seedterm( |$)")

        with self.assertRaisesRegex(
            RuntimeError, "never entered its private bus"
        ) as refused:
            portals.application_bus_address(
                self._surveyed_guest("9871 94815 \n9874 94816 \n"),
                "/app-seedterm( |$)",
            )
        self.assertIn("none of the 2 processes", str(refused.exception))

    def test_one_exact_process_bus_address_names_a_process_that_ended(self) -> None:
        guest = ssh_guest(returncode=1)

        with self.assertRaisesRegex(
            RuntimeError, "process 11041 was gone before its private bus address"
        ):
            portals.process_bus_address(guest, 11041)

    def test_seedterm_launch_tree_excludes_the_privileged_runner(self) -> None:
        process_table = """\
2094 1784 runuser
2098 2094 session-bus-hol
2099 2098 dbus-daemon
2101 2098 app-seedterm
2102 2101 bash
2200 1784 unrelated
"""

        self.assertEqual(
            shell_session.seedterm_launch_processes(process_table, ["2101"]),
            {"2098", "2099", "2101", "2102"},
        )
        process_pattern = re.compile(visual_constants.SEEDTERM_PROCESS_PATTERN)
        self.assertIsNotNone(
            process_pattern.search(
                "/var/lib/seeddesk/artifact/active-applications/app-seedterm"
            )
        )
        self.assertIsNone(
            process_pattern.search(
                "/usr/sbin/runuser --user seedtest -- /usr/bin/env -i "
                "XDG_RUNTIME_DIR=/run/seeddesk/applications/1-seedterm "
                "/var/lib/seeddesk/artifact/active-applications/app-seedterm"
            )
        )

    def test_installed_launch_runtime_is_exact_and_shared_by_its_own_tree(self):
        root = locations.resolve("SPAWNER_LAUNCH_DIRECTORY")
        runtime = "/run/seeddesk/launches/1f"
        for invalid in (root + "/123/runtime", runtime + "/other", runtime + "/",
                        runtime + "/../r", "/run/user/1000", "/run/seeddesk-spawner/r",
                        "/run/seeddesk/launches/", "/run/seeddesk/launches/1F",
                        "/run/seeddesk/launches/" + "1" * 17,
                        "/run/seeddesk/applications/123-seedterm"):
            with self.subTest(path=invalid):
                self.assertFalse(shell_session.private_launch_runtime(invalid))
        self.assertTrue(shell_session.private_launch_runtime(runtime))
        table = "2098 1000 holder\n2099 2098 bus\n2101 2098 app-seedterm\n2102 2101 bash\n"
        def guest_for(foreign):
            def ssh(command, **_kwargs):
                if command.startswith("pgrep"):
                    output = "2101"
                elif command.startswith("ps "):
                    output = table
                elif "stat -Lc" in command:
                    pid = re.search(r"/proc/(\d+)/root", command)[1]
                    output = "5 11" if foreign and pid == "2099" else "5 10"
                else:
                    pid = re.search(r"/proc/(\d+)/environ", command)[1]
                    output = runtime
                return completed(output)
            return ssh_guest(ssh)
        shell_session.verify_every_process_of_a_launch_names_the_application_it_belongs_to(guest_for(False))
        with self.assertRaisesRegex(RuntimeError, "rather than that launch's own"):
            shell_session.verify_every_process_of_a_launch_names_the_application_it_belongs_to(guest_for(True))

    @staticmethod
    def _reconfirmation_fixture(
        label: str,
        role: str,
        source_file: str,
        *,
        application_id: str,
        window: int | None = None,
        desktop_ancestors: int = 0,
    ) -> tuple[dict, dict, dict]:
        node = {
            "label": label,
            "role": role,
            "sources": [{"file": source_file}],
            "region": {"spans": [{"x": 1, "y": 2, "width": 3, "height": 4}]},
            "provider_window": window,
            "provider_build_id": "fixture-build",
        }
        control = {key: value for key, value in node.items() if not key.startswith("provider_")}
        control["interactive"] = True
        selection = {
            "window": window,
            "inspection": {
                "application_id": application_id,
                "build_id": "fixture-build",
                "desktop_ancestors": desktop_ancestors,
                "nodes": [control],
            },
        }
        return node, control, selection

    def test_inventory_reconfirmation_respects_the_shell_application_boundary(self) -> None:
        node, control, selection = self._reconfirmation_fixture(
            "Print", "button", "fixture.rs", application_id="seeddesk-desktop", desktop_ancestors=1
        )
        self.assertTrue(interactive.inventory_selection_matches("seeddesk-desktop", node, selection))
        for key, changed in (("label", "Cancel"), ("sources", []), ("region", {})):
            self.assertFalse(interactive.inventory_selection_matches(
                "seeddesk-desktop", node | {key: changed}, selection))
        self.assertFalse(interactive.inventory_selection_matches(
            "seeddesk-desktop", node | {"provider_build_id": "different-build"}, selection))
        # An application's outer shell context can look exactly like its own
        # button, but only the application's portion may reconfirm that button.
        node["provider_window"] = selection["window"] = 42
        selection["inspection"]["application_id"] = "fixture-app"
        self.assertFalse(interactive.inventory_selection_matches("fixture-app", node, selection))
        selection["inspection"]["nodes"].append(control)
        self.assertTrue(interactive.inventory_selection_matches("fixture-app", node, selection))
        self.assertFalse(interactive.inventory_selection_matches("another-app", node, selection))
        self.assertFalse(interactive.inventory_selection_matches(
            "fixture-app", node | {"provider_window": 43}, selection))

    def test_a_refused_reconfirmation_says_what_disagreed(self) -> None:
        # desktop/printing: a press was refused 450 times because
        # the pick and the inventory named the row's sources differently, and
        # nothing said which of the compared fields it was.
        node, control, selection = self._reconfirmation_fixture(
            "Printers", "navigation_item", "pane.rs", application_id="settings", window=42
        )
        self.assertIsNone(interactive.inventory_selection_mismatch("settings", node, selection))
        moved = node | {"sources": [{"file": "sidebar.rs"}]}
        self.assertFalse(interactive.inventory_selection_matches("settings", moved, selection))
        self.assertEqual(interactive.inventory_selection_mismatch("settings", moved, selection),
                         'sources is [{"file": "pane.rs"}] in the pick but [{"file": "sidebar.rs"}] '
                         "in the inventory")
        self.assertEqual(interactive.inventory_selection_mismatch(
            "settings", node | {"provider_window": 43}, selection),
            "it came from settings window 42 build fixture-build, not settings window 43 build fixture-build")
        inert = {**selection, "inspection": {**selection["inspection"],
                                             "nodes": [control | {"interactive": False}]}}
        self.assertEqual(interactive.inventory_selection_mismatch("settings", node, inert),
                         "it named no interactive control")

    def test_a_torn_inventory_is_collected_again_until_the_set_settles(self) -> None:
        answers = [
            completed(
                returncode=1,
                stderr=(
                    "SeedDesk controller failed: broker refused semantic UI inventory: "
                    "semantic UI inventory was rejected: "
                    f"{interactive.INVENTORY_COLLECTION_RACE}\n"
                ),
            ),
            completed(stdout=json.dumps({"sources": []})),
        ]
        guest = ssh_guest(mock.Mock(side_effect=answers))
        with mock.patch.object(interactive.time, "sleep"):
            self.assertEqual(interactive.semantic_ui_inventory(guest), {"sources": []})
        self.assertEqual(guest.ssh.call_count, 2, "the torn snapshot was collected again")

    def test_any_other_inventory_refusal_still_fails_on_the_first_answer(self) -> None:
        for stderr in (
            "SeedDesk controller failed: broker refused semantic UI inventory: "
            "the active desktop generation could not collect semantic UI inventory\n",
            "",
        ):
            with self.subTest(stderr=stderr):
                guest = ssh_guest(returncode=1, stderr=stderr)
                with mock.patch.object(interactive.time, "sleep"):
                    with self.assertRaisesRegex(RuntimeError, "no JSON snapshot in 1 collection"):
                        interactive.semantic_ui_inventory(guest)
                self.assertEqual(guest.ssh.call_count, 1)

    def test_a_torn_inventory_that_never_settles_gives_up_on_its_deadline(self) -> None:
        guest = ssh_guest(
            returncode=1, stderr=f"broker refused: {interactive.INVENTORY_COLLECTION_RACE}\n"
        )
        with (
            VirtualClock().patch_time(interactive),
            mock.patch.object(interactive, "dilated", lambda seconds: seconds),
        ):
            with self.assertRaisesRegex(RuntimeError, "no JSON snapshot in "):
                interactive.semantic_ui_inventory(guest, deadline_seconds=1.0)
        self.assertGreater(guest.ssh.call_count, 1)
        self.assertLess(guest.ssh.call_count, 20)

    def test_an_unanswered_collection_is_repeated_until_the_generation_answers(self) -> None:
        """After a render-scale change on a starved guest, an inventory read past the CLI's 10s
        bound leaves a pending request that makes the next read report busy; both must retry within
        one wait.
        """
        answers = [
            completed(returncode=interactive.TIMEOUT_EXIT_STATUS),
            completed(
                returncode=1,
                stderr=(
                    "SeedDesk controller failed: broker refused semantic UI inventory: "
                    f"{interactive.INVENTORY_COLLECTION_BUSY}\n"
                ),
            ),
            completed(stdout=json.dumps({"sources": []})),
        ]
        guest = ssh_guest(mock.Mock(side_effect=answers))
        with (
            mock.patch.object(interactive.time, "sleep"),
            mock.patch.object(interactive, "dilated", lambda seconds: seconds * 2.5),
        ):
            self.assertEqual(interactive.semantic_ui_inventory(guest), {"sources": []})
        self.assertEqual(guest.ssh.call_count, 3)
        self.assertEqual(
            guest.ssh.call_args_list[0].args[0],
            "timeout 25 /opt/seeddesk/seeddeskctl ui-inventory",
            "one call's bound stretches with host contention like the deadline it sits under",
        )

    def test_a_generation_that_never_answers_names_the_wait_it_lost(self) -> None:
        guest = ssh_guest(returncode=interactive.TIMEOUT_EXIT_STATUS)
        with (
            VirtualClock().patch_time(interactive),
            mock.patch.object(interactive, "dilated", lambda seconds: seconds),
        ):
            with self.assertRaisesRegex(
                RuntimeError, "did not answer within the 10 second call bound"
            ):
                interactive.semantic_ui_inventory(guest, deadline_seconds=1.0)
        self.assertGreater(guest.ssh.call_count, 1)

    def _vt_chord_guest(self, *, acknowledged, wait, qmp_side_effect=None):
        guest = self.fake_guest()
        follower = mock.Mock()
        guest.input_state_follower = follower
        if callable(acknowledged):
            follower.acknowledged_state.side_effect = acknowledged
        else:
            follower.acknowledged_state.return_value = acknowledged
        follower.transition_cursor.return_value = 10
        if callable(wait) or isinstance(wait, list):
            follower.wait_for_transition.side_effect = wait
        else:
            follower.wait_for_transition.return_value = wait
        guest.qmp_many = (
            mock.Mock(side_effect=qmp_side_effect)
            if qmp_side_effect is not None
            else mock.Mock(return_value=[{"return": {}}, {"return": {}}])
        )
        return guest, follower

    def _acknowledged_key_guest(self, *, wait_result=(True, True), mock_hmp: bool = False):
        guest = self.fake_guest()
        guest.input_state_follower = object()
        if mock_hmp:
            guest.hmp = mock.Mock()
        guest.qmp = mock.Mock(return_value={})
        guest.wait_for_input_state = mock.Mock(return_value=wait_result)
        return guest

    def test_a_vt_chord_is_waited_out_on_the_guest_state_not_on_a_duration(
        self,
    ) -> None:
        clock = VirtualClock()
        sequences = iter((13, 11, 12, 16, 15, 14))

        def edge(_code, _held, _cursor, _seconds):
            clock.sleep(1)
            return True, next(sequences)

        def dispatch(commands, **_kwargs):
            follower.transition_cursor.assert_called_once_with()
            self.assertEqual(follower.acknowledged_state.call_count, 3)
            return [{"return": {}} for _ in commands]

        guest, follower = self._vt_chord_guest(
            acknowledged=(True, False), wait=edge, qmp_side_effect=dispatch
        )
        with (
            mock.patch.object(vm_test.time, "sleep") as slept,
            mock.patch.object(keyboard.time, "monotonic", clock.monotonic),
        ):
            vm_test.switch_display_vt(guest, "ctrl-alt-f9")

        guest.qmp_many.assert_called_once_with(
            [
                (
                    "input-send-event",
                    {
                        "events": [
                            {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": "ctrl"}}},
                            {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": "alt"}}},
                            {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": "f9"}}},
                        ]
                    },
                ),
                (
                    "input-send-event",
                    {
                        "events": [
                            {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": "f9"}}},
                            {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": "alt"}}},
                            {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": "ctrl"}}},
                        ]
                    },
                ),
            ],
            _profile_category="input_action",
        )
        slept.assert_not_called()
        # Sibling press edges can arrive in either order; every release must
        # follow the last press, with one budget shared by all six waits.
        self.assertEqual(
            follower.wait_for_transition.call_args_list,
            [
                mock.call(29, True, 10, vm_test.ACTION_OUTCOME_TIMEOUT),
                mock.call(56, True, 10, vm_test.ACTION_OUTCOME_TIMEOUT - 1),
                mock.call(67, True, 10, vm_test.ACTION_OUTCOME_TIMEOUT - 2),
                mock.call(67, False, 13, vm_test.ACTION_OUTCOME_TIMEOUT - 3),
                mock.call(56, False, 13, vm_test.ACTION_OUTCOME_TIMEOUT - 4),
                mock.call(29, False, 13, vm_test.ACTION_OUTCOME_TIMEOUT - 5),
            ],
        )

    def test_a_vt_chord_whose_modifier_is_still_held_is_named_as_that(
        self,
    ) -> None:
        guest, follower = self._vt_chord_guest(acknowledged=(True, True), wait=(True, None))

        with mock.patch.object(vm_test.time, "sleep"):
            with self.assertRaises(Exception) as raised:
                vm_test.switch_display_vt(guest, "ctrl-alt-f9")

        self.assertIn("still held f9", str(raised.exception))
        self.assertEqual(follower.wait_for_transition.call_args.args[:3], (67, False, 10))

    def test_a_vt_chord_cannot_use_stale_released_levels_as_its_fence(self) -> None:
        guest = self.fake_guest()
        follower = vm_test.InputStateFollower(
            None, vm_test.TransportMetrics(), Path("unused")
        )
        follower._states = {code: (True, False) for code in (29, 56, 67)}
        follower._key_sequence = 3
        follower._key_occurrences = {(code, False): 3 for code in (29, 56, 67)}
        guest.input_state_follower = follower
        guest.qmp_many = mock.Mock(return_value=[{"return": {}}, {"return": {}}])
        # No new edges arrive. The old level-based fence returned immediately
        # from this exact starting state, even when the whole chord was queued.
        with mock.patch.object(vm_test.time, "sleep"):
            with self.assertRaisesRegex(Exception, "never reported the queued ctrl press"):
                vm_test.switch_display_vt(guest, "ctrl-alt-f9", deadline_seconds=0)

    def test_a_vt_chord_never_requires_a_press_edge_on_an_already_held_key(self) -> None:
        guest, follower = self._vt_chord_guest(
            acknowledged=lambda code: (True, code == 29),
            wait=[(True, 11), (True, 12), (True, 13), (True, 14), (True, 15)],
        )
        with mock.patch.object(vm_test.time, "sleep"):
            vm_test.switch_display_vt(guest, "ctrl-alt-f9")
        self.assertEqual(
            [call.args[:3] for call in follower.wait_for_transition.call_args_list],
            [(56, True, 10), (67, True, 10),
             (67, False, 12), (56, False, 12), (29, False, 12)],
        )

    def test_a_vt_chord_keeps_the_unavailable_and_unmapped_key_fallbacks(self) -> None:
        guest, follower = self._vt_chord_guest(acknowledged=None, wait=(False, None))
        with mock.patch.object(vm_test.time, "sleep"):
            vm_test.switch_display_vt(guest, "ctrl-alt-f9-unmapped")
        self.assertEqual(
            [call.args[:3] for call in follower.wait_for_transition.call_args_list],
            [(67, False, 10), (56, False, 10), (29, False, 10)],
        )

    def test_a_vt_chord_requires_nothing_of_an_observer_that_is_not_running(
        self,
    ) -> None:
        guest = self.fake_guest()
        guest.input_state_follower = None
        guest.qmp_many = mock.Mock(return_value=[{"return": {}}, {"return": {}}])
        guest.wait_for_input_state = mock.Mock()

        with mock.patch.object(vm_test.time, "sleep") as slept:
            vm_test.switch_display_vt(guest, "ctrl-alt-f9")

        guest.wait_for_input_state.assert_not_called()
        guest.qmp_many.assert_called_once()
        slept.assert_not_called()

    def test_a_held_key_starts_its_duration_after_linux_samples_the_press(
        self,
    ) -> None:
        guest = self._acknowledged_key_guest(mock_hmp=True)
        sampled: list[tuple[float, set[str]]] = []

        with mock.patch.object(
            vm_test.time,
            "sleep",
            side_effect=lambda seconds: sampled.append(
                (seconds, set(guest.held_keys))
            ),
        ):
            vm_test.hold_key(guest, "backspace", 1.56)

        guest.hmp.assert_not_called()
        self.assertEqual(sampled, [(1.56, {"backspace"})])
        self.assertEqual(
            guest.wait_for_input_state.call_args_list,
            [
                mock.call(14, False, keyboard.INPUT_STATE_EARLY_RETRY_SECONDS),
                mock.call(14, True, keyboard.INPUT_STATE_EARLY_RETRY_SECONDS),
                mock.call(14, False, keyboard.INPUT_STATE_EARLY_RETRY_SECONDS),
            ],
        )
        self.assertEqual(
            [
                call.args[1]["events"][0]["data"]["down"]
                for call in guest.qmp.call_args_list
            ],
            [False, True, False],
        )
        self.assertEqual(guest.held_keys, set())

    def test_an_immediately_acknowledged_held_keyboard_state_is_not_resubmitted(
        self,
    ) -> None:
        guest = self._acknowledged_key_guest()

        keyboard.send_key_transition_after_guest_acknowledges(
            guest,
            "right",
            106,
            True,
        )

        self.assertEqual(
            key_transitions(guest.qmp),
            [("right", True)],
        )
        self.assertEqual(
            guest.wait_for_input_state.call_args_list,
            [
                mock.call(
                    106, True, keyboard.INPUT_STATE_EARLY_RETRY_SECONDS
                )
            ],
        )
        self.assertEqual(guest.held_keys, {"right"})

    def test_a_persistently_stalled_held_keyboard_state_is_refused_after_one_retry(
        self,
    ) -> None:
        guest = self._acknowledged_key_guest(wait_result=(True, False))

        with (
            mock.patch("builtins.print"),
            self.assertRaisesRegex(
                RuntimeError, "within 10 seconds after 2 attempt"
            ),
        ):
            keyboard.send_key_transition_after_guest_acknowledges(
                guest,
                "right",
                106,
                True,
            )

        self.assertEqual(
            key_transitions(guest.qmp),
            [("right", True), ("right", True), ("right", False)],
        )
        self.assertEqual(
            guest.wait_for_input_state.call_args_list,
            [
                mock.call(
                    106, True, keyboard.INPUT_STATE_EARLY_RETRY_SECONDS
                ),
                mock.call(
                    106,
                    True,
                    10.0 - keyboard.INPUT_STATE_EARLY_RETRY_SECONDS,
                ),
            ],
        )
        self.assertEqual(guest.held_keys, set())

    def test_a_delayed_short_press_observation_cannot_turn_into_key_repeat(
        self,
    ) -> None:
        clock = VirtualClock()
        guest = self.fake_guest()
        events: list[tuple[str, bool, float, bool | None]] = []

        class Follower:
            def transition_cursor(self) -> int:
                return 0

            def wait_for_transition(
                self,
                _code: int,
                held: bool,
                _after: int,
                _seconds: float,
            ) -> tuple[bool, int]:
                if held:
                    clock.sleep(1.0)
                events.append(("wait", held, clock.now, True))
                return True, 1 if held else 2

        guest.input_state_follower = Follower()

        def qmp(_execute: str, arguments: dict[str, object]) -> dict[str, object]:
            for event in arguments["events"]:
                held = event["data"]["down"]
                events.append(("send", held, clock.now, None))
            return {}

        guest.qmp = mock.Mock(side_effect=qmp)
        guest.wait_for_input_state = mock.Mock(return_value=(True, True))

        def qmp_many(commands, **_kwargs):
            return [qmp(execute, arguments) for execute, arguments in commands]

        guest.qmp_many = mock.Mock(side_effect=qmp_many)

        with (
            mock.patch.object(keyboard.time, "monotonic", clock.monotonic),
            mock.patch("builtins.print"),
        ):
            keyboard.press_key_chord_after_guest_acknowledges(guest, ["l"])

        self.assertEqual(
            key_transitions(guest.qmp),
            [("l", False)],
        )
        release = [
            event for event in events if event[0] == "send" and not event[1]
        ][-1]
        delayed_press = [
            event
            for event in events
            if event[0] == "wait" and event[1] and event[3]
        ][0]
        self.assertLess(
            release[2],
            visual_constants.KEY_REPEAT_DELAY_SECONDS,
            "the physical release must precede repeat even when its down edge "
            "is confirmed later",
        )
        self.assertLess(events.index(release), events.index(delayed_press))
        guest.qmp_many.assert_called_once()
        self.assertEqual(guest.held_keys, set())

    def test_a_held_key_uses_qmp_transitions_before_the_observer(
        self,
    ) -> None:
        guest = self.fake_guest()
        guest.input_state_follower = None
        guest.qmp = mock.Mock(return_value={"return": {}})

        with mock.patch.object(vm_test.time, "sleep") as sleep:
            vm_test.hold_key(guest, "backspace", 1.56)

        self.assertEqual(
            key_transitions(guest.qmp),
            [("backspace", True), ("backspace", False)],
        )
        sleep.assert_called_once_with(1.56)
        self.assertEqual(guest.held_keys, set())

    def test_a_press_beside_a_held_key_stays_on_qmp(self) -> None:
        guest = self.fake_guest()
        with self._record_qmp_keys(guest) as (recorded, hmp):
            vm_test.press_key(guest, "u")
            vm_test.send_key_transition(guest, "ctrl", True)
            vm_test.press_key(guest, "u")
            vm_test.send_key_transition(guest, "ctrl", False)

        self.assertEqual(hmp.call_args_list, [])
        self.assertEqual(
            recorded,
            [("u", True), ("u", False), ("ctrl", True), ("u", True), ("u", False), ("ctrl", False)],
        )
        self.assertEqual(guest.held_keys, set())

    def test_a_chord_beside_a_held_key_never_takes_that_key_up(self) -> None:
        """Pressing and releasing an already-held modifier would end the caller's hold early in the
        guest, so held keys must stay untouched.
        """
        guest = self.fake_guest()
        with self._record_qmp_keys(guest) as (recorded, hmp):
            vm_test.send_key_transition(guest, "shift", True)
            vm_test.press_key(guest, "shift-1")
            vm_test.press_key(guest, "ctrl-a")

        self.assertEqual(hmp.call_args_list, [])
        self.assertEqual(
            recorded,
            [
                ("shift", True),
                ("1", True),
                ("1", False),
                ("ctrl", True),
                ("a", True),
                ("a", False),
                ("ctrl", False),
            ],
        )
        self.assertEqual(guest.held_keys, {"shift"})

    def test_a_non_ascii_scalar_sends_its_held_prefix_on_one_path(self) -> None:
        guest = self.fake_guest()
        with self._record_qmp_keys(guest) as (recorded, hmp):
            vm_test.type_text(guest, "\u00fc")

        self.assertEqual(hmp.call_args_list, [])
        self.assertEqual(
            recorded,
            [
                ("ctrl", True),
                ("shift", True),
                ("u", True),
                ("u", False),
                ("shift", False),
                ("ctrl", False),
                ("f", True),
                ("f", False),
                ("c", True),
                ("c", False),
                ("ret", True),
                ("ret", False),
            ],
        )
        self.assertEqual(guest.held_keys, set())

    def test_a_graphics_failure_retains_the_screen_it_was_standing_on(self) -> None:
        """Most checks read no frames, so a failure would leave none at all."""

        for mode, dumped in (
            (
                "mutator",
                ["failure-display0.ppm", f"failure-display1.ppm {vm_test.SECOND_DISPLAY_DEVICE}"],
            ),
            ("vkms", []),
        ):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as work:
                guest = self.fake_guest()
                guest.work = Path(work)
                guest.args = argparse.Namespace(mode=mode)
                guest.process = mock.Mock(**{"poll.return_value": None})
                with (
                    mock.patch.object(guest, "ssh", return_value=completed(args=["ssh"])),
                    mock.patch.object(guest, "hmp") as hmp,
                ):
                    guest.capture_failure()

                self.assertEqual(
                    [call.args[0] for call in hmp.call_args_list],
                    [f"screendump {Path(work) / leaf}" for leaf in dumped],
                )
                self.assertTrue((Path(work) / "journal.txt").is_file())
                self.assertTrue(
                    (Path(work) / "target-vt-occupants.txt").is_file()
                )
                self.assertTrue(
                    (Path(work) / "host-desktop-after-failure.txt").is_file()
                )

    def test_screendump_waits_for_the_acknowledged_ppm_write_to_finish(self) -> None:
        complete = b"P6\n2 1\n255\n" + b"\0" * 6
        frame = self._temp_dir() / "frame.ppm"
        atomic_file.write_bytes(frame, complete[:-2])
        clock = VirtualClock()

        def finish(seconds: float) -> None:
            clock.sleep(seconds)
            atomic_file.write_bytes(frame, complete)

        ready = vm_test.wait_for_complete_screendump(
            frame,
            seconds=1.0,
            clock=vm_test.Clock(clock.monotonic, finish),
        )

        self.assertTrue(ready)
        self.assertEqual(clock.pauses, [vm_test.SCREENDUMP_READY_POLL_SECONDS])

    def test_screendump_completion_has_a_bounded_missing_file_deadline(self) -> None:
        frame = self._temp_dir() / "missing.ppm"
        clock = VirtualClock()
        ready = vm_test.wait_for_complete_screendump(
            frame, seconds=1.0, clock=clock.timing()
        )

        self.assertFalse(ready)
        self.assertEqual(clock.now, 1.0)

    def test_hmp_screendump_discards_a_stale_frame_before_requesting_one(self) -> None:
        complete = b"P6\n2 1\n255\n" + b"\0" * 6
        frame = self._temp_dir() / "frame with spaces.ppm"
        atomic_file.write_bytes(frame, complete)
        guest = self.fake_guest()
        guest.transport_metrics = vm_test.TransportMetrics()

        def capture(
            execute: str,
            arguments: dict[str, object],
            *,
            _profile_category: str | None = None,
        ) -> dict[str, object]:
            self.assertEqual(execute, "human-monitor-command")
            self.assertEqual(_profile_category, "command_execution")
            self.assertEqual(
                arguments, {"command-line": f"screendump '{frame}' display0"}
            )
            self.assertFalse(frame.exists())
            atomic_file.write_bytes(frame, complete)
            return {"return": {}}

        with mock.patch.object(guest, "qmp", side_effect=capture) as qmp:
            guest.hmp(f"screendump '{frame}' display0")

        qmp.assert_called_once()
        self.assertEqual(guest.transport_metrics.hmp_commands, 1)

    def test_hmp_waits_for_the_screendump_file_qemu_acknowledged(self) -> None:
        """A monitor reply can precede the display worker's completed PPM."""
        frame = self._temp_dir() / "delayed.ppm"
        stale = b"P6\n1 1\n255\n\x00\x00\x00"
        current = b"P6\n1 1\n255\n\x01\x02\x03"
        atomic_file.write_bytes(frame, stale)
        clock = VirtualClock()

        def finish_after_the_monitor_answers(seconds: float) -> None:
            clock.sleep(seconds)
            atomic_file.write_bytes(frame, current)

        guest = self.fake_guest()
        guest.transport_metrics = vm_test.TransportMetrics()
        qmp = mock.Mock(return_value={"return": ""})
        with (
            mock.patch.object(guest, "qmp", qmp),
            mock.patch.object(
                guest_lifecycle,
                "SYSTEM_CLOCK",
                vm_test.Clock(clock.monotonic, finish_after_the_monitor_answers),
            ),
        ):
            guest.hmp(f"screendump {frame}")

        qmp.assert_called_once_with(
            "human-monitor-command",
            {"command-line": f"screendump {frame}"},
            _profile_category="command_execution",
        )
        self.assertEqual(frame.read_bytes(), current)
        self.assertEqual(clock.pauses, [vm_test.SCREENDUMP_READY_POLL_SECONDS])

    def test_a_screendump_written_late_is_taken_within_the_operations_budget(self) -> None:
        """On loaded servers QEMU's display worker can finish a screendump >10s after monitor ack,
        so only the operation's remaining budget bounds the wait (verified here at 12 virtual
        seconds).
        """
        frame = self._temp_dir() / "late.ppm"
        current = b"P6\n1 1\n255\n\x01\x02\x03"
        clock = VirtualClock()

        def wait(seconds: float) -> None:
            clock.sleep(seconds)
            if clock.now >= 12.0 and not frame.exists():
                atomic_file.write_bytes(frame, current)

        guest = self.fake_guest()
        guest.transport_metrics = vm_test.TransportMetrics()
        paced = vm_test.Clock(clock.monotonic, wait)
        with (
            mock.patch.object(guest, "qmp", mock.Mock(return_value={"return": ""})),
            mock.patch.object(guest_lifecycle, "SYSTEM_CLOCK", paced),
            operation_scope(Deadline.after(114, dilate=False, clock=paced)),
        ):
            guest.hmp(f"screendump {frame}")
        self.assertEqual(frame.read_bytes(), current)
        self.assertLess(clock.now, 13.0, "the completed frame itself ended the wait")

    def test_a_partial_screendump_never_reads_as_ready(self) -> None:
        frame = self._temp_dir() / "partial.ppm"
        atomic_file.write_bytes(frame, b"P6\n2 1\n255\n\x01\x02\x03")
        clock = VirtualClock()

        self.assertFalse(
            vm_test.wait_for_complete_screendump(
                frame, seconds=0.05, clock=clock.timing()
            )
        )
        self.assertEqual(clock.now, 0.05)

    def test_chat_identity_can_be_scoped_to_one_repository_worktree(self) -> None:
        first = "1" * 32
        second = "2" * 32
        journal = (
            "Aug 10 host seeddesk[101]: mutator_chat_created chat=1 backend=codex "
            f"worktree=/tmp/worktrees/SeedDesk/chat-1-{first} "
            f"branch=mutator/{first}/chat-1 base_branch=main\n"
            "Aug 10 host seeddesk[202]: mutator_chat_created chat=1 backend=codex "
            f"worktree=/tmp/worktrees/SeedDesk-reconnect/chat-1-{second} "
            f"branch=mutator/{second}/chat-1 base_branch=main\n"
        )
        self.assertEqual(vm_test.chat_identity(journal, 1, "SeedDesk"), first)
        self.assertEqual(
            vm_test.chat_identity(journal, 1, "SeedDesk-reconnect"), second
        )

    def test_a_chat_another_cases_project_created_earlier_is_not_this_projects_chat(self) -> None:
        # Reproduces a gate history collision where mutator/window-control and mutator/conversation
        # each created chat 1 in separate projects; lookup must resolve only the requested project's
        # chat.
        earlier, own, third = "1" * 32, "2" * 32, "3" * 32
        worktrees = "/home/seedtest/.seeddesk-mutator-worktrees"

        def created(project: str, identity: str, pid: int) -> str:
            return (
                f"Sep 19 08:52:06 seeddesk-cache seeddesk[{pid}]: mutator_chat_created_deferred "
                f"chat=1 identity={identity} backend=codex model=codex:gpt-6-astra "
                f"frontend_pid={pid} worktree={worktrees}/{project}/chat-1-{identity} "
                f"branch=mutator/{identity}/chat-1 base_branch=main base_oid=bba9339b2534\n"
            )

        history = created("WindowControlSeedDesk", earlier, 2084)
        journal = history + created("SeedDesk", own, 38490)
        self.assertEqual(vm_test.chat_identity(journal, 1), own)
        self.assertEqual(vm_test.chat_identity(journal, 1, "WindowControlSeedDesk"), earlier)
        # A chat the default project never announced is still missing, however
        # many other projects announced one with that number ...
        with self.assertRaisesRegex(RuntimeError, "unique branch identity"):
            vm_test.chat_identity(history, 1)
        # ... and one project announcing two is still ambiguous.
        with self.assertRaisesRegex(RuntimeError, "unique branch identity"):
            vm_test.chat_identity(journal + created("SeedDesk", third, 40000), 1)
        # A lookup that names no project means the one a launch opens by default.
        launched = inspect.signature(vm_test.launch_command).parameters["project_root"].default
        self.assertEqual(Path(launched).name, mutator_chat.DEFAULT_PROJECT_NAME)

    def test_chat_creation_matches_named_fields_with_identity_between_them(self) -> None:
        journal = (
            "mutator_chat_created chat=1 identity=0123456789abcdef0123456789abcdef "
            "backend=codex model=codex:gpt-5.6-sol frontend_pid=40 host_pid=41\n"
            "mutator_chat_created chat=1 identity=fedcba9876543210fedcba9876543210 "
            "backend=claude model=claude:claude-opus-5 frontend_pid=40 host_pid=42\n"
            "mutator_chat_created chat=2 backend=codex model=codex:gpt-5.6-sol\n"
        )
        self.assertEqual(
            vm_test.mutator_chat_created_count(
                journal, 1, "codex", "codex:gpt-5.6-sol"
            ),
            1,
        )
        self.assertEqual(
            vm_test.mutator_chat_created_count(
                journal, 1, "claude", "claude:claude-opus-5"
            ),
            1,
        )
        self.assertEqual(
            vm_test.mutator_chat_created_count(
                journal, 1, "codex", "claude:claude-opus-5"
            ),
            0,
        )

    def test_screen_capture_counts_start_after_an_earlier_phase(self) -> None:
        """The journal is read from boot, so a phase must skip earlier copies."""
        portrait = (
            '{"event":"clipboard_capture","output":"card0-Virtual-1",'
            '"held_frame":1,"displays":1,"width":800,"height":1280,"bytes":1}'
        )
        landscape = (
            '{"event":"clipboard_capture","output":"card0-Virtual-1",'
            '"held_frame":2,"displays":1,"width":1280,"height":800,"bytes":2}'
        )
        guest = mock.Mock()

        with mock.patch.object(
            journal_observation,
            "wait_for_journal",
            return_value=(f"{portrait}\n{landscape}\n", True),
        ):
            own = journal_observation.await_screen_captures(guest, 1, since=1)
            everything = journal_observation.await_screen_captures(guest, 1)

        self.assertEqual(own[0]["width"], "1280")
        self.assertEqual(everything[0]["width"], "800")

    def test_process_forest_includes_all_descendants_from_one_sample(self) -> None:
        table = """
            1 0
            20 1
            21 20
            22 20
            23 21
            30 1
            malformed row ignored
            31 x
        """
        self.assertEqual(
            vm_test.parse_process_forest(table, {"20"}),
            {"20", "21", "22", "23"},
        )
        self.assertEqual(
            vm_test.parse_process_forest(table, {"20", "30"}),
            {"20", "21", "22", "23", "30"},
        )
        self.assertEqual(vm_test.parse_process_forest(table, {"999"}), {"999"})

    def test_process_forest_excludes_a_persistent_daemon_and_its_subtree(self) -> None:
        table = """\
20 1 mutator
21 20 mutator-ui
22 20 merge-manager
23 22 merge-worker
24 21 bwrap
25 24 codex
26 20 seeddesk-merge-
27 26 repair-agent
"""
        self.assertEqual(
            vm_test.parse_process_forest(
                table,
                {"20"},
                excluded_command_prefixes=vm_test.MERGE_MANAGER_COMMAND_PREFIXES,
            ),
            {"20", "21", "24", "25"},
        )

    def test_mutator_guardians_exclude_frontends_and_per_chat_hosts(self) -> None:
        table = """
            100 10 mutator /var/lib/seeddesk/artifact/mutator
            101 100 mutator-ui /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-frontend
            102 100 mutator /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-chat-host
            103 102 bwrap bwrap --unshare-all
            200 20 mutator /var/lib/seeddesk/artifact/mutator
            201 200 mutator-ui /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-frontend
            202 200 mutator /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-chat-host
            malformed row
            300 x mutator /var/lib/seeddesk/artifact/mutator
        """
        self.assertEqual(vm_test.parse_mutator_guardians(table), {"100", "200"})

    def test_mutator_guardians_exclude_attached_and_reparented_source_reviews(
        self,
    ) -> None:
        table = """
            100 10 mutator /var/lib/seeddesk/artifact/mutator
            101 100 mutator-ui /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-frontend
            102 101 mutator /var/lib/seeddesk/artifact/mutator --seeddesk-notepad-review
            200 20 mutator /var/lib/seeddesk/artifact/mutator
            201 1 mutator /var/lib/seeddesk/artifact/mutator --seeddesk-notepad-review
        """
        self.assertEqual(vm_test.parse_mutator_guardians(table), {"100", "200"})

    def test_mutator_guardians_exclude_pre_exec_forked_children(self) -> None:
        table = """
            95 100 mutator /var/lib/seeddesk/artifact/mutator
            100 10 mutator /var/lib/seeddesk/artifact/mutator
            101 100 mutator-ui /var/lib/seeddesk/artifact/mutator --seeddesk-mutator-frontend
            105 100 mutator /var/lib/seeddesk/artifact/mutator
            106 100 mutator [mutator]
            200 20 mutator /var/lib/seeddesk/artifact/mutator
            205 200 mutator /var/lib/seeddesk/artifact/mutator
        """
        self.assertEqual(vm_test.parse_mutator_guardians(table), {"100", "200"})

    def test_chat_host_pid_is_scoped_to_identity_guardian_and_latest_epoch(self) -> None:
        identity = "a" * 32
        other = "b" * 32
        journal = (
            f"mutator_chat_host_started chat={identity} guardian_pid=10 host_pid=11 "
            "epoch=11111111-2222-4333-8444-555555555555 "
            "ipc=i-10-0123456789abcdef0123456789abcdef.sock\n"
            f"mutator_chat_host_started chat={other} guardian_pid=10 host_pid=12 "
            "epoch=22222222-3333-4444-8555-666666666666 "
            "ipc=i-10-1123456789abcdef0123456789abcdef.sock\n"
            f"mutator_chat_host_started chat={identity} guardian_pid=20 host_pid=21 "
            "epoch=33333333-4444-4555-8666-777777777777 "
            "ipc=i-20-2123456789abcdef0123456789abcdef.sock\n"
        )
        self.assertEqual(vm_test.mutator_chat_host_pid(journal, identity), "21")
        self.assertEqual(
            vm_test.mutator_chat_host_pid(journal, identity, guardian_pid="10"),
            "11",
        )
        self.assertEqual(
            vm_test.mutator_chat_host_pid(journal, "c" * 32, guardian_pid="10"),
            "",
        )

    def test_prepared_sidecar_can_be_scoped_to_an_isolated_repository(self) -> None:
        identity = "d" * 32
        self.assertEqual(
            vm_test.prepared_sidecar_path(identity),
            f"/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats/{identity}.prepared",
        )
        self.assertEqual(
            vm_test.prepared_sidecar_path(identity, "/tmp/SeedDesk-reconnect"),
            f"/tmp/SeedDesk-reconnect/.git/seeddesk/mutator-chats/{identity}.prepared",
        )

    def run_fake_agent(
        self,
        relative_path: str,
        arguments: list[str],
        messages: list[dict],
        *,
        home: str | None = None,
        status: int = 0,
    ) -> list[dict]:
        # The doubles keep their conversations in the agent state below HOME,
        # exactly as the real CLIs do, so every run is given one of its own
        # instead of writing into the developer's.
        with tempfile.TemporaryDirectory() as disposable:
            state = Path(home or disposable)
            process = subprocess.run(
                [sys.executable, str(vm_test.ROOT / relative_path), *arguments],
                input="".join(json.dumps(message) + "\n" for message in messages),
                env={
                    **os.environ,
                    "HOME": str(state),
                    "SEEDDESK_FAKE_INPUT_LOG": str(state / "mutator-inputs"),
                    fake_provider_timing.TIMING_ENVIRONMENT: (
                        fake_provider_timing.UNIT_IMMEDIATE
                    ),
                    "SEEDDESK_FAKE_ACTIVITY_MARKER": str(
                        state / "provider-activity-command"
                    ),
                },
                text=True,
                capture_output=True,
                timeout=15,
                check=False,
            )
        self.assertEqual(process.returncode, status, process.stderr)
        return [json.loads(line) for line in process.stdout.splitlines()]

    def test_fake_provider_unit_timing_is_explicit_and_confined(self) -> None:
        slept: list[float] = []
        real = fake_provider_timing.ProviderTiming.from_environment(
            {}, sleeper=slept.append
        )
        real.pause(1.5)
        self.assertEqual(slept, [1.5])

        isolated_home = self._temp_dir()
        isolated = {
            "HOME": str(isolated_home),
            fake_provider_timing.INPUT_LOG_ENVIRONMENT: str(isolated_home / "inputs"),
            fake_provider_timing.TIMING_ENVIRONMENT: fake_provider_timing.UNIT_IMMEDIATE,
        }
        immediate = fake_provider_timing.ProviderTiming.from_environment(
            isolated, sleeper=slept.append
        )
        immediate.pause(1.5)
        self.assertEqual(slept, [1.5])
        with self.assertRaisesRegex(ValueError, "cannot be negative"):
            immediate.pause(-0.1)

        with self.assertRaisesRegex(ValueError, "unsupported"):
            fake_provider_timing.ProviderTiming.from_environment(
                {
                    fake_provider_timing.TIMING_ENVIRONMENT: "fast",
                }
            )
        with self.assertRaisesRegex(ValueError, "isolated HOME"):
            fake_provider_timing.ProviderTiming.from_environment(
                {
                    "HOME": "/home/seedtest",
                    fake_provider_timing.TIMING_ENVIRONMENT: (
                        fake_provider_timing.UNIT_IMMEDIATE
                    ),
                }
            )
        with self.assertRaisesRegex(ValueError, "below HOME"):
            fake_provider_timing.ProviderTiming.from_environment(
                {
                    "HOME": "/tmp/one-test",
                    fake_provider_timing.INPUT_LOG_ENVIRONMENT: (
                        "/tmp/another-test/inputs"
                    ),
                    fake_provider_timing.TIMING_ENVIRONMENT: (
                        fake_provider_timing.UNIT_IMMEDIATE
                    ),
                }
            )

    def test_fake_provider_stream_fence_waits_for_and_consumes_release(self) -> None:
        directory = self._temp_dir()
        held = directory / "held"
        release = directory / "release"
        pauses: list[float] = []

        def release_on_first_pause(seconds: float) -> None:
            self.assertTrue(held.is_file())
            self.assertTrue(release.is_file())
            self.assertEqual(release.read_bytes(), b"")
            pauses.append(seconds)
            atomic_file.write_bytes(release, b"x")

        timing = fake_provider_timing.ProviderTiming(release_on_first_pause)
        timing.hold_until_released(held, release)

        self.assertEqual(pauses, [0.05])
        self.assertFalse(held.exists())
        self.assertFalse(release.exists())

        immediate = fake_provider_timing.ProviderTiming(
            lambda _: self.fail("an immediate stream fence slept"),
            immediate=True,
        )
        immediate.hold_until_released(held, release)
        self.assertFalse(held.exists())

    def test_fake_provider_stream_fence_is_never_let_go_by_real_time(self) -> None:
        """The stream fence must hold until explicitly released (never auto-releasing on real time)
        so starved guests still drawing chunk 1 never see a completed answer early.
        """
        directory = self._temp_dir()
        held = directory / "held"
        release = directory / "release"
        now = [0.0]
        pauses: list[float] = []

        def pause_an_hour(seconds: float) -> None:
            self.assertTrue(held.is_file(), "the fence stopped holding")
            pauses.append(seconds)
            now[0] += 3600.0
            if len(pauses) == 100:
                atomic_file.write_bytes(release, b"x")

        timing = fake_provider_timing.ProviderTiming(pause_an_hour)
        with mock.patch.object(
            fake_provider_timing.time, "monotonic", lambda: now[0]
        ):
            timing.hold_until_released(held, release)

        self.assertEqual(len(pauses), 100)
        self.assertFalse(held.exists())
        self.assertFalse(release.exists())

    def _hosted_stream_fixture(self) -> tuple[Path, str, Path, dict[str, object], dict[str, str]]:
        home = self._temp_dir()
        chat = "1" * 32
        control_path = home / ".codex/seeddesk-stream-holds" / chat / "turn-1"
        control_path.mkdir(parents=True)
        request: dict[str, object] = {"version": 1, "owner": "2" * 32, "chat": chat, "turn": 1}
        environment = {"HOME": str(home), "SEEDDESK_MUTATOR_BRANCH": f"mutator/{chat}/chat-1"}
        return home, chat, control_path, request, environment

    def test_hosted_stream_requires_exact_receipts_after_arbitrary_delays(self) -> None:
        home, _chat, control_path, request, base_env = self._hosted_stream_fixture()
        fake_provider_timing._publish_control(control_path / "request.json", request)
        environment = {
            **base_env,
            fake_provider_timing.INPUT_LOG_ENVIRONMENT: str(home / ".codex/inputs"),
            fake_provider_timing.TIMING_ENVIRONMENT: fake_provider_timing.UNIT_IMMEDIATE,
        }
        elapsed = [0.0]
        receipts = []
        # Every field independently rejects a plausible delayed receipt,
        # including a same-number chat, request, provider or earlier phase.
        forgeries = [
            ("version", 2), ("owner", "3" * 32), ("chat", "4" * 32),
            ("turn", 2), ("provider", "5" * 32), ("request_id", 18),
            ("thread", "other-thread"), ("turn_id", "turn-2"),
            ("boundary", "not-this-boundary"), ("nonce", "6" * 32),
            # Python equality alone equates these wrong JSON types.
            ("version", True), ("turn", True), ("request_id", 17.0),
        ]
        calls = [0]
        pending = [None]

        def delayed_observer(_: float) -> None:
            elapsed[0] += 3600
            receipt = json.loads((control_path / "held.json").read_text())
            boundary = fake_provider_timing.STREAM_BOUNDARIES[len(receipts)]
            self.assertEqual(receipt["boundary"], boundary)
            self.assertEqual(receipt["request_id"], 17)
            self.assertEqual(receipt["provider"], "7" * 32)
            if pending[0] is not None:
                identifier, expected = pending[0]
                reply = json.loads((control_path / "reply.json").read_text())
                self.assertEqual(reply["id"], identifier)
                self.assertIs(reply["accepted"], expected)
                self.assertEqual(reply["receipt"], receipt)
            offset = calls[0]
            calls[0] += 1
            candidate = dict(receipt)
            operation = "release"
            accepted = False
            if offset < len(forgeries):
                field, value = forgeries[offset]
                candidate[field] = value
            elif offset == len(forgeries):
                # Positive liveness has no power to release the stream.
                operation = "observe"
                accepted = True
            else:
                self.assertEqual(offset, len(forgeries) + 1)
                accepted = True
            identifier = f"{calls[0] + len(receipts) * 100:032x}"
            fake_provider_timing._publish_control(control_path / "command.json", {
                "id": identifier, "operation": operation, "receipt": candidate,
            })
            pending[0] = (identifier, accepted)

        timing = fake_provider_timing.ProviderTiming.from_environment(
            environment, sleeper=delayed_observer,
        )
        control = fake_provider_timing.ProviderTurnControl.armed(
            "7" * 32, 17, "this-thread", 1,
            environment=environment, timing=timing,
        )
        self.assertIsNotNone(control)
        with mock.patch.object(fake_provider_timing.time, "monotonic", lambda: elapsed[0]):
            for boundary in fake_provider_timing.STREAM_BOUNDARIES:
                calls[0] = 0
                pending[0] = None
                control.hold(boundary)
                self.assertEqual(calls[0], len(forgeries) + 2)
                receipt = json.loads((control_path / "held.json").read_text())
                reply = json.loads((control_path / "reply.json").read_text())
                self.assertTrue(reply["accepted"])
                self.assertEqual(reply["receipt"], receipt)
                receipts.append(receipt)
        self.assertEqual(control.next_boundary, 3)
        self.assertEqual(len({receipt["nonce"] for receipt in receipts}), 3)
        self.assertGreater(elapsed[0], 100_000)

    def test_hosted_stream_arms_only_its_requested_chat_and_turn_and_cancels(self) -> None:
        _home, _chat, control_path, request, environment = self._hosted_stream_fixture()
        request_path = control_path / "request.json"

        def cancel(_: float) -> None:
            request_path.unlink()

        immediate = fake_provider_timing.ProviderTiming(cancel, immediate=True)
        arm = lambda turn=1, env=environment, timing=immediate: fake_provider_timing.ProviderTurnControl.armed(
            "3" * 32, 17, "thread", turn, environment=env, timing=timing,
        )
        self.assertIsNone(arm())
        fake_provider_timing._publish_control(request_path, request)
        self.assertIsNone(arm(2))
        self.assertIsNone(arm(env={**environment, "SEEDDESK_MUTATOR_BRANCH": f"mutator/{'4' * 32}/chat-1"}))
        self.assertIsNone(arm(timing=fake_provider_timing.ProviderTiming(cancel)))
        control = arm()
        with self.assertRaisesRegex(RuntimeError, "owner cancelled"):
            control.hold("turn-accepted")
        self.assertEqual(control.next_boundary, 0)
        self.assertFalse((control_path / "reply.json").exists())
        # Cancellation before provider startup stays explicit. An absent
        # request would incorrectly make the late turn run unheld.
        fake_provider_timing._publish_control(request_path, request)
        fake_provider_timing._publish_control(control_path / "cancelled.json", {"owner": request["owner"]})
        with self.assertRaisesRegex(RuntimeError, "owner cancelled"):
            arm()
        (control_path / "cancelled.json").unlink()
        for field, value in (("turn", 2), ("turn", True), ("version", True), ("turn", 1.0)):
            fake_provider_timing._publish_control(request_path, {**request, field: value})
            with self.assertRaisesRegex(ValueError, "invalid hosted stream allocation"):
                arm()
        atomic_file.write_text(request_path, "x" * 4097)
        with self.assertRaisesRegex(ValueError, "exceeded its bound"):
            arm()

    def test_journal_wait_times_out_on_a_test_owned_clock(self) -> None:
        virtual_clock = VirtualClock()
        guest = ssh_guest(stdout="still waiting")

        # The wait makes its written budget generous; a factor of one states
        # this test's budget exactly.
        with mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0):
            journal, found = vm_test.wait_for_journal(
                guest,
                "still waiting",
                lambda value: "ready" in value,
                0.3,
                clock=virtual_clock.timing(),
            )

        self.assertFalse(found)
        self.assertEqual(journal, "still waiting")
        self.assertAlmostEqual(virtual_clock.now, 0.3)
        # Each pause is clamped to what is left of the budget, so the last
        # look inside it lands on the deadline rather than a whole poll
        # interval short of it.
        self.assertEqual(len(virtual_clock.pauses), 3)
        for pause in virtual_clock.pauses:
            self.assertAlmostEqual(pause, 0.1)
        self.assertEqual(guest.ssh.call_count, 3)

    def test_vt_lifecycle_wait_refreshes_journal_before_reading_active_vt(
        self,
    ) -> None:
        """A slow VT query must not strand an earlier, stale journal read."""
        virtual_clock = VirtualClock()
        baseline = (
            '{"event":"session_paused"}\n'
            '{"event":"session_activated"}\n'
        )
        refreshed = baseline + baseline
        journal_reads = iter([baseline, refreshed])
        calls: list[str] = []

        def ssh(command: str) -> subprocess.CompletedProcess[str]:
            if "journalctl" in command:
                calls.append("journal")
                return completed(next(journal_reads))
            self.assertEqual(command, "cat /sys/class/tty/tty0/active")
            calls.append("active-vt")
            return completed("tty9\n")

        guest = ssh_guest(mock.Mock(side_effect=ssh))
        journal, resumed = vm_test.wait_for_vt9_lifecycle(
            guest,
            baseline,
            1,
            1,
            seconds=0.3,
            clock=virtual_clock.timing(),
        )

        self.assertTrue(resumed)
        self.assertEqual(journal, refreshed)
        self.assertEqual(calls, ["journal", "journal", "active-vt"])

    def test_a_waiting_fake_provider_can_be_cancelled_without_waiting_it_out(
        self,
    ) -> None:
        home = self._temp_dir()
        environment = {
            **os.environ,
            "HOME": str(home),
            fake_provider_timing.INPUT_LOG_ENVIRONMENT: str(home / "mutator-inputs"),
        }
        environment.pop(fake_provider_timing.TIMING_ENVIRONMENT, None)
        process = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "from pathlib import Path; import fake_codex; "
                "fake_codex.STREAM_FENCE_MESSAGES = frozenset({'on'}); "
                "fake_codex.STREAM_FENCE_HELD = Path.home() / 'stream-held'; "
                "fake_codex.STREAM_FENCE_RELEASE = Path.home() / 'stream-release'; "
                "raise SystemExit(fake_codex.main())",
                *self.codex_arguments(),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            env=environment,
            cwd=vm_test.ROOT / "tests/vm",
        )
        try:
            assert process.stdin is not None
            assert process.stdout is not None
            for message in codex_session_messages(
                thread=codex_thread_start(), turns=((3, "on"),)
            ):
                process.stdin.write((json.dumps(message) + "\n").encode())
            process.stdin.flush()

            first_delta = None
            deadline = time.monotonic() + 15.0
            # counted wait: exempt reads at most eight stream items, each awaited by select; it counts items
            for _ in range(8):
                ready, _, _ = select.select(
                    [process.stdout], [], [], max(0.0, deadline - time.monotonic())
                )
                self.assertTrue(ready, "the fake provider produced no stream item")
                message = json.loads(process.stdout.readline().decode())
                if message.get("method") == "item/agentMessage/delta":
                    first_delta = message
                    break
            self.assertIsNotNone(first_delta)
            held = home / "stream-held"
            try:
                directory_watch.await_path(held, seconds=max(0.0, deadline - time.monotonic()))
            except TimeoutError:
                self.fail("the provider did not enter its stream fence")
            ready, _, _ = select.select([process.stdout], [], [], 0)
            self.assertFalse(ready, "the real streaming pause was bypassed")
            self.assertIsNone(process.poll(), "the provider was not still waiting")

            process.terminate()
            process.wait(timeout=15)
            self.assertLess(process.returncode, 0)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=15)
            for stream in (process.stdin, process.stdout, process.stderr):
                if stream is not None:
                    stream.close()

    def claude_arguments(self, session: list[str], preamble: str = MUTATOR_PREAMBLE) -> list[str]:
        instructions = tempfile.NamedTemporaryFile("w", encoding="utf-8")
        self.addCleanup(instructions.close)
        instructions.write(preamble)
        instructions.flush()
        return [
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--strict-mcp-config",
            "--permission-mode",
            "bypassPermissions",
            *session,
            "--append-system-prompt-file",
            instructions.name,
            "--mcp-config",
            self.claude_mcp_configuration(),
        ]

    # SeedDesk declares one MCP server in three CLI spellings; /bin/true suffices because these
    # tests verify CLI invocation and server recording (doubles record if none was passed).
    DECLARED_MCP_COMMAND = "/bin/true"

    @classmethod
    def claude_mcp_configuration(cls) -> str:
        return json.dumps(
            {
                "mcpServers": {
                    "seeddesk_vm": {
                        "type": "stdio",
                        "command": cls.DECLARED_MCP_COMMAND,
                        "args": ["--seeddesk-mutator-vm-bridge"],
                        "env": {"SEEDDESK_MUTATOR_VM_CREDENTIAL": "cafe"},
                    }
                }
            }
        )

    @classmethod
    def codex_arguments(cls, *, extra: list[str] | None = None) -> list[str]:
        return [
            "-c",
            f'mcp_servers.seeddesk_vm.command="{cls.DECLARED_MCP_COMMAND}"',
            "-c",
            'mcp_servers.seeddesk_vm.args=["--seeddesk-mutator-vm-bridge"]',
            "-c",
            'mcp_servers.seeddesk_vm.env={SEEDDESK_MUTATOR_VM_CREDENTIAL = "cafe"}',
            *(extra or []),
            "app-server",
        ]

    def run_fake_codex(
        self, messages: list[dict], *, home: str | Path | None = None, status: int = 0
    ) -> list[dict]:
        return self.run_fake_agent(
            "tests/vm/fake_codex.py",
            self.codex_arguments(),
            messages,
            home=str(home) if home is not None else None,
            status=status,
        )

    def run_fake_claude(
        self,
        session: list[str],
        messages: list[dict],
        *,
        home: str | Path | None = None,
        preamble: str = MUTATOR_PREAMBLE,
        status: int = 0,
    ) -> list[dict]:
        return self.run_fake_agent(
            "tests/vm/fake_claude.py",
            self.claude_arguments(session, preamble=preamble),
            messages,
            home=str(home) if home is not None else None,
            status=status,
        )

    @staticmethod
    def _seed_fake_store(home: Path, relative_dir: str, name: str, content: str = "1\n") -> Path:
        store = home / relative_dir
        private_directories.private_directory(store)
        atomic_file.write_text(store / name, content, encoding="utf-8")
        return store

    def codex_thread(self, request: dict, home: str | Path | None = None) -> dict:
        answered = self.run_fake_codex(codex_session_messages(request), home=home)
        # The answer is the message carrying this request's identifier, not
        # whatever came last: an app server sends notifications of its own
        # around it, and a resumed thread's replayed usage is one of them.
        responses = [
            message
            for message in answered
            if message.get("id") == request["id"] and "method" not in message
        ]
        self.assertEqual(len(responses), 1, answered)
        return responses[0]

    def test_a_usage_reading_needs_no_declared_server_and_starts_no_thread(self) -> None:
        """Codex usage queries start no thread or turn, making them the one invocation legitimately
        omitting an MCP server declaration; thread-starting processes remain required to declare it.
        """

        answered = self.run_fake_agent(
            "tests/vm/fake_codex.py",
            ["app-server"],
            codex_session_messages(
                {"method": "account/rateLimits/read", "id": 2, "params": {}},
                codex_thread_start(request_id=3),
            ),
        )
        limits = next(message for message in answered if message.get("id") == 2)
        self.assertIn("result", limits, answered)
        started = next(message for message in answered if message.get("id") == 3)
        self.assertIn("error", started, answered)
        self.assertIn("seeddesk_vm", started["error"]["message"])

    def test_a_second_output_frame_is_sampled_until_its_update_arrives(self) -> None:
        guest = mock.Mock()
        guest.work = Path("/tmp/test-seeddesk-second-output-settle")
        clock = VirtualClock()
        updates = iter([False, False, True])

        with clock.patch_time(vm_test):
            settled = vm_test.settle_frame(
                guest,
                "snipping-tool-second",
                lambda _frame: next(updates),
                interval=0.1,
                deadline_seconds=1.0,
                device=vm_test.SECOND_DISPLAY_DEVICE,
            )

        self.assertEqual(settled.name, "snipping-tool-second-2.ppm")
        self.assertEqual(
            guest.hmp.call_args_list,
            [
                mock.call(
                    "screendump /tmp/test-seeddesk-second-output-settle/"
                    "snipping-tool-second-0.ppm display1"
                ),
                mock.call(
                    "screendump /tmp/test-seeddesk-second-output-settle/"
                    "snipping-tool-second-1.ppm display1"
                ),
                mock.call(
                    "screendump /tmp/test-seeddesk-second-output-settle/"
                    "snipping-tool-second-2.ppm display1"
                ),
            ],
        )
        # The settle looks again after 50 ms, then on its 0.1 s grid.
        self.assertEqual(clock.pauses, [0.05, 0.05])

    def test_frame_settling_bounds_miss_history_without_skipping_observations(self) -> None:
        for match_at in (50, None):
            with self.subTest(match_at=match_at), tempfile.TemporaryDirectory() as work:
                clock = VirtualClock()
                guest = mock.Mock()
                guest.work = Path(work)
                unrelated = guest.work / "another-observation.ppm"
                atomic_file.write_bytes(unrelated, b"unrelated evidence")
                captured = []
                checked = []

                def capture(command):
                    frame = Path(shlex.split(command)[1])
                    index = len(captured)
                    atomic_file.write_bytes(frame, b"P6\n1 1\n255\n" + bytes([index % 256, 0, 0]))
                    captured.append(frame)

                def matches(frame):
                    index = int(frame.stem.rsplit("-", 1)[1])
                    checked.append(index)
                    self.assertEqual(frame.read_bytes()[-3:], bytes([index % 256, 0, 0]))
                    self.assertLessEqual(
                        len(list(guest.work.glob("bounded-*.ppm"))),
                        visual.SETTLE_RETAINED_FRAMES,
                    )
                    return len(checked) == match_at

                guest.hmp.side_effect = capture
                timing = types.SimpleNamespace(monotonic=clock.monotonic, sleep=clock.sleep)
                with mock.patch.object(visual, "time", timing), mock.patch.object(causal_wait, "time", timing):
                    if match_at is None:
                        with self.assertRaises(causal_wait.ConditionExpired) as expired:
                            visual.settle_frame(guest, "bounded", matches, interval=0.1, deadline_seconds=10)
                        last = expired.exception.last
                    else:
                        last = visual.settle_frame(guest, "bounded", matches, interval=0.1, deadline_seconds=10)
                        self.assertEqual(len(checked), match_at)
                self.assertEqual(checked, list(range(len(captured))))
                self.assertGreater(len(checked), visual.SETTLE_RETAINED_FRAMES)
                self.assertTrue(captured[0].is_file())
                self.assertEqual(last, captured[-1])
                self.assertTrue(last.is_file())
                self.assertTrue(all(p.is_file() for p in captured[-3:]))
                self.assertFalse(captured[1].exists())
                self.assertIn("Older misses", (guest.work / "bounded-frame-retention.txt").read_text())
                self.assertEqual(unrelated.read_bytes(), b"unrelated evidence")

    def test_fake_codex_accepts_the_versioned_mutator_contract(self) -> None:
        accepted = self.codex_thread(codex_thread_start(preamble=MUTATOR_PREAMBLE))
        self.assertEqual(accepted["id"], 2)
        self.assertIn("id", accepted["result"]["thread"])
        rejected = self.codex_thread(codex_thread_start(preamble=""))
        self.assertEqual(rejected["error"]["code"], -32602)

    def test_fake_codex_resumes_only_a_thread_it_stored(self) -> None:
        home = self._temp_dir()
        threads = self._seed_fake_store(home, ".codex/seeddesk-fake-threads", "thread-7")

        def resume(thread_id: str) -> dict:
            return self.codex_thread(
                codex_thread_resume(thread_id, model="gpt-5.3-codex-spark"),
                home=home,
            )

        taken_up = resume("thread-7")
        self.assertEqual(taken_up["result"]["thread"]["id"], "thread-7")
        missing = resume("thread-never-started")
        self.assertEqual(missing["error"]["code"], -32602)
        # The VM layer reads the recorded model back to prove every
        # process ran the chat on the one model the chat records.
        self.assertEqual(
            (threads / "thread-7.model").read_text(encoding="utf-8").strip(),
            "gpt-5.3-codex-spark",
        )

    def test_fake_codex_records_the_model_every_thread_declares(self) -> None:
        home = self._temp_dir()
        started = self.codex_thread(codex_thread_start(), home=home)
        thread_id = started["result"]["thread"]["id"]
        models = home / f".codex/seeddesk-fake-threads/{thread_id}.model"
        self.assertEqual(models.read_text(encoding="utf-8").strip(), "gpt-5.6-sol")

    def test_fake_codex_runs_many_commands_between_two_messages(self) -> None:
        home = self._temp_dir()
        answered = self.run_fake_codex(
            codex_session_messages(
                thread=codex_thread_start(),
                turns=((3, vm_test.PROVIDER_ACTIVITY_TRIGGER),),
            ),
            home=home,
        )

        items = [
            (message["method"], message["params"]["item"])
            for message in answered
            if message.get("method") in ("item/started", "item/completed")
        ]
        self.assertEqual(len(items), 2 + 2 * vm_test.PROVIDER_ACTIVITY_CALLS)
        self.assertEqual(
            (items[0][0], items[0][1]["type"]),
            ("item/completed", "agentMessage"),
        )
        self.assertEqual(
            (items[-1][0], items[-1][1]["type"]),
            ("item/completed", "agentMessage"),
        )
        self.assertEqual(items[0][1]["text"], vm_test.PROVIDER_ACTIVITY_BEFORE)
        self.assertEqual(items[-1][1]["text"], vm_test.PROVIDER_ACTIVITY_AFTER)
        for command_index in range(vm_test.PROVIDER_ACTIVITY_CALLS):
            started = items[1 + 2 * command_index]
            completed_item = items[2 + 2 * command_index]
            expected_command = (
                vm_test.fake_provider_activity_command(
                    home / "provider-activity-command"
                )
                if command_index == 0
                else (
                    f"printf 'provider-activity-extra-{command_index:03d}\\n' "
                    ">/dev/null"
                )
            )
            self.assertEqual(
                (started[0], started[1]["type"]),
                ("item/started", "commandExecution"),
            )
            self.assertEqual(
                (completed_item[0], completed_item[1]["type"]),
                ("item/completed", "commandExecution"),
            )
            self.assertEqual(started[1]["id"], completed_item[1]["id"])
            self.assertEqual(started[1]["command"], expected_command)
            self.assertEqual(completed_item[1]["command"], expected_command)
            self.assertEqual(started[1]["status"], "inProgress")
            self.assertEqual(completed_item[1]["status"], "completed")
        self.assertEqual(
            (home / "provider-activity-command")
            .read_text(encoding="utf-8")
            .splitlines(),
            list(vm_test.PROVIDER_ACTIVITY_LINES),
        )

    def test_fake_claude_accepts_the_versioned_mutator_contract(self) -> None:
        def handshake(session: list[str], preamble: str = MUTATOR_PREAMBLE) -> dict:
            return self.run_fake_claude(
                session, claude_session_messages(), preamble=preamble
            )[-1]

        accepted = handshake(["--session-id", CLAUDE_SESSION])
        self.assertEqual(accepted["response"]["subtype"], "success")
        rejected = handshake(["--session-id", CLAUDE_SESSION], preamble="")
        self.assertEqual(rejected["response"]["subtype"], "error")
        unnamed = handshake([])
        self.assertEqual(unnamed["response"]["subtype"], "error")
        both = handshake(["--session-id", CLAUDE_SESSION, "--resume", CLAUDE_SESSION])
        self.assertEqual(both["response"]["subtype"], "error")

    def test_fake_claude_resumes_only_a_conversation_it_stored(self) -> None:
        home = self._temp_dir()
        conversations = self._seed_fake_store(
            home, ".claude/seeddesk-fake-conversations", CLAUDE_SESSION
        )
        turn = claude_session_messages("on")
        answered = self.run_fake_claude(["--resume", CLAUDE_SESSION], turn, home=home)
        # The conversation continues rather than restarting: a resumed
        # process that reused the first turn's message identity would
        # overwrite the transcript the earlier process recorded.
        self.assertEqual(
            [
                message["message"]["id"]
                for message in answered
                if message.get("type") == "assistant"
            ],
            ["msg-2", "msg-2"],
        )
        self.assertEqual(
            (conversations / CLAUDE_SESSION).read_text(encoding="utf-8").strip(), "2"
        )

        missing = self.run_fake_claude(
            ["--resume", "ffffffff-ffff-ffff-ffff-ffffffffffff"],
            turn,
            home=home,
            status=1,
        )
        self.assertTrue(missing[-1]["is_error"])
        self.assertIn("No conversation found", str(missing[-1]["result"]))

    def test_fake_claude_reports_a_running_cost_for_the_process_it_comes_from(
        self,
    ) -> None:
        def costs(messages: list[dict]) -> list[float]:
            return [
                message["total_cost_usd"]
                for message in messages
                if message.get("type") == "result"
            ]

        home = self._temp_dir()
        answered = self.run_fake_claude(
            ["--session-id", CLAUDE_SESSION], claude_session_messages("on", "on"), home=home
        )
        # Real Claude CLI reports cumulative cost per process across its turns, so the double must
        # match that shape to faithfully test Mutator's summation.
        self.assertEqual(costs(answered), [0.01, 0.02])

        resumed = self.run_fake_claude(
            ["--resume", CLAUDE_SESSION], claude_session_messages("on"), home=home
        )
        # And the process that takes the conversation up again starts that
        # total at zero, which is what makes the chat's whole cost the sum
        # of its processes' growths rather than the newest total.
        self.assertEqual(costs(resumed), [0.01])

    def test_fake_codex_reports_the_threads_whole_usage_and_never_a_price(self) -> None:
        def usage(messages: list[dict]) -> list[dict]:
            return [
                message["params"]["tokenUsage"]
                for message in messages
                if message.get("method") == "thread/tokenUsage/updated"
            ]

        home = self._temp_dir()
        self._seed_fake_store(home, ".codex/seeddesk-fake-threads", "thread-7")
        answered = self.run_fake_codex(
            codex_session_messages(
                thread=codex_thread_resume("thread-7"),
                turns=((4, "on"),),
            ),
            home=home,
        )
        reported = usage(answered)
        self.assertEqual(len(reported), 2, answered)
        # Codex replays and reports the thread's cumulative usage total across resumes rather than
        # per-process deltas; Mutator replaces rather than adds to prior usage so stored turns are
        # not double-charged.
        self.assertEqual(reported[0]["total"]["inputTokens"], 10_000)
        self.assertEqual(reported[1]["total"]["inputTokens"], 20_000)
        self.assertEqual(reported[1]["last"]["inputTokens"], 10_000)
        self.assertNotIn(
            "cost",
            json.dumps(reported).lower(),
            "Codex reports counts and never a price; SeedDesk prices them",
        )

    def test_the_doubles_read_a_message_apart_from_the_time_it_was_sent(self) -> None:
        stamp = "[Sent 2026-08-05 14:32:07 +02:00]"
        runs = (
            (
                "tests/vm/fake_codex.py",
                self.codex_arguments(),
                codex_session_messages(
                    thread=codex_thread_start(model=None),
                    turns=((3, f"{stamp}\n\nHi"), (4, "Again")),
                ),
            ),
            (
                "tests/vm/fake_claude.py",
                self.claude_arguments(["--session-id", CLAUDE_SESSION]),
                claude_session_messages(f"{stamp}\n\nHi", "Again"),
            ),
        )
        for double, arguments, turns in runs:
            with tempfile.TemporaryDirectory() as home:
                answered = self.run_fake_agent(double, arguments, turns, home=home)
                state = Path(home)
                # Doubles separate raw user text from Mutator's send-time stamps so the VM layer can
                # assert on both independently, flagging unstamped messages instead of accepting
                # them.
                self.assertEqual(
                    (state / "mutator-inputs").read_text(encoding="utf-8").splitlines(),
                    ["Hi", "Again"],
                    double,
                )
                self.assertEqual(
                    (state / "mutator-inputs-send-times")
                    .read_text(encoding="utf-8")
                    .splitlines(),
                    [stamp, "unstamped"],
                    double,
                )
                # What the double answers with is the message itself, so the
                # transcript the VM layer reads off the screen carries no
                # clock of the double's own making.
                self.assertIn("You sent Hi.", json.dumps(answered), double)

    def test_ppm_summary_counts_expected_pixels(self) -> None:
        image = write_ppm(
            self._temp_dir() / "frame.ppm",
            2,
            1,
            bytes([31, 31, 31, 242, 242, 242]),
        )
        self.assertEqual(vm_test.ppm_summary(image), (2, 1, 1))
        self.assertEqual(vm_test.ppm_color_count(image, (31, 31, 31)), 1)
        self.assertEqual(vm_test.ppm_color_count(image, (240, 240, 240), 2), 1)

    def test_provider_activity_toggle_locator_rejects_other_matching_regions(
        self,
    ) -> None:
        expected = (95, 17, 148, 38)
        image = (
            PpmCanvas(160, 80, (11, 12, 13))
            .fill_box(*expected, vm_test.PROVIDER_ACTIVITY_TOGGLE_COLOR)
            .fill_box(84, 2, 107, 10, vm_test.PROVIDER_ACTIVITY_TOGGLE_COLOR)
            .write(self._temp_dir() / "frame.ppm")
        )
        self.assertEqual(vm_test.provider_activity_toggle_boxes(image), [expected])

    def test_pointer_correction_is_bounded_and_never_stalls(self) -> None:
        self.assertEqual(vm_test.pointer_correction(100, 0), 20)
        self.assertEqual(vm_test.pointer_correction(0, 100), -20)
        self.assertEqual(vm_test.pointer_correction(1, 0), 1)
        self.assertEqual(vm_test.pointer_correction(0, 1), -1)
        self.assertEqual(vm_test.pointer_correction(10.2, 10.0), 0)

    def test_provisioning_retries_fresh_processes_and_keeps_arguments_and_failure(self) -> None:
        root = self._temp_dir()
        apt = root / "apt-get"
        atomic_file.write_text(apt, "#!" + sys.executable + "\n" +
            "import json,os,pathlib,sys\n"
            "path=pathlib.Path(os.environ['APT_TEST_LOG'])\n"
            "prior=path.read_text().splitlines() if path.exists() else []\n"
            "with path.open('a') as out: out.write(json.dumps({'pid':os.getpid(),'args':sys.argv[1:]})+'\\n')\n"
            "sys.exit(0 if len(prior)+1 >= int(os.environ['APT_TEST_SUCCEED']) else 100)\n")
        apt.chmod(0o755)
        sleeper = root / "sleep"
        atomic_file.write_text(sleeper, "#!/bin/sh\nexit 0\n")
        sleeper.chmod(0o755)
        for succeed, expected in [(3, 0), (4, 100)]:
            log = root / f"attempts-{succeed}.jsonl"
            environment = dict(os.environ, PATH=str(root), APT_TEST_LOG=str(log), APT_TEST_SUCCEED=str(succeed))
            result = subprocess.run(["/bin/sh", "-c", ubuntu_guest.PROVISIONING_APT_RETRY +
                "\napt_retry 3 install 'one package'"], env=environment,
                capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, expected, result.stderr)
            attempts = [json.loads(line) for line in log.read_text().splitlines()]
            self.assertEqual(len(attempts), 3)
            self.assertEqual(len({attempt["pid"] for attempt in attempts}), 3)
            for attempt in attempts:
                self.assertEqual(attempt["args"][-2:], ["install", "one package"])
                self.assertIn("Acquire::Retries=0", attempt["args"])

    def test_provisioning_apt_retries_recover_and_never_accept_exhausted_failures(self) -> None:
        # Execute the generated shell through its package-install boundary. No
        # guest administration command runs; systemctl, apt-get, sleep and uname are
        # replaced. The real EXIT trap and set -e must govern both operations.
        config = vm_test.provisioning_cloud_config("ssh-ed25519 test", "fixture", TEST_GUEST_HOST_KEY)
        body = config.split("runcmd:\n  - |\n", 1)[1].split("\nfinal_message:", 1)[0]
        attempts = ubuntu_guest.PROVISIONING_APT_ATTEMPTS
        self.assertIn(f"\n    apt_retry {attempts} install ", body)
        lines = []
        for line in body.splitlines():
            if line.strip().startswith("rm -f /etc/apt/"):
                continue
            lines.append(line[4:])
            if line.strip().startswith(f"apt_retry {attempts} install "):
                break
        body = "\n".join(lines) + f"\necho ready > {vm_test.CACHE_READY_MARKER}\n"  # atomic-write: exempt only its existence is tested, after the script returned
        for update_failures, install_failures, expected_status, expected_updates, expected_installs in (
            (2, 2, 0, 3, 3),
            (99, 0, 100, attempts, 0),
            (0, 99, 100, 1, attempts),
        ):
            with self.subTest(update=update_failures, install=install_failures), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                calls = root / "calls.jsonl"
                failure = root / "failed"
                ready = root / "ready"
                install_service_mask_stub(root, preceding_mask=("mask", *UBUNTU_24_04.network.masked_services))
                fake_apt = root / "apt-get"
                atomic_file.write_text(fake_apt, f"#!{sys.executable}\n" + r'''import json, os, pathlib, sys
args = sys.argv[1:]
operation = "update" if "update" in args else "install"
log = pathlib.Path(os.environ["FIXTURE_APT_CALLS"])
assert (log.parent / 'masked.json').is_file(), 'packages ran before the service mask'
previous = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
with log.open("a") as output:
    output.write(json.dumps({"operation": operation, "args": args, "pid": os.getpid()}) + "\n")
if "Acquire::Retries=0" not in args:
    sys.exit(101)  # The broken delayed queue must never be enabled.
failures = int(os.environ["FIXTURE_" + operation.upper() + "_FAILURES"])
attempt = 1 + sum(row["operation"] == operation for row in previous)
sys.exit(100 if attempt <= failures else 0)
''')
                fake_apt.chmod(0o755)
                for name, source in (("sleep", "#!/bin/sh\nexit 0\n"),
                                     ("uname", "#!/bin/sh\necho fixture-kernel\n")):
                    executable = root / name
                    atomic_file.write_text(executable, source)
                    executable.chmod(0o755)
                script = body.replace(vm_test.CACHE_FAILURE_MARKER, shlex.quote(str(failure)))
                script = script.replace(vm_test.CACHE_READY_MARKER, shlex.quote(str(ready)))
                result = subprocess.run(
                    ["/bin/sh", "-c", script], cwd=root, capture_output=True, text=True, timeout=20,
                    env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                         "FIXTURE_APT_CALLS": str(calls),
                         "FIXTURE_UPDATE_FAILURES": str(update_failures),
                         "FIXTURE_INSTALL_FAILURES": str(install_failures)},
                )
                self.assertEqual(result.returncode, expected_status, result.stderr)
                self.assertEqual(json.loads((root / "preceding-mask.json").read_text()),
                                 ["mask", *UBUNTU_24_04.network.masked_services])
                self.assertEqual(ready.exists(), expected_status == 0)
                if expected_status:
                    self.assertEqual(failure.read_text(), "100\n")
                else:
                    self.assertFalse(failure.exists())
                rows = [json.loads(line) for line in calls.read_text().splitlines()]
                self.assertEqual(len({row["pid"] for row in rows}), len(rows))
                common = ["-o", "Acquire::Retries=0",
                          "-o", f"Acquire::http::Timeout={package_store.GUEST_REQUEST_TIMEOUT_SECONDS}",
                          "-o", "Acquire::Languages=none",
                          "-o", "Acquire::IndexTargets::deb::DEP-11::DefaultEnabled=false",
                          "-o", "Acquire::IndexTargets::deb::CNF::DefaultEnabled=false"]
                for operation, count, arguments in (
                    ("update", expected_updates, ["-o", "APT::Update::Error-Mode=any", "update"]),
                    ("install", expected_installs, ["install", "-y", "--no-install-recommends",
                     *UBUNTU_24_04.guest_packages, "linux-modules-extra-fixture-kernel"]),
                ):
                    selected = [row for row in rows if row["operation"] == operation]
                    self.assertEqual(len(selected), count)
                    self.assertTrue(all(row["args"] == common + arguments for row in selected))

    def test_provisioned_guest_configuration_is_exact_and_artifact_independent(self) -> None:
        public_key = "ssh-ed25519 test"
        cache_key, _ = vm_test.cache_identity(public_key, TEST_GUEST_HOST_KEY.public)
        config = vm_test.provisioning_cloud_config(public_key, cache_key, TEST_GUEST_HOST_KEY)
        # The seed carries the guests' one host key and nothing else makes one.
        private = "".join("    " + line + "\n" for line in TEST_GUEST_HOST_KEY.private.splitlines())
        self.assertIn(
            "ssh_deletekeys: true\nssh_genkeytypes: []\nssh_keys:\n  ed25519_private: |\n" + private
            + f"  ed25519_public: {TEST_GUEST_HOST_KEY.public}\n",
            config,
        )
        # The guest fetches everything through the host package store, so the
        # sealed sources name the fixed store address and never a public host.
        self.assertIn(
            f"URIs: http://{package_store.GUEST_ADDRESS}/ubuntu/{UBUNTU_24_04.package_snapshot}",
            config,
        )
        self.assertNotIn("snapshot.ubuntu.com", config)
        self.assertNotIn("archive.ubuntu.com", config)
        self.assertNotIn("storage.googleapis.com", config)
        self.assertNotIn("linux-modules-extra-virtual", config)
        self.assertIn("resize_rootfs: true", config)
        self.assertIn("preserve_sources_list: true", config)
        self.assertIn("touch /etc/cloud/cloud-init.disabled", config)
        self.assertIn("kernel.apparmor_restrict_unprivileged_userns = 0", config)
        self.assertIn("kernel.unprivileged_userns_clone = 1", config)
        self.assertIn("APT::Update::Error-Mode=any", config)
        # Use complete process retries; the store bounds each origin request.
        self.assertIn("Acquire::Retries=0", config)
        self.assertNotIn("Acquire::Retries=3", config)
        self.assertIn(
            f"Acquire::http::Timeout={package_store.GUEST_REQUEST_TIMEOUT_SECONDS}",
            config,
        )
        attempts = ubuntu_guest.PROVISIONING_APT_ATTEMPTS
        self.assertIn(
            f"apt_retry {attempts} -o APT::Update::Error-Mode=any update", config
        )
        self.assertIn(f"apt_retry {attempts} install -y --no-install-recommends", config)
        self.assertIn('if test "$apt_attempt" -ge "$apt_limit"', config)
        self.assertIn(
            f"'http://{package_store.GUEST_ADDRESS}/external/"
            f"{UBUNTU_24_04.window_chrome_sha256}/chrome-linux64.zip'",
            config,
        )
        self.assertIn(
            f"echo '{UBUNTU_24_04.window_chrome_sha256}  /tmp/window-chrome.zip' | sha256sum --check --strict",
            config,
        )
        commands = config.split("runcmd:\n  - |\n", 1)[1].split("final_message:", 1)[0]
        shell = "\n".join(line[4:] for line in commands.splitlines())
        parsed = subprocess.run(["/bin/sh", "-n"], input=shell, text=True, capture_output=True, timeout=5)
        self.assertEqual(parsed.returncode, 0, parsed.stderr)
        self.assertIn(f"> {vm_test.CACHE_FAILURE_MARKER}", config)
        self.assertIn(f"echo ready > {vm_test.CACHE_READY_MARKER}", config)  # atomic-write: exempt expected text of provisioning.py's marker, whose guest poll tests only its existence
        self.assertNotIn("final_message: SeedDesk provisioned cache ready", config)
        # Timeout budget derivation: 15m base provisioning (scaling to >=2h under the default
        # factor, replacing the old 2h constant), plus >=30m extra for waiters to cover concurrent
        # work.
        self.assertEqual(vm_test.CACHE_PROVISIONING_SECONDS, 15 * 60)
        self.assertGreaterEqual(10 * vm_test.CACHE_PROVISIONING_SECONDS, 7200)
        self.assertGreaterEqual(vm_test.CACHE_BUILD_FINISHING_SECONDS, 30 * 60)
        self.assertIn(
            f"runuser -u seedtest -- {vm_test.BWRAP_PROBE_COMMAND}",
            config,
        )
        self.assertIn(
            f"printf '%s\\n' 'seedtest:{UBUNTU_24_04.password}' | chpasswd",
            config,
            "the disposable guest must set the documented unlock password without "
            "breaking the cloud-config YAML with a literal newline",
        )
        self.assertIn("weston", UBUNTU_24_04.guest_packages)
        self.assertIn("seatd", UBUNTU_24_04.guest_packages)
        self.assertIn(vm_test.HOST_DESKTOP_WRAPPER, config)
        self.assertNotIn("--tty=", config)
        self.assertEqual(
            config.count(f"--socket={vm_test.HOST_COLLISION_SOCKET}"),
            1,
            "the second Weston fixture needs a socket distinct from the host session",
        )
        self.assertEqual(
            config.count("--backend=drm-backend.so"),
            1,
            "only the real host desktop should compete for the seat's DRM devices",
        )
        self.assertEqual(
            config.count("--backend=headless-backend.so"),
            1,
            "the collision needs a real Wayland compositor without a second DRM race",
        )
        self.assertIn(f"--log={vm_test.HOST_DESKTOP_LOG}", config)
        self.assertIn(f"--log={vm_test.HOST_COLLISION_LOG}", config)
        self.assertIn(f"TTYPath=/dev/{vm_test.HOST_DESKTOP_TTY}", config)
        self.assertIn("XDG_SESSION_TYPE=wayland", config)
        self.assertIn("XDG_SESSION_CLASS=user", config)
        self.assertNotIn(
            f"systemctl enable {vm_test.HOST_DESKTOP_SERVICE}",
            config,
            "VKMS has no DRM device until runtime setup loads its module",
        )
        self.assertNotIn("systemctl enable getty@tty7.service", config)
        self.assertIn("Negative fixture only", config)
        self.assertNotIn("XDG_CURRENT_DESKTOP", config)
        self.assertIn(cache_key, config)
        self.assertEqual(vm_test.GUEST_DISK_SIZE, "16G")
        for package in ("libvulkan1", "mesa-vulkan-drivers", "vulkan-tools"):
            self.assertIn(package, UBUNTU_24_04.guest_packages)
            self.assertEqual(UBUNTU_24_04.guest_packages.count(package), 1)
        self.assertNotIn("encoding: b64", config)
        self.assertNotIn("SEEDDESK", config)
        self.assertNotIn("fallback", config.lower())

    def test_cache_identity_is_deterministic_and_key_specific(self) -> None:
        host = TEST_GUEST_HOST_KEY.public
        first, first_identity = vm_test.cache_identity("ssh-ed25519 first", host)
        repeated, repeated_identity = vm_test.cache_identity("ssh-ed25519 first", host)
        second, _ = vm_test.cache_identity("ssh-ed25519 second", host)
        other_host, _ = vm_test.cache_identity("ssh-ed25519 first", "ssh-ed25519 AAAAanotherHostKey")
        self.assertEqual((first, first_identity), (repeated, repeated_identity))
        self.assertNotEqual(first, second)
        # The host key is sealed into the image: a new pair names a new image.
        self.assertNotEqual(first, other_host)
        self.assertEqual(first_identity["guest_host_public_key"], host)
        self.assertEqual(first_identity["base_image_sha256"], UBUNTU_24_04.image_sha256)
        self.assertEqual(first_identity["guest_packages"], list(UBUNTU_24_04.guest_packages))

    def test_the_host_compositor_is_one_weston_whatever_helpers_it_is_forking(self) -> None:
        """Weston forks its keyboard and shell helpers, and each is a second
        `weston` until it execs. Previously, a host-session probe that had
        just matched failed when checked again inside that window."""
        from vm_acceptance.provisioning import HOST_COMPOSITOR_SELECTION

        def select(processes: dict[int, tuple[int, str] | None]) -> subprocess.CompletedProcess:
            # `None` is a `weston` pgrep listed that exited before ps looked.
            with tempfile.TemporaryDirectory() as directory:
                stubs = Path(directory)
                westons = " ".join(str(pid) for pid, entry in processes.items()
                                   if entry is None or entry[1] == "weston")
                atomic_file.write_text(stubs / "pgrep", f"#!/bin/sh\necho {westons}\n")
                table = "".join(f"{pid}) ppid={entry[0]}; comm={entry[1]};;\n"
                                for pid, entry in processes.items() if entry is not None)
                atomic_file.write_text(stubs / "ps",
                    "#!/bin/sh\nfield=$2; pid=$4\ncase $pid in\n" + table + "*) exit 1;;\nesac\n"
                    'case $field in ppid=) echo " $ppid";; comm=) echo "$comm";; esac\n')
                for stub in ("pgrep", "ps"):
                    (stubs / stub).chmod(0o755)
                return subprocess.run(
                    ["sh", "-c", HOST_COMPOSITOR_SELECTION + 'echo "selected=$weston"'],
                    capture_output=True, text=True, timeout=30,
                    env={**os.environ, "PATH": f"{stubs}:{os.environ['PATH']}"})

        forking = select({100: (50, "weston"), 200: (100, "weston"), 50: (1, "runuser")})
        self.assertEqual((forking.returncode, forking.stdout.strip()), (0, "selected=100"))
        gone = select({100: (50, "weston"), 400: None, 50: (1, "runuser")})
        self.assertEqual((gone.returncode, gone.stdout.strip()), (0, "selected=100"))
        two = select({100: (50, "weston"), 300: (60, "weston"), 50: (1, "runuser"), 60: (1, "runuser")})
        self.assertEqual(two.returncode, 1)
        self.assertEqual(select({50: (1, "runuser")}).returncode, 1)

    def test_the_image_masks_unused_services_and_setup_returns_cold_cache(self) -> None:
        """Measured overhead: apt timers and retained pages grew a ~1.2 GiB overlay to 3 GiB, and
        stopping services per run cost 3.5s of setup, so the provisioned image masks them once.
        """
        config = vm_test.provisioning_cloud_config("ssh-ed25519 fixture", "identity", TEST_GUEST_HOST_KEY)
        masks = [shlex.split(line.strip()) for line in config.splitlines()
                 if line.strip().startswith("systemctl mask ") and "apt-daily.timer" in line]
        self.assertEqual(len(masks), 1)
        for unit in ("apt-daily.timer", "apt-daily-upgrade.timer",
                     "unattended-upgrades.service", "snapd.socket", "ModemManager.service"):
            self.assertIn(unit, masks[0])
        for mode in ("vkms", "full"):
            setup = vm_test.runtime_setup_command(mode, "identity", ())
            self.assertNotIn("apt-daily", setup)
            self.assertIn("Inactive\\(file\\)", setup)
            self.assertIn("/sys/fs/cgroup/memory.reclaim", setup)
            self.assertLess(setup.index("memory.reclaim"),
                            setup.index(f"systemctl start {vm_test.HOST_DESKTOP_SERVICE}"))
            self.assertIn("echo 0 | sudo tee /sys/module/page_reporting/parameters/page_reporting_order", setup)
            # systemd expands `$name` in a unit's command line itself, so the
            # loop's own variables must never be written there.
            run = setup[setup.index("systemd-run"):]
            self.assertNotIn("$", run[:run.index(";")])

    def test_runtime_setup_is_mode_specific(self) -> None:
        from vm_acceptance.provisioning import HOST_COMPOSITOR_SELECTION

        applications = ("app-catalog", "app-calculator", "merge-manager", "mutator")
        vkms = vm_test.runtime_setup_command("vkms", "identity", applications)
        full = vm_test.runtime_setup_command("full", "identity", applications)
        host_probe = vm_test.host_desktop_session_probe()
        self.assertIn("modprobe vkms", vkms)
        self.assertNotIn("modprobe vkms", full)
        self.assertLess(
            vkms.index("modprobe vkms"),
            vkms.index(f"systemctl start {vm_test.HOST_DESKTOP_SERVICE}"),
        )
        self.assertIn(f"-t 9p -o trans=virtio,version=9p2000.L,ro,cache=loose {vm_test.ARTIFACT_SHARE_TAG}", vkms)
        self.assertIn(vm_test.CACHE_MARKER, full)
        self.assertIn("seeddesk-mutator", full)
        self.assertIn(".nvm/versions/node/v24.18.1/bin/codex", full)
        self.assertIn("fake-codex", full)
        self.assertIn("fake-provider-timing.py", full)
        self.assertIn(
            f"systemctl start {vm_test.HOST_DESKTOP_SERVICE}", full
        )
        self.assertNotIn(
            f"systemctl restart {vm_test.HOST_DESKTOP_SERVICE}", full
        )
        self.assertIn(
            f"journalctl -u {vm_test.HOST_DESKTOP_SERVICE}", full
        )
        self.assertIn(f"chvt {vm_test.HOST_DESKTOP_VT}", full)
        automatic_getty_mask = (
            f"systemctl mask --runtime --now "
            f"getty@{vm_test.HOST_DESKTOP_TTY}.service "
            f"autovt@{vm_test.HOST_DESKTOP_TTY}.service"
        )
        self.assertIn(automatic_getty_mask, full)
        self.assertLess(
            full.index(automatic_getty_mask),
            full.index(f"chvt {vm_test.HOST_DESKTOP_VT}"),
        )
        self.assertNotIn("getty@tty7", full)
        self.assertIn('test "$claims" = 1', host_probe)
        self.assertIn(HOST_COMPOSITOR_SELECTION, host_probe)
        self.assertIn('/session-$selected.scope', host_probe)
        self.assertNotIn(
            fake_provider_timing.TIMING_ENVIRONMENT,
            full,
            "a guest must keep the provider doubles' realistic streaming pauses",
        )

    def test_mutator_seed_helper_is_installed_in_guest_only_when_bundled(self) -> None:
        import vm_substrate

        for medium in ("share", "share-copied"):
            with self.subTest(medium=medium):
                without_seed = vm_test.runtime_setup_command(
                    "interactive", "identity", ("mutator",), medium=medium, include_mutator_seed=False,
                )
                with_seed = vm_test.runtime_setup_command(
                    "interactive", "identity", ("mutator",), medium=medium, include_mutator_seed=True,
                )
                self.assertNotIn("seeddesk-mutator-seed", without_seed)
                self.assertIn("seeddesk-mutator-seed", with_seed)
        entries = vm_substrate.interactive_medium(
            ["seeddesk-mutator", "seeddesk_vm_wayland_probe", "seeddesk_vm_mutator_seed"],
            host_package=Path("/tmp/host-policy"),
            fixtures={},
        )
        self.assertIn(
            {"artifact": "seeddesk_vm_mutator_seed", "name": "seeddesk-mutator-seed"},
            entries,
        )
        self.assertIn(
            "seeddesk-mutator-seed",
            vm_substrate.interactive_setup_command("identity", ["mutator"], include_mutator_seed=True),
        )
        self.assertNotIn(
            "seeddesk-mutator-seed",
            vm_substrate.interactive_setup_command("identity", ["mutator"], include_mutator_seed=False),
        )

    @staticmethod
    def _host_graphical_session(**changes) -> dict[str, str]:
        return {
            "VTNr": "6", "TTY": "tty6", "User": "1000", "Seat": "seat0",
            "Remote": "no", "Type": "wayland", "Class": "user",
            "Active": "yes", "State": "active", **changes,
        }

    @staticmethod
    def _run_host_desktop_probe(
        sessions: dict[str, dict[str, str] | None], *, weston_session="graphical",
        active_tty="tty6", service_active=True, active=True,
    ) -> subprocess.CompletedProcess:
        # Run the emitted script, including its real compositor selector and
        # grep, against fixed logind/process records rather than the host.
        properties = "\n".join(
            f"{shlex.quote(session + ':--property=' + name)}) "
            f"printf '%s\\n' {shlex.quote(value)};;"
            for session, values in sessions.items() if values is not None
            for name, value in values.items()
        )
        session_ids = shlex.quote("\n".join(sessions))
        stubs = f'''
systemctl() {{
    test "$*" = 'is-active --quiet {vm_test.HOST_DESKTOP_SERVICE}' &&
    test {int(service_active)} = 1
}}
loginctl() {{
    case "$1" in
        list-sessions) printf '%s\\n' {session_ids};;
        show-session)
            case "$2:$3" in
                {properties}
                *) return 1;;
            esac;;
        *) return 2;;
    esac
}}
cat() {{
    test "$1" = /sys/class/tty/tty0/active || return 2
    printf '%s\\n' {shlex.quote(active_tty)}
}}
pgrep() {{ test "$*" = '-x weston' || return 2; echo 100; }}
ps() {{
    case "$*" in
        '-o ppid= -p 100') echo 50;;
        '-o comm= -p 50') echo runuser;;
        *) return 2;;
    esac
}}
grep() {{
    test "$1" = -Fq && test "$3" = /proc/100/cgroup || return 2
    printf '%s\\n' {shlex.quote('0::/user.slice/session-' + weston_session + '.scope')} |
        command grep "$1" "$2"
}}
'''
        return subprocess.run(
            ["sh", "-c", stubs + provisioning.host_desktop_session_probe(active=active)],
            capture_output=True, text=True, timeout=10,
        )

    def test_host_desktop_probe_requires_exactly_one_graphical_session(self) -> None:
        for count in range(4):
            for order in itertools.permutations(f"graphical{i}" for i in range(count)):
                with self.subTest(count=count, order=order):
                    result = self._run_host_desktop_probe(
                        dict.fromkeys(order, self._host_graphical_session()),
                        # Give Weston the last record, reproducing the old
                        # unconditional selection even with several matches.
                        weston_session=order[-1] if order else "",
                    )
                    self.assertEqual(result.returncode, 0 if count == 1 else 1,
                                     result.stderr)

    def test_host_desktop_probe_ignores_unrelated_and_closing_session_order(self) -> None:
        records = {
            "graphical": self._host_graphical_session(),
            "ssh": self._host_graphical_session(VTNr="0", TTY="", Seat="",
                                                Remote="yes", Type="tty"),
            "other": self._host_graphical_session(VTNr="7", TTY="tty7"),
            "closing": self._host_graphical_session(State="closing", Active="no"),
        }
        for order in itertools.permutations(records):
            with self.subTest(order=order):
                result = self._run_host_desktop_probe({name: records[name] for name in order})
                self.assertEqual(result.returncode, 0, result.stderr)
        for order in itertools.permutations(("graphical", "gone")):
            with self.subTest(order=order):
                result = self._run_host_desktop_probe(
                    {name: records.get(name) for name in order})
                self.assertEqual(result.returncode, 0, result.stderr)
        del records["graphical"]
        for order in itertools.permutations(records):
            with self.subTest(no_graphical=order):
                result = self._run_host_desktop_probe(
                    {name: records[name] for name in order}, weston_session=order[-1])
                self.assertEqual(result.returncode, 1, result.stderr)

    def test_host_desktop_probe_rejects_each_ineligible_session(self) -> None:
        for field, value in (
            ("VTNr", "7"), ("TTY", "tty7"), ("User", "1001"), ("Seat", "seat1"),
            ("Remote", "yes"), ("Type", "tty"), ("Type", "x11"), ("Class", "greeter"),
            ("Active", "no"), ("State", "online"), ("State", "closing"), ("State", ""),
        ):
            with self.subTest(field=field, value=value):
                result = self._run_host_desktop_probe(
                    {"graphical": self._host_graphical_session(**{field: value})})
                self.assertEqual(result.returncode, 1, result.stderr)

    def test_host_desktop_probe_rejects_active_nonmatching_vt_claims(self) -> None:
        for changes in (
            {"TTY": "tty7"}, {"VTNr": "7"}, {"User": "1001"}, {"Type": "tty"},
            {"Active": "no"}, {"Remote": "yes"},
        ):
            for order in itertools.permutations(("graphical", "claimant")):
                with self.subTest(changes=changes, order=order):
                    records = {
                        "graphical": self._host_graphical_session(),
                        "claimant": self._host_graphical_session(**changes),
                    }
                    result = self._run_host_desktop_probe({name: records[name] for name in order})
                    self.assertEqual(result.returncode, 1, result.stderr)

    def test_host_desktop_probe_requires_active_fixture_and_weston_ownership(self) -> None:
        records = {"graphical": self._host_graphical_session()}
        for changes in ({"service_active": False}, {"active_tty": "tty7"},
                        {"weston_session": "foreign"}):
            with self.subTest(changes=changes):
                self.assertEqual(self._run_host_desktop_probe(records, **changes).returncode, 1)
        # The optional background probe still omits the foreground VT/Active
        # checks; claims remain limited to State=active records.
        background = {"graphical": self._host_graphical_session(Active="no")}
        self.assertEqual(self._run_host_desktop_probe(
            background, active_tty="tty7", active=False).returncode, 0)

    def test_fixture_session_selection_ignores_unrelated_session_order(self) -> None:
        # Execute the real shell selector. A trailing SSH session (or one
        # which disappeared since list-sessions) must not turn a unique
        # console match into the exit status of that unrelated session.
        def select(sessions):
            probe = r'''
loginctl() {
    if [ "$1" = list-sessions ]; then printf '%s\n' "$SESSION_IDS"; return; fi
    case "$2" in
        console|duplicate) values='1000 seat0 tty7 7 no tty user' ;;
        ssh) values='1000 none none 0 yes tty user' ;;
        gone) return 1 ;;
        *) return 2 ;;
    esac
    property=$3
    set -- $values
    case "$property" in
        --property=User) echo "$1";; --property=Seat) echo "$2";;
        --property=TTY) echo "$3";; --property=VTNr) echo "$4";;
        --property=Remote) echo "$5";; --property=Type) echo "$6";;
        --property=Class) echo "$7";; *) return 2;;
    esac
}
'''
            def ssh(command):
                return subprocess.run(["sh", "-c", probe + command],
                                      env={**os.environ, "SESSION_IDS": "\n".join(sessions)},
                                      text=True, capture_output=True, check=True, timeout=10)
            return full_shell_input_source._fixture_session_id(ssh_guest(ssh), "tty7", "tty")

        for sessions in (("console", "ssh"), ("ssh", "console"), ("console", "gone")):
            with self.subTest(sessions=sessions):
                self.assertEqual(select(sessions), "console")
        for sessions in ((), ("ssh", "gone"), ("console", "duplicate", "ssh")):
            with self.subTest(sessions=sessions), self.assertRaisesRegex(RuntimeError, "no single exact logind session"):
                select(sessions)

    @staticmethod
    def _console_retirement_sample(pid=23, birth=41):
        return {"boot": "original-boot", "birth": birth, "coherent": True,
                "session": {"Id": "4", "User": "1000", "Seat": "seat0", "TTY": "tty7",
                            "VTNr": "7", "Remote": "no", "Type": "tty", "Class": "user",
                            "Leader": str(pid), "Scope": "session-4.scope",
                            "TimestampMonotonic": "12345", "State": "active"},
                "units": [{"Id": "getty@tty7.service", "LoadState": "loaded", "ActiveState": "active",
                           "SubState": "running", "InvocationID": "a" * 32,
                           "ControlGroup": "/system.slice/getty-test", "MainPID": str(pid), "ControlPID": "0"},
                          {"Id": "session-4.scope", "LoadState": "loaded", "ActiveState": "active",
                           "SubState": "running", "InvocationID": "b" * 32,
                           "ControlGroup": "/user.slice/session-4.scope"}],
                "populated": {"/system.slice/getty-test": True, "/user.slice/session-4.scope": True}}

    @staticmethod
    def _closed_console_sample(original):
        sample = copy.deepcopy(original)
        sample["session"]["State"] = "closing"
        for unit in sample["units"]:
            unit.update(ActiveState="inactive", SubState="dead", ControlGroup="", InvocationID="")
        sample["units"][0]["MainPID"] = "0"
        sample["populated"] = dict.fromkeys(sample["populated"], False)
        return sample

    def test_console_retirement_requires_the_original_leader_to_be_reaped(self):
        child = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.buffer.read()"], stdin=subprocess.PIPE)
        try:
            birth = int(Path(f"/proc/{child.pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
            original = self._console_retirement_sample(child.pid, birth)
            closed = self._closed_console_sample(original)
            guest = ssh_guest(lambda command: subprocess.run(
                shlex.split(command), check=True, text=True, capture_output=True, timeout=10))
            deadline = Deadline.after(10)
            def observe(sample):
                return full_shell_input_source._fixture_session_closure(guest, original, sample, deadline=deadline)
            self.assertFalse(observe(closed)["leader_reaped"], "closing plus empty scope cannot retire a live leader")
            child.terminate()
            os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOWAIT)
            self.assertFalse(observe(closed)["leader_reaped"], "a zombie is not reaped")
            child.wait(timeout=10)
            self.assertTrue(all(observe(closed).values()), "exact closing metadata may outlive real retirement")
            for field, value, operand in (("MainPID", str(child.pid), "creator_terminal"),
                                           ("ActiveState", "deactivating", "creator_terminal")):
                sample = copy.deepcopy(closed)
                sample["units"][0][field] = value
                self.assertFalse(observe(sample)[operand])
            sample = copy.deepcopy(closed)
            sample["units"][1]["ActiveState"] = "active"
            self.assertFalse(observe(sample)["scope_terminal"])
            for value in (True, None):
                sample = copy.deepcopy(closed)
                sample["populated"][original["units"][1]["ControlGroup"]] = value
                self.assertFalse(observe(sample)["original_groups_empty"])
            for key, value in (("Leader", str(child.pid + 1)), ("TimestampMonotonic", "999")):
                sample = copy.deepcopy(closed)
                sample["session"][key] = value
                with self.assertRaisesRegex(RuntimeError, "session identity changed"):
                    observe(sample)
            sample = copy.deepcopy(closed)
            sample["units"][0]["InvocationID"] = "c" * 32
            with self.assertRaisesRegex(RuntimeError, "fixture unit changed"):
                observe(sample)
            with mock.patch.object(full_shell_input_source, "native_process_status", return_value=(
                    types.SimpleNamespace(state="error", reason="permission denied"),)):
                with self.assertRaisesRegex(RuntimeError, "could not be observed"):
                    observe(closed)
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)
            child.stdin.close()

    def test_console_snapshot_distinguishes_collected_scope_from_observation_failure(self):
        import io
        original = self._console_retirement_sample()
        closed = self._closed_console_sample(original)
        closed["units"][1]["LoadState"] = "not-found"
        request = {"service": "getty@tty7.service", "session": "4", "scope": "session-4.scope",
                   "seconds": 10, "groups": list(original["populated"])}
        def execute(*, session_exists=True, command_error=False, events_missing=False, directory_exists=False):
            def command(argv, **kwargs):
                if argv[:2] == ["loginctl", "show-session"]:
                    values, status = closed["session"], 0 if session_exists else 1
                elif argv[:2] == ["loginctl", "list-sessions"]:
                    return completed("3 seedtest\n", args=argv)
                else:
                    values = next(unit for unit in closed["units"] if unit["Id"] == argv[2])
                    status = 1 if values["LoadState"] == "not-found" else 0
                    if command_error:
                        values, status = {}, 1
                return completed("\n".join(f"{k}={v}" for k, v in values.items()), returncode=status, args=argv)
            class ObservedPath:
                def __init__(self, path): self.path = path
                def __truediv__(self, name): return ObservedPath(self.path + "/" + name)
                def exists(self): return directory_exists
                def read_text(self):
                    if self.path == "/proc/sys/kernel/random/boot_id": return original["boot"]
                    if events_missing: raise FileNotFoundError(self.path)
                    return "populated 0\nfrozen 0\n"
            output = io.StringIO()
            with (mock.patch("sys.argv", ["snapshot", json.dumps(request)]),
                  mock.patch("subprocess.run", side_effect=command),
                  mock.patch("pathlib.Path", side_effect=ObservedPath), contextlib.redirect_stdout(output)):
                exec(compile(full_shell_input_source._FIXTURE_SESSION_SNAPSHOT, "fixture-snapshot", "exec"), {})
            return json.loads(output.getvalue())
        self.assertEqual(execute()["session"]["State"], "closing")
        self.assertIsNone(execute(session_exists=False)["session"])
        self.assertTrue(all(value is False for value in execute(events_missing=True)["populated"].values()))
        with self.assertRaises(FileNotFoundError):
            execute(events_missing=True, directory_exists=True)
        with self.assertRaises(subprocess.CalledProcessError):
            execute(command_error=True)

    def test_console_teardown_keeps_single_escalation_budgets_and_closure_diagnostic(self):
        original = self._console_retirement_sample()
        closed = self._closed_console_sample(original)
        waits = []
        @contextlib.contextmanager
        def one_observation(kind, seconds):
            waits.append((kind, seconds))
            class Wait:
                reads = 0
                matched = False
                @property
                def expired(self):
                    self.reads += 1
                    return self.reads > 1
            yield Wait()
        guest = ssh_guest()
        sample = mock.Mock(side_effect=[original, closed, closed, closed])
        closed["populated"]["/user.slice/session-4.scope"] = True
        with (mock.patch.object(full_shell_input_source, "_fixture_session_snapshot", sample),
              mock.patch.object(full_shell_input_source, "native_process_status", return_value=(
                  types.SimpleNamespace(state="gone"),)),
              mock.patch.object(full_shell_input_source, "bounded_wait", one_observation),
              mock.patch.object(full_shell_input_source, "event_seconds",
                                side_effect=lambda nominal, _boundary: ("event", nominal)),
              mock.patch.object(full_shell_input_source, "sleep_for")):
            with self.assertRaisesRegex(RuntimeError, "original_groups_empty.*False"):
                with operation_scope(Deadline.after(10)):
                    full_shell_input_source._terminate_fixture_session(guest, "getty@tty7.service", "4")
        commands = [call.args[0] for call in guest.ssh.call_args_list]
        self.assertEqual(len(commands), 3)
        self.assertIn("systemctl stop getty@tty7.service", commands[0])
        self.assertIn("terminate-session 4", commands[0])
        self.assertEqual(commands[-1], "sudo loginctl kill-session --kill-whom=all --signal=SIGKILL 4")
        # The grace before SIGKILL keeps its written two seconds, since running
        # out of it only escalates; the wait after SIGKILL is for the event and
        # takes its bound from the operation.
        self.assertEqual([seconds for _, seconds in waits],
                         [2, ("event", visual_constants.ACTION_OUTCOME_TIMEOUT)])
        failure = RuntimeError("original snapshot failure")
        with mock.patch.object(full_shell_input_source, "_fixture_session_snapshot", side_effect=failure):
            with self.assertRaises(RuntimeError) as raised, operation_scope(Deadline.after(10)):
                full_shell_input_source._terminate_fixture_session(guest, "getty@tty7.service", "4")
        self.assertIs(raised.exception, failure)
        self.assertEqual(len(guest.ssh.call_args_list), 3)

    def test_incomplete_cache_is_rejected_without_repair_fallback(self) -> None:
        root = self._temp_dir()
        image = root / "cache.qcow2"
        atomic_file.write_bytes(image, b"partial")
        with self.assertRaisesRegex(RuntimeError, "cache is incomplete"):
            vm_test.validate_provisioned_image(
                image,
                root / "missing.json",
                root / "base.qcow2",
                "identity",
                {},
            )

    def seal_cache_image(self, image: Path, backing: str, *, damage: bool = False) -> Path:
        # Sealed exactly as the harness seals one, and created from this
        # process's own directory rather than the image's, so a base named in
        # a way that only resolves from one checkout cannot pass by accident.
        subprocess.run(
            ["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", backing, str(image)],
            check=True,
        )
        if damage:
            header = bytearray(image.read_bytes())
            # The refcount table offset: an image carrying a wrong one cannot
            # be opened at all, which is what real structural damage looks like.
            header[48:56] = (0xDEADBEEF).to_bytes(8, "big")
            atomic_file.write_bytes(image, bytes(header))
        manifest = image.with_suffix(".json")
        boot = {}
        for suffix in ("vmlinuz", "initrd"):
            path = image.with_suffix("." + suffix)
            atomic_file.write_bytes(path, f"sealed {suffix}\n".encode())
            path.chmod(0o400)
            boot[f"{suffix}_sha256"] = vm_test.sha256_file(path)
        atomic_file.write_text(manifest,
            json.dumps(
                {
                    "cache_key": "key",
                    "identity": {},
                    "provisioned_image_sha256": vm_test.sha256_file(image),
                    "boot": {"command_line": "root=UUID=fixture ro", **boot},
                }
            ),
            encoding="utf-8",
        )
        image.chmod(0o400)
        manifest.chmod(0o400)
        return manifest

    def test_direct_boot_keeps_the_sealed_command_line_without_grub_and_plymouth(self) -> None:
        from vm_acceptance.provisioning import direct_boot_command_line

        self.assertEqual(
            direct_boot_command_line(
                "BOOT_IMAGE=/vmlinuz-6.8.0-117-generic root=UUID=b6730d0f ro console=tty1 console=ttyS0\n"),
            "root=UUID=b6730d0f ro console=tty1 console=ttyS0 plymouth.enable=0")
        # Sealing twice never doubles what it adds.
        self.assertEqual(direct_boot_command_line("root=/dev/vda1 plymouth.enable=0"),
                         "root=/dev/vda1 plymouth.enable=0")
        with self.assertRaisesRegex(RuntimeError, "without a root= argument"):
            direct_boot_command_line("BOOT_IMAGE=/vmlinuz ro")

    def test_a_sealed_cache_names_its_base_beside_it(self) -> None:
        # One cache is mounted into every checkout at that checkout's own path,
        # so a sealed image that named its base absolutely would be readable
        # only from the worktree that built it.
        cache = self._temp_dir()
        base = cache / "base.qcow2"
        subprocess.run(
            ["qemu-img", "create", "-q", "-f", "qcow2", str(base), vm_test.GUEST_DISK_SIZE],
            check=True,
        )

        beside = cache / "beside.qcow2"
        vm_test.validate_provisioned_image(
            beside, self.seal_cache_image(beside, base.name), base, "key", {}
        )

        absolute = cache / "absolute.qcow2"
        with self.assertRaisesRegex(RuntimeError, "names its base"):
            vm_test.validate_provisioned_image(
                absolute, self.seal_cache_image(absolute, str(base)), base, "key", {}
            )

        damaged = cache / "damaged.qcow2"
        with self.assertRaisesRegex(RuntimeError, "structural corruption"):
            vm_test.validate_provisioned_image(
                damaged, self.seal_cache_image(damaged, base.name, damage=True), base, "key", {}
            )

    def test_fault_environment_is_only_added_when_requested(self) -> None:
        applications = ("app-catalog", "app-calculator", "merge-manager", "mutator")
        normal = vm_test.launch_command(
            "/ctl", "/compositor", "/seeddesk-desktop", applications
        )
        fault = vm_test.launch_command(
            "/ctl",
            "/compositor",
            "/seeddesk-desktop",
            applications,
            "startup-panic",
        )
        self.assertNotIn("SEEDDESK_FAULT", normal)
        self.assertIn("startup-panic", fault)
        self.assertIn("vm-launch-settings.json", fault)
        self.assertIn("--renderer /seeddesk-renderer", normal)
        self.assertIn("--application mutator=/seeddesk-mutator", normal)
        self.assertIn("--application merge-manager=/seeddesk-merge-manager", normal)
        self.assertIn("--application app-catalog=/seeddesk-app-catalog", normal)
        self.assertIn("--application app-calculator=/seeddesk-app-calculator", normal)
        self.assertIn(
            '--expected-build-id "$(/seeddesk-app-catalog --seeddesk-build-id)"',
            normal,
        )
        self.assertIn("--project-root /home/seedtest/SeedDesk", normal)

    def test_graphics_modes_never_create_an_implicit_vga_adapter(self) -> None:
        self.assertEqual(vm_test.graphics_arguments("vkms"), ["-vga", "none"])
        self.assertEqual(
            vm_test.graphics_arguments("full"),
            [
                "-vga",
                "none",
                "-device",
                "virtio-gpu-pci,id=display0",
                "-device",
                "virtio-gpu-pci,id=display1",
                "-device",
                "virtio-multitouch-pci,id=seeddesk-touchscreen,display=display0,head=0",
                "-device",
                vm_test.addressed_by_display(vm_test.ABSOLUTE_POINTER_DEVICE),
            ],
        )

    def test_the_vkms_profile_carries_no_touch_or_gesture_device(self) -> None:
        """The host configures both QEMU input devices and runtime uinput touchpad/touchscreen rules
        before boot, so absence of touch/gesture devices on vkms is verified here rather than inside
        the guest.
        """
        self.assertNotIn(
            "virtio-multitouch", " ".join(vm_test.graphics_arguments("vkms"))
        )
        self.assertIn(
            "virtio-multitouch", " ".join(vm_test.graphics_arguments("full"))
        )
        applications = ("app-catalog",)
        vkms = vm_test.runtime_setup_command("vkms", "identity", applications)
        full = vm_test.runtime_setup_command("full", "identity", applications)
        for evidence in (
            "seeddesk-interactive-input.service",
            "interactive-input serve",
            "modprobe uinput",
            "99-seeddesk-vm-touchscreen.rules",
            "QEMU Virtio MultiTouch",
        ):
            with self.subTest(evidence=evidence):
                self.assertNotIn(evidence, vkms)
                self.assertIn(evidence, full)

    def test_one_seat_carries_a_place_and_a_movement(self) -> None:
        """The acceptance guest must expose both virtio-tablet-pci and virtio-mouse-pci because the
        desktop treats absolute and relative devices separately and derives neither from the other.
        """
        self.assertIn("virtio-tablet-pci", vm_test.ABSOLUTE_POINTER_DEVICE)
        self.assertIn("virtio-mouse-pci", vm_test.RELATIVE_POINTER_DEVICE)
        for device in (
            vm_test.ABSOLUTE_POINTER_DEVICE,
            vm_test.RELATIVE_POINTER_DEVICE,
        ):
            self.assertNotIn(
                "display=",
                device,
                "how a device is addressed belongs to the guest declaring it",
            )
            self.assertIn(
                f"display={vm_config.POINTER_DEVICE_DISPLAY},"
                f"head={vm_config.POINTER_DEVICE_HEAD}",
                vm_test.addressed_by_display(device),
            )
        for profile in ("vkms",):
            arguments = " ".join(vm_test.graphics_arguments(profile))
            self.assertNotIn(
                "virtio-tablet",
                arguments,
                "a profile with no display cannot name a device through one",
            )
            self.assertNotIn("virtio-mouse", arguments)

    def test_a_button_reaches_the_device_the_motion_around_it_came_from(self) -> None:
        """Multiple pointing devices are unordered; binding every extra graphics pointing device to
        display0 ensures unaddressed QMP motion and buttons all route to the unbound virtio relative
        mouse.
        """
        for mode in vm_test.GRAPHICS_VM_MODES:
            devices = [
                argument
                for argument in vm_test.graphics_arguments(mode)
                if "tablet" in argument or "mouse" in argument or "touch" in argument
            ]
            self.assertTrue(devices, mode)
            for device in devices:
                self.assertIn(
                    f"display={vm_config.POINTER_DEVICE_DISPLAY}",
                    device,
                    f"{device} would take the {mode} guest's unaddressed buttons "
                    "away from the mouse its motion comes from",
                )

    def test_guest_accounts_every_accepted_qmp_mouse_movement(self) -> None:
        """Direct QMP relative callers cannot leave a later delivery target stale."""

        guest = self.fake_guest()
        guest.transport_metrics = vm_test.TransportMetrics()
        guest.relative_pointer_expected = (0, 0)
        guest.qmp_session = mock.Mock()
        guest.qmp_session.execute.return_value = {"return": {}}
        pointer.send_pointer_motion(guest, 7, -3)
        pointer.set_pointer_button(guest, 1, True)
        pointer.send_pointer_motion(guest, -2, 5)

        self.assertEqual(guest.relative_pointer_expected, (5, 2))
        self.assertEqual(guest.pointer_button_mask, 1)

    def make_guest(self, work: Path, *, slot: int = 0, key: Path | None = None) -> vm_test.Guest:
        arguments = argparse.Namespace(mode="vkms")
        with mock.patch.object(guest_lifecycle, "slot_port", return_value=2222):
            return vm_test.Guest(
                arguments,
                work,
                type("UnlaunchedSlot", (), {"index": slot, "pass_fds": ()})(),
                Path("/nonexistent/provisioned.qcow2"),
                key or Path("/nonexistent/id_ed25519"),
                "cache-key",
            )

    def _stoppable_guest(
        self, *, wait_side_effect=None, with_journal_follower: bool = False
    ) -> tuple[vm_test.Guest, mock.Mock]:
        guest = self.make_guest(self._temp_dir())
        process = mock.Mock()
        process.poll.return_value = None
        if wait_side_effect is not None:
            process.wait.side_effect = wait_side_effect
        guest.process = process
        if with_journal_follower:
            guest.journal_follower = mock.Mock()
        return guest, process

    def _assert_guest_cleaned_up(self, guest: vm_test.Guest) -> None:
        self.assertTrue(guest.serial.closed)
        self.assertFalse(guest.control_directory.exists())

    def test_guest_key_lives_in_the_declared_cache(self) -> None:
        root = self._temp_dir()
        cache = root / "cache"
        work = root / "work"
        work.mkdir()
        with mock.patch.object(provisioning, "CACHE", cache):
            key, _ = vm_test.ensure_ssh_key()
            guest = self.make_guest(work, key=key)
            try:
                self.assertEqual(guest.key.parent, cache)
            finally:
                guest.stop()
        # Security guard: nested labs shared the cache and Arch guests reused test passwords,
        # letting guest root read id_ed25519; each machine now generates a fresh harness_ed25519
        # instead.
        self.assertEqual(key, cache / "harness_ed25519")
        self.assertFalse((cache / "id_ed25519").exists())

    def test_guest_takes_its_forwarding_port_from_the_slot_it_runs_in(self) -> None:
        # Two runs can only collide over a port if they share a slot, and a
        # slot is exclusive, so the ranges must not overlap.
        ranges = [
            set(
                range(
                    vm_test.VM_SLOT_PORT_BASE + slot * vm_test.VM_SLOT_PORT_SPAN,
                    vm_test.VM_SLOT_PORT_BASE + (slot + 1) * vm_test.VM_SLOT_PORT_SPAN,
                )
            )
            for slot in range(8)
        ]
        for slot, owned in enumerate(ranges):
            self.assertIn(vm_test.slot_port(slot), owned)
            for other, others in enumerate(ranges):
                if other != slot:
                    self.assertFalse(owned & others)
        # The kernel hands its own ephemeral ports out of a disjoint range, so
        # no outgoing connection can be given a port a slot is about to use.
        low, high = (
            int(field)
            for field in Path("/proc/sys/net/ipv4/ip_local_port_range").read_text().split()
        )
        self.assertLess(max(max(owned) for owned in ranges), low)
        self.assertLess(max(max(owned) for owned in ranges), high)

    def test_a_range_another_account_holds_is_named_as_that_account(self) -> None:
        from vm_acceptance import slot_locking

        own = os.geteuid()
        directory = self._temp_dir()
        table = directory / "tcp"
        six = directory / "tcp6"
        header = b"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
        atomic_file.write_bytes(table, header + b"".join(
            f"  {index}: 0100007F:{port:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000 "
            f"{uid:5} 0 {index} 1\n".encode()
            for index, (port, uid) in enumerate(((21_000, own + 7), (21_001, own), (8080, own + 9)))))
        atomic_file.write_bytes(six, header + b"  0: 00000000000000000000000000000000:5216 "
                        + b"00000000000000000000000000000000:0000 0A 0:0 0:0 0 " + str(own + 8).encode()
                        + b" 0 9 1\n\xff\xfe not a socket line\n")
        self.assertEqual(slot_locking.port_owners(range(21_000, 21_064), (table, six, directory / "gone")),
                         {21_000: {own + 7}, 21_001: {own}, 21_014: {own + 8}})
        span = vm_test.VM_SLOT_PORT_SPAN
        with mock.patch.object(slot_locking, "TCP_TABLES", (table, six)), \
                mock.patch.object(slot_locking.socket, "socket") as sockets:
            sockets.return_value.bind.side_effect = OSError("taken")
            with self.assertRaisesRegex(RuntimeError, f"held by another account on this machine "
                                        rf"\(UID {own + 7}, {own + 8}\)"):
                slot_locking.slot_port(0)
            self.assertEqual(sockets.return_value.bind.call_count, span)
        with mock.patch.object(slot_locking, "TCP_TABLES", (directory / "gone",)), \
                mock.patch.object(slot_locking.socket, "socket") as sockets:
            sockets.return_value.bind.side_effect = OSError("taken")
            with self.assertRaisesRegex(RuntimeError, "has no free forwarding port"):
                slot_locking.slot_port(0)

    def test_guest_qmp_socket_uses_a_bounded_ephemeral_control_path(self) -> None:
        work = self._temp_dir() / ("long-mutator-worktree-" + "x" * 100)
        work.mkdir()
        self.assertGreaterEqual(len(bytes(work / "qmp.sock")), 108)
        guest = self.make_guest(work)
        try:
            self.assertLess(len(bytes(guest.qmp_path)), 108)
            self.assertFalse(guest.qmp_path.is_relative_to(work))
        finally:
            guest.stop()
        self.assertFalse(guest.control_directory.exists())

    def test_guest_stop_reaps_qemu_without_failing_the_layer_when_qmp_stalls(
        self,
    ) -> None:
        # A loaded host can starve QEMU's control plane after the scenario has already finished and
        # retained its artifacts, so teardown falls back to SIGKILL without altering the layer
        # verdict.
        guest, process = self._stoppable_guest()
        with mock.patch.object(
            guest, "qmp", side_effect=RuntimeError("QMP quit failed: timed out")
        ):
            guest.stop()
        process.kill.assert_called_once_with()
        process.wait.assert_called_once_with(timeout=dilated(QEMU_EXIT_SECONDS))
        self._assert_guest_cleaned_up(guest)

    def test_observation_write_failure_still_reaps_guest_and_closes_transports(self) -> None:
        guest, process = self._stoppable_guest(with_journal_follower=True)
        with (
            mock.patch.object(guest, "write_journal_observations", side_effect=OSError("disk full")),
            mock.patch.object(guest, "qmp") as qmp,
            mock.patch.object(guest.ssh_transport, "close") as close,
            self.assertRaisesRegex(OSError, "disk full"),
        ):
            guest.stop()
        qmp.assert_called_once_with("quit")
        process.wait.assert_called_once_with(timeout=20)
        close.assert_called_once_with()
        self._assert_guest_cleaned_up(guest)

    def test_guest_stop_still_fails_when_even_sigkill_cannot_reap_qemu(self) -> None:
        guest, process = self._stoppable_guest(
            wait_side_effect=subprocess.TimeoutExpired("qemu", 20)
        )
        with mock.patch.object(guest, "qmp", side_effect=RuntimeError("qmp failed")):
            with self.assertRaisesRegex(RuntimeError, "QEMU's exit after SIGKILL exceeded its"):
                guest.stop()
        process.kill.assert_called_once_with()
        self._assert_guest_cleaned_up(guest)

    def test_caret_analysis_locates_the_caret_and_the_text_it_stands_against(self) -> None:
        canvas = PpmCanvas(40, 40, (55, 59, 73)).fill_rect(10, 15, 18, 23, (244, 245, 248))
        # One channel off the declared caret color, which composition rounding
        # may cost and the analysis must still accept.
        canvas.fill_rect(20, 10, 22, 34, (154, 119, 255))
        # Conversation marks share the caret's exact accent but are several
        # small disconnected discs. Their combined outer bounds used to make
        # the field's real caret appear to stand at the marks' fixed column.
        for top in (2, 10, 18):
            canvas.fill_rect(2, top, 7, top + 5, vm_test.MUTATOR_CARET_COLOR)
        image = canvas.write(self._temp_dir() / "frame.ppm")
        caret = vm_test.caret_bounds(image)
        self.assertEqual(caret, (20, 10, 21, 33))
        self.assertIsNone(vm_test.caret_bounds(image, rows=(0, 9)))
        self.assertEqual(vm_test.caret_bounds(image, rows=(10, 33)), caret)
        self.assertEqual(vm_test.message_text_right_edge(image, caret), 17)
        self.assertIsNone(vm_test.message_text_right_edge(image, caret, span=2))

    def test_caret_analysis_rejects_colors_that_are_not_the_caret(self) -> None:
        image = PpmCanvas(8, 4, (153, 120, 251)).write(self._temp_dir() / "frame.ppm")
        self.assertIsNone(vm_test.caret_bounds(image))

    def test_new_app_caret_analysis_uses_its_compact_text_colored_style(self) -> None:
        image = (
            PpmCanvas(40, 40, (20, 22, 28))
            .fill_rect(
                23,
                11,
                23 + vm_test.MUTATOR_NEW_APP_CARET_WIDTH,
                11 + vm_test.MUTATOR_NEW_APP_CARET_HEIGHT,
                vm_test.MUTATOR_NEW_APP_CARET_COLOR,
            )
            .write(self._temp_dir() / "new-app-frame.ppm")
        )
        caret = vm_test.new_app_caret_bounds(image, rows=(10, 30))
        message_caret = vm_test.caret_bounds(image, rows=(10, 30))

        self.assertEqual(caret, (23, 11, 24, 28))
        self.assertIsNone(message_caret)

    def test_caret_analysis_does_not_join_thinking_dots_to_the_caret(self) -> None:
        canvas = PpmCanvas(80, 60, (55, 59, 73))
        for top in (4, 16, 28):
            canvas.fill_rect(5, top, 12, top + 7, vm_test.MUTATOR_CARET_COLOR)
        image = canvas.fill_rect(
            60,
            30,
            60 + vm_test.MUTATOR_CARET_WIDTH,
            30 + vm_test.MUTATOR_CARET_HEIGHT,
            vm_test.MUTATOR_CARET_COLOR,
        ).write(self._temp_dir() / "frame.ppm")
        self.assertEqual(vm_test.caret_bounds(image), (60, 30, 61, 53))

    def test_embedded_guest_programs_borrow_no_names_from_their_host_module(self) -> None:
        # Guest-embedded Python strings lack host module constants (like `ACTION_OUTCOME_TIMEOUT`),
        # so probes must not reference unembedded host globals.
        leaked: list[str] = []
        for module_path in sorted((vm_test.ROOT / "tests/vm/vm_acceptance").glob("*.py")):
            module = ast.parse(module_path.read_text(), str(module_path))
            host_names = {
                node.id for node in ast.walk(module)
                if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store)
            } | {
                alias.asname or alias.name
                for node in ast.walk(module)
                if isinstance(node, ast.ImportFrom)
                for alias in node.names
            }
            for node in ast.walk(module):
                if not (isinstance(node, ast.Constant) and isinstance(node.value, str)):
                    continue
                program = node.value
                if "import " not in program or "\n" not in program:
                    continue
                try:
                    guest = ast.parse(program)
                except SyntaxError:
                    continue
                bound = {
                    inner.id for inner in ast.walk(guest)
                    if isinstance(inner, ast.Name) and isinstance(inner.ctx, ast.Store)
                } | {
                    alias.asname or alias.name.split(".")[0]
                    for inner in ast.walk(guest)
                    if isinstance(inner, (ast.Import, ast.ImportFrom))
                    for alias in inner.names
                } | {
                    inner.arg for inner in ast.walk(guest) if isinstance(inner, ast.arg)
                } | {
                    inner.name for inner in ast.walk(guest)
                    if isinstance(inner, (ast.FunctionDef, ast.ClassDef))
                }
                used = {
                    inner.id for inner in ast.walk(guest)
                    if isinstance(inner, ast.Name) and isinstance(inner.ctx, ast.Load)
                }
                for name in sorted((used - bound) & host_names):
                    if name.isupper():
                        leaked.append(f"{module_path.name}:{node.lineno} uses host constant {name}")
        self.assertEqual(leaked, [])

    def test_bottom_region_comparison_ignores_only_the_bar_readings(self) -> None:
        width, height = 400, 40
        strip_bottom = height - 5

        def frame(
            path: Path,
            cursor_x: int,
            clock_color: tuple[int, int, int] | None,
            frame_rate: bool,
        ) -> Path:
            # A cursor slammed against the screen bottom: one bright pixel
            # inside the bar strip, left of everything the status area holds.
            canvas = PpmCanvas(width, height).set_pixel(cursor_x, height - 1, (242, 242, 242))
            if clock_color is not None:
                canvas.fill_rect(width - 30, strip_bottom, width - 10, strip_bottom + 1, clock_color)
            # The readout stands further left than the clock ever reaches, so
            # it is what proves the blanked span covers the whole status area.
            if frame_rate:
                canvas.fill_rect(
                    width - vm_test.BAR_FRAME_RATE_BOX_LEFT,
                    strip_bottom,
                    width - vm_test.BAR_FRAME_RATE_BOX_RIGHT,
                    strip_bottom + 1,
                    vm_test.BAR_FRAME_RATE_COLOR,
                )
            return canvas.write(path)

        work = self._temp_dir()
        plain = frame(work / "plain.ppm", cursor_x=50, clock_color=None, frame_rate=False)
        ticked = frame(
            work / "ticked.ppm",
            cursor_x=50,
            clock_color=vm_test.SHELL_TEXT_COLOR,
            frame_rate=True,
        )
        moved = frame(
            work / "moved.ppm",
            cursor_x=60,
            clock_color=vm_test.SHELL_TEXT_COLOR,
            frame_rate=True,
        )
        antialiased = frame(
            work / "antialiased.ppm",
            cursor_x=50,
            # Real DETAIL_FONT glyphs are antialiased and their exact
            # digits can leave few pixels at the foreground color. This
            # deliberately measures visible blended ink instead.
            clock_color=(134, 134, 134),
            frame_rate=False,
        )
        self.assertEqual(
            vm_test.ppm_region_beyond_the_bar_readings(plain, minimum_y=2),
            vm_test.ppm_region_beyond_the_bar_readings(ticked, minimum_y=2),
        )
        self.assertNotEqual(
            vm_test.ppm_region(plain, minimum_y=2),
            vm_test.ppm_region(ticked, minimum_y=2),
        )
        # The bottom-edge cursor stays part of the comparison: consumed
        # pointer input still shows up as a difference.
        self.assertNotEqual(
            vm_test.ppm_region_beyond_the_bar_readings(moved, minimum_y=2),
            vm_test.ppm_region_beyond_the_bar_readings(ticked, minimum_y=2),
        )
        # Clock and frame-rate boxes must remain disjoint so neutral frame-rate readout gray is
        # never counted toward the clock pixel threshold.
        self.assertGreaterEqual(
            vm_test.BAR_FRAME_RATE_BOX_RIGHT, vm_test.BAR_CLOCK_BOX_WIDTH
        )
        self.assertEqual(
            vm_test.bar_frame_rate_pixels(ticked),
            vm_test.BAR_FRAME_RATE_BOX_LEFT - vm_test.BAR_FRAME_RATE_BOX_RIGHT,
        )
        self.assertEqual(vm_test.bar_frame_rate_pixels(plain), 0)
        self.assertEqual(vm_test.bar_clock_pixels(ticked), 20)
        self.assertEqual(vm_test.bar_clock_pixels(antialiased), 20)
        self.assertEqual(vm_test.bar_clock_pixels(plain), 0)
        # 20 visible pixels suffice for a clock whether raster phase leaves opaque cores or blended
        # ink; the old 30-exact-pixel cutoff depended on which digits rendered and failed valid
        # frames.
        self.assertTrue(
            vm_test.bar_clock_is_drawn(ticked),
            "antialiased digit shapes with fewer than 30 exact pixels are still a clock",
        )
        self.assertTrue(
            vm_test.bar_clock_is_drawn(antialiased),
            "a clock with only blended glyph coverage is still present",
        )
        self.assertFalse(vm_test.bar_clock_is_drawn(plain))

    def test_full_vm_pointer_region_ignores_the_terminal_caret(self) -> None:
        width, height = 1280, 800

        def frame(path: Path, *, caret: bool, cursor_x: int) -> Path:
            canvas = PpmCanvas(width, height).set_pixel(cursor_x, height - 1, (242, 242, 242))
            if caret:
                canvas.set_pixel(426, 651, (242, 242, 242))
            return canvas.write(path)

        work = self._temp_dir()
        steady = frame(work / "steady.ppm", caret=False, cursor_x=50)
        blink = frame(work / "blink.ppm", caret=True, cursor_x=50)
        moved = frame(work / "moved.ppm", caret=True, cursor_x=60)

        self.assertEqual(
            vm_test.full_vm_pointer_region(steady),
            vm_test.full_vm_pointer_region(blink),
        )
        self.assertNotEqual(
            vm_test.full_vm_pointer_region(blink),
            vm_test.full_vm_pointer_region(moved),
        )

    def test_fresh_observer_attachment_resets_both_relative_baselines(self):
        guest = idle_guest(self.addCleanup)
        guest.ssh_transport = object()
        guest.work = Path("/fixture")
        guest.observation_directory = None
        guest.relative_pointer_expected = (100, -70)
        old = object()
        guest.relative_pointer_identity = old
        follower = mock.Mock()
        new = object()
        follower.relative_identity.return_value = new
        with mock.patch.object(guest_lifecycle, "InputStateFollower", return_value=follower), mock.patch.object(guest_lifecycle, "JournalFollower"):
            guest._start_observers(publish=False)
            self.assertEqual(guest.relative_pointer_expected, (0, 0))
            self.assertIs(guest.relative_pointer_identity, new)
            guest.write_journal_observations = lambda: None
            self.assertIsNone(guest._close_observers())
            self.assertIsNone(guest.relative_pointer_identity)

    def test_a_lost_observer_report_never_resends_the_mouse(self):
        from vm_acceptance import pointer
        from scripted_guest import ScriptedClock
        clock = ScriptedClock()
        class Guest(RelativeObserverGuest):
            def wait_for_relative_pointer_delivery(self, _seconds):
                clock.charge("lost observation", 1)
                raise RuntimeError("the input observer was replaced; movement it did not see cannot be counted")

        guest = Guest()
        with self.assertRaisesRegex(RuntimeError, "observer was replaced.*cannot be counted"):
            pointer.move_mouse_relative(guest, 20, 0, maximum_step=20, settle=0, clock=clock.timing())
        self.assertEqual([delta for batch, _ in guest.sent for delta in batch], [(20, 0)])
        self.assertEqual(guest.relative_pointer_expected, (20, 0))

    def test_the_marks_strip_holds_the_mark_and_neither_cursor_nor_clock(self) -> None:
        width, height = 400, 80
        left, right = vm_test.MENU_MARK_COLUMNS

        def frame(path: Path, mark_row: int, cursor: bool, clock: bool) -> Path:
            canvas = PpmCanvas(width, height).fill_rect(
                left + 1, mark_row, right - 1, mark_row + 1, (116, 178, 102)
            )
            # The pointer clamped into the bottom-left corner: its arrow stands
            # in the bar's own bottom rows, left of where the mark ever goes.
            if cursor:
                canvas.fill_rect(0, height - 1, left, height, (242, 242, 242))
            if clock:
                canvas.fill_rect(width - 30, height - 5, width - 10, height - 4, (222, 222, 222))
            return canvas.write(path)

        work = self._temp_dir()
        bar = height - vm_test.MENU_BAR_HEIGHT
        resting = frame(work / "resting.ppm", bar + 10, cursor=True, clock=True)
        floating = frame(work / "floating.ppm", bar + 7, cursor=True, clock=True)
        # A mark three rows higher is exactly what the strip must catch.
        self.assertNotEqual(
            vm_test.menu_mark_strip(resting),
            vm_test.menu_mark_strip(floating),
        )
        still = frame(work / "still.ppm", bar + 10, cursor=False, clock=False)
        self.assertEqual(
            vm_test.menu_mark_strip(resting),
            vm_test.menu_mark_strip(still),
        )

    def test_frame_comparison_ignores_only_the_caret_and_the_bar_clock(self) -> None:
        width, height = 40, 80
        field = (55, 59, 73)

        def frame(path: Path, caret: bool, bubble: bool, clock: bool) -> Path:
            canvas = PpmCanvas(width, height, field)
            if caret:
                canvas.fill_rect(20, 10, 22, 34, (153, 120, 255))
            if bubble:
                canvas.fill_rect(2, 2, 30, 6, (99, 72, 210))
            if clock:
                canvas.fill_rect(25, height - 10, 35, height - 4, (222, 222, 222))
            return canvas.write(path)

        work = self._temp_dir()
        shown = frame(work / "shown.ppm", caret=True, bubble=False, clock=False)
        hidden = frame(work / "hidden.ppm", caret=False, bubble=False, clock=False)
        answered = frame(work / "answered.ppm", caret=False, bubble=True, clock=False)
        ticked = frame(work / "ticked.ppm", caret=False, bubble=False, clock=True)
        self.assertNotEqual(shown.read_bytes(), hidden.read_bytes())
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(shown, hidden))
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(hidden, shown))
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(shown, shown))
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(hidden, hidden))
        moved = PpmCanvas(width, height, field).fill_rect(
            30, 10, 32, 34, (153, 120, 255)
        ).write(work / "moved.ppm")
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(shown, moved))
        self.assertNotEqual(ticked.read_bytes(), hidden.read_bytes())
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(ticked, hidden))
        self.assertFalse(vm_test.frames_differ_beyond_the_caret_and_clock(ticked, shown))
        # A modal veil alters the caret's color so the ordinary locator misses it; a caller that
        # fenced the caret pre-veil can still exclude its known box.
        dimmed_hidden = frame(
            work / "dimmed-hidden.ppm", caret=False, bubble=False, clock=False
        )
        dimmed_shown = PpmCanvas(width, height, field).fill_rect(
            20, 10, 22, 34, (74, 59, 96)
        ).write(work / "dimmed-shown.ppm")
        self.assertTrue(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                dimmed_shown, dimmed_hidden
            )
        )
        self.assertFalse(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                dimmed_shown,
                dimmed_hidden,
                known_caret=(20, 10, 21, 33),
            )
        )
        self.assertTrue(vm_test.frames_differ_beyond_the_caret_and_clock(answered, hidden))
        self.assertTrue(vm_test.frames_differ_beyond_the_caret_and_clock(answered, shown))
        self.assertTrue(vm_test.frames_differ_beyond_the_caret_and_clock(answered, ticked))

    def test_frame_comparison_takes_a_caret_a_veil_has_darkened(self) -> None:
        """The widget picker's veil darkens the caret so caret_bounds returns None, causing raw
        fallback to misread blinks as selection redraws; callers carry in the pre-veil caret box
        since the caret cannot move while veiled.
        """
        width, height = 40, 80
        veiled_field = (31, 33, 41)
        veiled_caret = (85, 67, 142)
        caret_rect = (20, 10, 21, 33)

        def frame(path: Path, caret: bool, region: bool) -> Path:
            canvas = PpmCanvas(width, height, veiled_field)
            if caret:
                canvas.fill_rect(20, 10, 22, 34, veiled_caret)
            if region:
                canvas.fill_rect(2, 2, 30, 6, (55, 59, 73))
            return canvas.write(path)

        work = self._temp_dir()
        pointed = frame(work / "pointed.ppm", caret=False, region=False)
        restored = frame(work / "restored.ppm", caret=True, region=False)
        parent = frame(work / "parent.ppm", caret=True, region=True)
        self.assertIsNone(vm_test.caret_bounds(pointed))
        self.assertIsNone(vm_test.caret_bounds(restored))
        self.assertTrue(
            vm_test.frames_differ_beyond_the_caret_and_clock(pointed, restored)
        )
        self.assertFalse(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                pointed, restored, known_caret=caret_rect
            )
        )
        self.assertFalse(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                restored, pointed, known_caret=caret_rect
            )
        )
        self.assertTrue(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                pointed, parent, known_caret=caret_rect
            )
        )
        self.assertTrue(
            vm_test.frames_differ_beyond_the_caret_and_clock(
                restored, parent, known_caret=caret_rect
            )
        )

    def test_mapped_window_rectangle_reads_the_newest_record_per_application(self) -> None:
        journal = "\n".join(
            [
                mapped_window_event("terminal", 0, 0, width=900, height=600, window=1, timestamp="t", level="INFO"),
                journal_line("application_configured", application_id="mutator"),
                mapped_window_event("mutator", 300, 200, width=900, height=600, window=2, timestamp="t", level="INFO"),
                mapped_window_event("terminal", 120, 60, width=900, height=600, window=3, timestamp="t", level="INFO"),
            ]
        )
        self.assertEqual(
            vm_test.mapped_window_rectangle(journal, "terminal"), (120, 60, 900, 600)
        )
        self.assertEqual(
            vm_test.mapped_window_rectangle(journal, "mutator"), (300, 200, 900, 600)
        )
        self.assertIsNone(vm_test.mapped_window_rectangle(journal, "unmanaged"))

    def test_mapped_window_rectangle_forgets_only_the_closed_instance(self) -> None:
        journal = "\n".join(
            [
                mapped_window_event("mutator", 299, 46, window=4),
                mapped_window_event("mutator", 18, 46, window=9),
                unmapped_window_event("mutator", window=9, windows=2),
            ]
        )

        self.assertEqual(
            vm_test.mapped_window_rectangle(journal, "mutator"),
            (299, 46, 980, 720),
        )

    def test_mapped_window_rectangle_keeps_legacy_newest_record_behavior(self) -> None:
        journal = "\n".join(
            [
                mapped_window_event("mutator", 10, 20, width=900, height=600),
                mapped_window_event("mutator", 30, 40, width=900, height=600),
            ]
        )

        self.assertEqual(
            vm_test.mapped_window_rectangle(journal, "mutator"),
            (30, 40, 900, 600),
        )

    def test_surviving_mapped_window_rectangle_retires_maps_in_order(self) -> None:
        long_lived = "\n".join(
            [
                mapped_window_event("mutator", 300, 46, timestamp="t", level="INFO"),
                mapped_window_event("seedterm", 170, 73, timestamp="t", level="INFO"),
            ]
        )
        self.assertEqual(
            vm_test.surviving_mapped_window_rectangle(long_lived, "mutator"),
            (300, 46, 980, 720),
        )

        second_window = "\n".join(
            [long_lived, mapped_window_event("mutator", 18, 46, timestamp="t", level="INFO")]
        )
        self.assertEqual(
            vm_test.surviving_mapped_window_rectangle(second_window, "mutator"),
            (18, 46, 980, 720),
        )

        second_window_closed = "\n".join(
            [second_window, unmapped_window_event("mutator", windows=2, timestamp="t", level="INFO")]
        )
        self.assertEqual(
            vm_test.surviving_mapped_window_rectangle(second_window_closed, "mutator"),
            (300, 46, 980, 720),
        )

        every_window_closed = "\n".join(
            [second_window_closed, unmapped_window_event("mutator", windows=2, timestamp="t", level="INFO")]
        )
        self.assertIsNone(
            vm_test.surviving_mapped_window_rectangle(every_window_closed, "mutator")
        )
        self.assertEqual(
            vm_test.surviving_mapped_window_rectangle(every_window_closed, "seedterm"),
            (170, 73, 980, 720),
        )

    def test_surviving_mapped_window_rectangle_uses_exact_window_identity(self) -> None:
        journal = "\n".join(
            [
                mapped_window_event("mutator", 299, 46, window=4),
                mapped_window_event("mutator", 18, 46, window=9),
                unmapped_window_event("mutator", window=4, windows=1),
            ]
        )

        self.assertEqual(
            vm_test.surviving_mapped_window_rectangle(journal, "mutator"),
            (18, 46, 980, 720),
        )

    def test_application_started_pids_ignore_the_broker_trace_span(self) -> None:
        def started(application_id: str, pid: int, broker_pid: int) -> str:
            return journal_line(
                "application_process_started",
                prefix="Aug 15 host seeddesk[7]: ",
                timestamp="t",
                level="INFO",
                target="seeddesk::compositor",
                span={"pid": broker_pid},
                spans=[{"pid": broker_pid}],
                application_id=application_id,
                pid=pid,
            )

        def connected(application_id: str, pid: int, launch_pid: int) -> str:
            return journal_line(
                "wayland_client_connected",
                prefix="Aug 15 host seeddesk[7]: ",
                timestamp="t",
                level="INFO",
                target="seeddesk::compositor",
                span={"pid": 7},
                pid=pid,
                application_id=f'Some("{application_id}")',
                launch_pid=f"Some({launch_pid})",
            )

        journal = "\n".join(
            [
                started("calculator", 101, 7),
                connected("calculator", 102, 101),
                started("terminal", 150, 7),
                connected("terminal", 151, 150),
                'not json "event":"application_process_started"',
                started("calculator", 202, 7),
                connected("calculator", 203, 202),
            ]
        )

        self.assertEqual(
            vm_test.application_started_pids(journal, "calculator"), [101, 202]
        )
        self.assertEqual(
            vm_test.application_client_pid(journal, "calculator", 101), 102
        )
        self.assertEqual(
            vm_test.application_client_pid(journal, "calculator", 202), 203
        )
        self.assertIsNone(
            vm_test.application_client_pid(journal, "calculator", 150)
        )

    def test_latest_wayland_socket_reads_the_newest_structured_event(self) -> None:
        def exposed(path: str, broker_pid: int) -> str:
            return journal_line(
                "wayland_socket_exposed",
                prefix="Aug 15 host seeddesk[7]: ",
                timestamp="t",
                level="INFO",
                target="seeddesk::compositor",
                span={"pid": broker_pid},
                path=path,
                uid=1000,
            )

        guest = ssh_guest(
            stdout="\n".join(
                [
                    exposed("/run/seeddesk/wayland-0", 7),
                    "an unrelated journal message",
                    exposed("/run/seeddesk/wayland-1", 8),
                ]
            ),
            journal_follower=None,
        )

        self.assertEqual(
            vm_test.latest_wayland_socket(guest),
            Path("/run/seeddesk/wayland-1"),
        )

    def test_mutator_pointer_geometry_cache_follows_layout_publications(self) -> None:
        geometry = {
            "outputs": [
                {
                    "name": "card0-Virtual-1",
                    "guest_rectangle": {"x": 0, "y": 0, "width": 1280, "height": 800},
                    "snapshot": {"width": 1280, "height": 800},
                }
            ]
        }
        queries = 0

        def ssh(command: str, **_kwargs: object) -> subprocess.CompletedProcess[str]:
            nonlocal queries
            if "--output-layout" not in command:
                raise AssertionError(command)
            queries += 1
            return completed(json.dumps(geometry))

        guest = ssh_guest(
            ssh,
            observations=ready_observation_epoch(),
            transport_metrics=vm_test.TransportMetrics(),
        )
        socket = journal_line("wayland_socket_exposed", path="/run/user/1000/wayland-1") + "\n"
        first_layout = socket + '{"event":"output_layout_changed"}\n'
        second_layout = first_layout + '{"event":"output_layout_changed"}\n'

        first = pointer.guest_pointer_space(guest, first_layout)
        cached = pointer.guest_pointer_space(guest, first_layout)
        refreshed = pointer.guest_pointer_space(guest, second_layout)

        self.assertEqual(first, cached)
        self.assertEqual(first, refreshed)
        self.assertEqual(queries, 2)
        self.assertEqual(
            guest.transport_metrics.mutator_pointer_geometry_queries, 2
        )
        self.assertEqual(
            guest.transport_metrics.mutator_pointer_geometry_cache_hits, 1
        )
        self.assertEqual(
            guest.transport_metrics.mutator_pointer_geometry_invalidations, 1
        )

    def test_a_lost_pointer_is_judged_on_the_fenced_journal(self) -> None:
        """Without fencing the journal follower before judging an unanswered probe, a
        mutator_pointer_leave not yet streamed is missed and a lost pointer is mistaken for a late
        answer.
        """
        published = (
            "mutator_pointer_enter x=867.0 y=84.0\n"
            "mutator_pointer_probe button=275 x=867.0 y=84.0 target=None\n"
            "mutator_pointer_leave\n"
        )
        streamed = published.removesuffix("mutator_pointer_leave\n")
        reads: list[bool] = []

        def snapshot(_guest: object, *, synchronized: bool = True) -> str:
            reads.append(synchronized)
            return published if synchronized else streamed

        self.assertFalse(mutator_pointer.pointer_left(streamed))
        with mock.patch.object(mutator_pointer, "journal_snapshot", side_effect=snapshot):
            journal, lost = mutator_pointer.pointer_lost(object())
        self.assertTrue(lost)
        self.assertEqual(journal, published)
        self.assertEqual(reads, [True])

    def test_guest_requires_qemu_and_kernel_release_evidence(self) -> None:
        """Either half missing keeps the conservative recovery transition."""
        guest = idle_guest(self.addCleanup)
        follower = mock.Mock()
        guest.input_state_follower = follower

        guest.pointer_button_mask = None
        follower.acknowledged_state.return_value = (True, False)
        self.assertFalse(guest.pointer_button_release_is_acknowledged(0x112))

        guest.pointer_button_mask = 4
        self.assertFalse(guest.pointer_button_release_is_acknowledged(0x112))

        guest.pointer_button_mask = 0
        follower.acknowledged_state.return_value = (True, True)
        self.assertFalse(guest.pointer_button_release_is_acknowledged(0x112))

        follower.acknowledged_state.return_value = (True, False)
        self.assertTrue(guest.pointer_button_release_is_acknowledged(0x112))

    def test_drag_probe_evidence_is_retained_with_the_vm_artifacts(self) -> None:
        work = self._temp_dir()
        recorded: list[str] = []

        def ssh(command: str, *, check: bool) -> subprocess.CompletedProcess[str]:
            recorded.append(command)
            if check:
                raise AssertionError("evidence capture must not mask a probe failure")
            return completed(
                "probe.log 9 bytes\n\n== probe.log ==\naccepted\n",
                "bounded warning\n",
            )

        guest = ssh_guest(ssh, work=work)
        state = "/tmp/probe state's"
        failure_artifacts.retain_dnd_probe_evidence(
            guest, state, "wayland-dnd-target"
        )

        self.assertEqual(len(recorded), 1)
        self.assertIn(shlex.quote(state), recorded[0])
        for entry in ("probe.log", "status", "source-events", "received"):
            self.assertIn(entry, recorded[0])
        self.assertIn("tail -c 32768", recorded[0])
        retained = (work / "wayland-dnd-target-probe-state.txt").read_text(encoding="utf-8")
        self.assertIn("== probe.log ==\naccepted", retained)
        self.assertIn("== ssh stderr ==\nbounded warning", retained)

    def test_a_caret_departure_never_accepts_stable_pre_action_frames(self) -> None:
        """A loaded UI may draw the old caret twice before consuming its key."""
        before = (10, 20, 11, 43)
        after = (18, 20, 19, 43)
        guest = mock.Mock(work=self._temp_dir())
        with (
            mock.patch.object(
                visual,
                "caret_bounds",
                side_effect=[before, before, None, after],
            ),
            mock.patch.object(visual.time, "sleep"),
        ):
            frame, caret = visual.settle_caret_departure(
                guest, "caret-departure", (20, 43), before[0]
            )

        self.assertEqual(caret, after)
        self.assertEqual(frame.name, "caret-departure-3.ppm")
        self.assertEqual(guest.hmp.call_count, 4)

    def test_wayland_dnd_wait_rechecks_a_marker_after_loaded_transport(self) -> None:

        guest = ssh_guest(
            mock.Mock(
                side_effect=[
                    completed(stderr="transport delayed", returncode=1),
                    completed(),
                ]
            )
        )

        self.assertTrue(
            journal_observation.wait_for_guest_path(
                guest,
                "/tmp/seeddesk-dnd-probe/target/received",
                present=True,
                seconds=1.0,
            )
        )
        first_command = guest.ssh.call_args_list[0].args[0]
        self.assertIn(f"for _ in $(seq {int(dilated(1.0) / 0.25)})", first_command)
        # sleep: exempt asserts the guest-side retry, which a guest that announces nothing keeps
        self.assertIn("sleep 0.25", first_command)
        self.assertEqual(
            guest.ssh.call_args_list[1],
            mock.call(
                "test -e /tmp/seeddesk-dnd-probe/target/received",
                check=False,
            ),
        )

    def test_guest_path_wait_stops_inside_the_same_guest_command(self) -> None:
        """A fixture failure must not need a second SSH round trip to wake a wait."""

        guest = ssh_guest(returncode=42)

        with mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0):
            self.assertFalse(
                vm_test.wait_for_guest_path(
                    guest,
                    "/tmp/seeddesk-state/ready",
                    present=True,
                    seconds=1.0,
                    stop_path="/tmp/seeddesk-state/status marker",
                    interval=0.05,
                )
            )
        self.assertEqual(guest.ssh.call_count, 1)
        command = guest.ssh.call_args.args[0]
        self.assertIn("for _ in $(seq 20)", command)
        self.assertIn("test -e '/tmp/seeddesk-state/status marker' && exit 42", command)
        # sleep: exempt asserts the guest-side retry, which a guest that announces nothing keeps
        self.assertIn("sleep 0.05", command)

    def test_guest_path_wait_resolves_only_the_fixed_runtime_uid(self) -> None:
        guest = ssh_guest()

        self.assertTrue(
            vm_test.wait_for_guest_path(
                guest,
                "/run/user/$(id -u)/seeddesk-vm-clipboard-focused/mapped",
                present=True,
                seconds=0,
            )
        )
        command = guest.ssh.call_args.args[0]
        self.assertEqual(
            command,
            'test -e /run/user/"$(id -u)"/seeddesk-vm-clipboard-focused/mapped',
        )
        self.assertNotIn("sleep", command)

    def test_window_frame_bounds_measures_the_window_and_not_its_shadow(self) -> None:
        width, height = 300, 200
        # Models a shadowed window scanout: shadow (10px) fades from black to desktop background
        # around the frame, while offset shifts the surface from its declared geometry—the defect
        # window_frame_bounds must expose.
        def frame(path: Path, rectangle: tuple[int, int, int, int], offset: int) -> Path:
            shadow = 10
            canvas = PpmCanvas(width, height, vm_test.DESKTOP_BACKGROUND_COLOR)
            window_x, window_y, window_width, window_height = rectangle
            left, top = window_x + offset, window_y + offset
            for y in range(max(top - shadow, 0), min(top + window_height + shadow, height)):
                for x in range(max(left - shadow, 0), min(left + window_width + shadow, width)):
                    if left <= x < left + window_width and top <= y < top + window_height:
                        continue
                    reach = max(
                        left - x, x - (left + window_width - 1), top - y, y - (top + window_height - 1)
                    )
                    gray = vm_test.DESKTOP_BACKGROUND_COLOR[0] * reach // shadow
                    canvas.set_pixel(x, y, (gray, gray, gray))
            canvas.fill_rect(left, top, left + window_width, top + 30, (222, 221, 218))
            canvas.fill_rect(left, top + 30, left + window_width, top + window_height, (23, 20, 33))
            return canvas.write(path)

        rectangle = (40, 30, 200, 120)
        work = self._temp_dir()
        placed = frame(work / "placed.ppm", rectangle, offset=0)
        self.assertEqual(
            vm_test.window_frame_bounds(placed, rectangle), (30, 40, 239)
        )
        # A surface drawn at the rectangle instead of at the origin its
        # declared geometry lands there: every edge a shadow off, and the
        # shadow itself never mistaken for the window.
        shifted = frame(work / "shifted.ppm", rectangle, offset=10)
        self.assertEqual(
            vm_test.window_frame_bounds(shifted, rectangle), (40, 50, 249)
        )
        self.assertIsNone(
            vm_test.window_frame_bounds(placed, (40, 160, 200, 30))
        )

    def test_seedterm_frame_bounds_accounts_for_its_server_title_bar(self) -> None:
        width, height = 300, 200
        outer = (40, 30, 200, 120)

        def frame(path: Path, offset: int) -> Path:
            left, top = outer[0] + offset, outer[1] + offset
            title_bottom = top + vm_test.WINDOW_TITLE_BAR_HEIGHT
            return (
                PpmCanvas(width, height, vm_test.DESKTOP_BACKGROUND_COLOR)
                .fill_rect(left, top, left + outer[2], title_bottom, vm_test.WINDOW_TITLE_BAR_COLOR)
                .fill_rect(left, title_bottom, left + outer[2], top + outer[3], (23, 20, 33))
                .write(path)
            )

        work = self._temp_dir()
        self.assertEqual(
            shell_session.seedterm_frame_bounds(frame(work / "placed.ppm", 0), outer),
            (30, 40, 239),
        )
        self.assertEqual(
            shell_session.seedterm_frame_bounds(frame(work / "shifted.ppm", 10), outer),
            (40, 50, 249),
        )

    def test_cursor_analysis_finds_the_whole_arrow_and_nothing_else(self) -> None:
        width, height = 60, 60
        terminal = (255, 255, 255)

        def frame(path: Path, hotspot: tuple[int, int] | None, glyph: bool) -> Path:
            canvas = PpmCanvas(width, height, terminal)
            if hotspot:
                # Each color one channel off what the generation declared,
                # which composition rounding may cost and the analysis must
                # still accept.
                canvas.paint_cursor(hotspot, (1, 0, 0), (242, 241, 242))
            if glyph:
                # An antialiased glyph pixel on exactly the outline's gray.
                canvas.set_pixel(5, 5, (242, 242, 242))
            return canvas.write(path)

        whole = (0, 0, width - 1, height - 1)
        work = self._temp_dir()
        drawn = frame(work / "drawn.ppm", hotspot=(20, 12), glyph=True)
        self.assertEqual(vm_test.cursor_tip(drawn, whole), (20, 12))
        self.assertEqual(vm_test.cursor_tip(drawn, (18, 10, 40, 45)), (20, 12))
        self.assertIsNone(vm_test.cursor_tip(drawn, (0, 0, 19, 59)))
        self.assertIsNone(
            vm_test.cursor_tip(frame(work / "text.ppm", hotspot=None, glyph=True), whole)
        )

    def test_cursor_analysis_distinguishes_the_pointing_hand_from_the_arrow(self) -> None:
        width, height = 70, 60
        background = (35, 103, 165)
        hotspot = (30, 12)

        def write(path: Path, *, hand: bool) -> Path:
            canvas = PpmCanvas(width, height, background)
            if hand:
                for row in range(
                    vm_test.POINTING_HAND_STEM_TOP,
                    vm_test.POINTING_HAND_STEM_TOP
                    + vm_test.POINTING_HAND_STEM_ROWS,
                ):
                    y = hotspot[1] + row
                    for dx, color in (
                        (-2, (183, 182, 182)),
                        (-1, (1, 0, 1)),
                        (0, (0, 1, 0)),
                        (1, (182, 182, 181)),
                    ):
                        canvas.set_pixel(hotspot[0] + dx, y, color)
                palm = hotspot[1] + vm_test.POINTING_HAND_PALM_ROW
                canvas.set_pixel(hotspot[0] - 6, palm, (228, 227, 228))
                canvas.fill_rect(hotspot[0] - 5, palm, hotspot[0] + 10, palm + 1, (15, 14, 15))
                canvas.set_pixel(hotspot[0] + 10, palm, (242, 242, 241))
            else:
                canvas.paint_cursor(hotspot)
            return canvas.write(path)

        whole = (0, 0, width - 1, height - 1)
        work = self._temp_dir()
        hand = write(work / "hand.ppm", hand=True)
        arrow = write(work / "arrow.ppm", hand=False)
        self.assertEqual(vm_test.pointing_hand_tip(hand, whole), hotspot)
        self.assertIsNone(vm_test.pointing_hand_tip(arrow, whole))
        self.assertIsNone(
            vm_test.pointing_hand_tip(hand, (0, 0, hotspot[0] - 1, height - 1))
        )

    def test_a_resize_zones_arrow_reports_the_pointer_it_is_centered_on(self) -> None:
        width, height = 200, 200
        background = (30, 30, 30)

        def frame(path: Path, marks: list[tuple[int, int]]) -> Path:
            canvas = PpmCanvas(width, height, background)
            for x, y in marks:
                canvas.set_pixel(x, y, vm_test.CURSOR_OUTLINE_COLOR)
            return canvas.write(path)

        # A double-headed arrow as the generation draws one: symmetric about
        # the hotspot, which is what makes its middle the pointer position.
        hotspot = (100, 100)
        arrow = [(hotspot[0], hotspot[1] + step) for step in range(-9, 10)]
        arrow += [
            (hotspot[0] + across, hotspot[1] + down)
            for across in (-2, -1, 1, 2)
            for down in (-7, 7)
        ]
        whole = (0, 0, width - 1, height - 1)
        work = self._temp_dir()
        drawn = frame(work / "resize.ppm", arrow)
        self.assertEqual(vm_test.resize_arrow_tip(drawn, whole), hotspot)
        self.assertIsNone(
            vm_test.resize_arrow_tip(frame(work / "empty.ppm", []), whole),
            "a pointer that is really not drawn is still not drawn",
        )
        # Window content in the outline's own gray is not one shape centered
        # on anything, and its middle names a position nothing is at.
        spread = [(4, 4), (5 + vm_test.RESIZE_ARROW_REACH, 4)]
        self.assertIsNone(
            vm_test.resize_arrow_tip(frame(work / "content.ppm", spread), whole),
            "a patch wider than any arrow is content, not the pointer",
        )
        # An arrow the search runs out of room for is measured from an edge
        # that cut it, so it says nothing about where its middle was.
        self.assertIsNone(
            vm_test.resize_arrow_tip(drawn, (0, 0, width - 1, hotspot[1] + 4)),
            "a shape running into the edge of the search is not read",
        )
        self.assertIsNone(
            vm_test.resize_arrow_tip(
                frame(work / "clipped.ppm", [(0, y) for y in range(20, 30)]), whole
            ),
            "a shape running into the screen's own edge is not read either",
        )

    def test_changed_pixels_leave_the_self_repainting_bar_out(self) -> None:
        width, height = 40, 20 + vm_test.MENU_BAR_HEIGHT

        def frame(path: Path, block: bool, clock: bool) -> Path:
            canvas = PpmCanvas(width, height, (255, 255, 255))
            if block:
                canvas.fill_rect(6, 4, 16, 9, (40, 40, 40))
            if clock:
                canvas.fill_rect(0, height - 2, 30, height - 1, (222, 222, 222))
            return canvas.write(path)

        work = self._temp_dir()
        plain = frame(work / "plain.ppm", block=False, clock=False)
        ticked = frame(work / "ticked.ppm", block=False, clock=True)
        drawn = frame(work / "drawn.ppm", block=True, clock=True)
        self.assertEqual(vm_test.changed_pixels_above_the_bar(plain, plain), 0)
        self.assertNotEqual(plain.read_bytes(), ticked.read_bytes())
        self.assertEqual(vm_test.changed_pixels_above_the_bar(plain, ticked), 0)
        self.assertEqual(vm_test.changed_pixels_above_the_bar(plain, drawn), 50)
        self.assertEqual(vm_test.changed_pixels_above_the_bar(drawn, plain), 50)

    def test_the_guests_host_key_is_made_once_and_every_client_pins_it(self) -> None:
        root = self._temp_dir()
        cache = root / "cache"
        work = root / "work"
        work.mkdir()
        with mock.patch.object(provisioning, "CACHE", cache):
            harness, _ = vm_test.ensure_ssh_key()
            host = vm_test.ensure_guest_host_key()
            self.assertEqual(vm_test.ensure_guest_host_key(), host)
            pair = cache / configuration.GUEST_HOST_KEY_NAME
            self.assertEqual(pair.parent, harness.parent)
            self.assertEqual(pair.stat().st_mode & 0o777, 0o600)
            self.assertEqual(host.private, pair.read_text(encoding="ascii"))
            self.assertEqual(host.public.split()[0], "ssh-ed25519")
            self.assertEqual(len(host.public.split()), 2)
            (cache / (configuration.GUEST_HOST_KEY_NAME + ".pub")).unlink()
            with self.assertRaisesRegex(RuntimeError, "only half of the guests' SSH host key pair"):
                vm_test.ensure_guest_host_key()
        with mock.patch.object(guest_lifecycle, "slot_port", return_value=2222):
            guest = vm_test.Guest(
                argparse.Namespace(mode="vkms"), work,
                type("UnlaunchedSlot", (), {"index": 0, "pass_fds": ()})(),
                Path("/nonexistent/provisioned.qcow2"), harness, "cache-key",
                host_public_key=host.public + " a comment",
            )
        try:
            self.assertEqual((work / "known_hosts").read_text(encoding="utf-8"),
                             f"seeddesk-vm-guest {host.public}\n")
        finally:
            guest.stop()
        options = configuration.guest_host_key_options(Path("/run/known_hosts"))
        self.assertEqual(options, [
            "-o", "StrictHostKeyChecking=yes", "-o", "HostKeyAlias=seeddesk-vm-guest",
            "-o", "UserKnownHostsFile=/run/known_hosts", "-o", "GlobalKnownHostsFile=/dev/null",
        ])
        for command in (
            provisioning.ssh_look.__code__, provisioning.ssh_command.__code__, provisioning.copy_guest_file.__code__,
        ):
            self.assertIn("guest_host_key_options", command.co_names)
            self.assertNotIn("StrictHostKeyChecking=no", command.co_consts)

    def test_generated_ssh_key_is_compared_without_its_optional_comment(self) -> None:
        with mock.patch.object(provisioning, "CACHE", self._temp_dir()):
            key, public_key = vm_test.ensure_ssh_key()
            declared = key.with_suffix(".pub").read_text(encoding="utf-8").split()
            self.assertEqual(public_key, " ".join(declared[:2]))
            self.assertEqual(len(public_key.split()), 2)

    @staticmethod
    def _slot_repository(root: Path) -> Path:
        def git(*arguments: str) -> None:
            subprocess.run(["git", "-C", str(root), "-c", "user.name=Slots", "-c", "user.email=slots@example.invalid",
                            *arguments], check=True, capture_output=True,
                           env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"})
        root.mkdir(parents=True)
        git("init", "-q")
        (root / "README").write_text("slots\n", encoding="utf-8")  # atomic-write: exempt a new fixture file
        git("add", "-A")
        git("commit", "-qm", "fixture")
        return root

    def _declared_lock(self) -> Path:
        declared = self._temp_dir() / "vm-acceptance.lock"
        declared.touch()
        return declared

    @contextlib.contextmanager
    def _open_lock(self, path: Path):
        handle = os.open(path, os.O_RDWR)
        try:
            yield handle
        finally:
            os.close(handle)

    @contextlib.contextmanager
    def _with_declared_lock(self, declared: Path | None = None):
        path = self._declared_lock() if declared is None else declared
        with mock.patch.dict(os.environ, {vm_test.VM_LOCK_PATH_ENV: str(path)}):
            yield path

    def test_every_checkout_reserves_slots_in_the_one_declared_lock(self) -> None:
        directory = self._temp_dir()
        declared = directory / "vm-acceptance.lock"
        with self._with_declared_lock(declared):
            self.assertEqual(vm_test.vm_slot_lock_path(), declared)
            self.assertEqual(vm_test.vm_slot_lock_path(directory / "any-checkout"), declared)
        # Undeclared slot locks live in shared Git storage so Mutator chats and canonical share one
        # pool; tests use a temporary repo because sealed read-only checkouts cannot write to the
        # running repo's Git dir.
        repository = self._slot_repository(directory / "repository")
        worktree = directory / "worktree"
        subprocess.run(["git", "-C", str(repository), "worktree", "add", "-q", "--detach", str(worktree)],
                       check=True, capture_output=True)
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(vm_test.VM_LOCK_PATH_ENV, None)
            derived = {vm_test.vm_slot_lock_path(root).resolve(strict=False) for root in (repository, worktree)}
        self.assertEqual(derived, {(repository / ".git/seeddesk/vm-acceptance.lock").resolve(strict=False)})
        self.assertFalse((repository / ".git/seeddesk").exists(), "deriving the path wrote beside the Git storage")

    def test_a_guest_from_a_read_only_copy_of_the_source_takes_the_declared_lock_or_says_it_needs_it(self) -> None:
        # The scheduler runs a job from a sealed, read-only copy of the source (a capture of the commit, a
        # server's tree). Its Git storage holds no lock and takes none: the host's lock is handed to every
        # guest it starts; without it a guest says so.
        from contextlib import ExitStack
        import vm_acceptance.slot_locking as slot_locking
        directory = self._temp_dir()
        source = self._slot_repository(directory / "source")
        for path, directories, files in os.walk(source):
            for name in files:
                (Path(path) / name).chmod(0o444)
            Path(path).chmod(0o555)
        held = directory / "host/vm-acceptance.lock"
        held.parent.mkdir()
        held.touch()
        with ExitStack() as writable_again:
            writable_again.callback(lambda: [Path(path).chmod(0o755) for path, _d, _f in os.walk(source)])
            writable_again.enter_context(mock.patch.object(slot_locking, "ROOT", source))
            with self._with_declared_lock(held), vm_test.admitted_vm_slot() as lease, self._open_lock(held) as handle:
                self.assertFalse(
                    vm_test.claim_vm_slot(handle, lease.index),
                    "the guest's slot is not in the host's lock",
                )
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop(vm_test.VM_LOCK_PATH_ENV, None)
                self.assertEqual(vm_test.vm_slot_lock_path().resolve(strict=False),
                                 (source / ".git/seeddesk/vm-acceptance.lock").resolve(strict=False),
                                 "a read-only copy answers where its own lock would lie")
                with self.assertRaisesRegex(RuntimeError, vm_test.VM_LOCK_PATH_ENV):
                    with vm_test.admitted_vm_slot():
                        pass
        self.assertFalse((source / ".git/seeddesk").exists())

    def test_port_ranges_are_exclusive_across_checkouts_and_are_given_back(self) -> None:
        # Every chat worktree sees this one file, and nothing else beside it,
        # so the ranges have to live inside it rather than next to it.
        with self._with_declared_lock() as declared:
            with vm_test.admitted_vm_slot() as first, vm_test.admitted_vm_slot() as second:
                with vm_test.admitted_vm_slot() as third:
                    self.assertEqual({first.index, second.index, third.index}, {0, 1, 2})
                    with self._open_lock(declared) as handle:
                        for slot in range(3):
                            self.assertFalse(vm_test.claim_vm_slot(handle, slot))
                with vm_test.admitted_vm_slot() as reused:
                    self.assertEqual(reused.index, third.index)

    def test_a_range_somebody_else_holds_is_never_offered(self) -> None:
        # An interactive VM a person was granted holds its byte of the same
        # file; an admitted test guest takes the next free range instead.
        declared = self._declared_lock()
        with self._open_lock(declared) as holder:
            self.assertTrue(vm_test.claim_vm_slot(holder, 0))
            with self._with_declared_lock(declared), vm_test.admitted_vm_slot() as lease:
                self.assertEqual(lease.index, 1)

    def test_a_guest_waits_for_a_free_range_rather_than_sharing_one(self) -> None:
        from vm_acceptance import slot_locking

        declared = self._declared_lock()
        with self._open_lock(declared) as holder:
            for slot in range(vm_test.VM_SLOT_MAXIMUM):
                self.assertTrue(vm_test.claim_vm_slot(holder, slot))
            waits = []

            def one_range_frees(seconds: float) -> None:
                waits.append(seconds)
                if len(waits) == 2:
                    vm_test.release_vm_slot(holder, 5)

            clock = types.SimpleNamespace(monotonic=time.monotonic, sleep=one_range_frees)
            with (
                self._with_declared_lock(declared),
                mock.patch.object(slot_locking, "time", clock),
                vm_test.admitted_vm_slot() as lease,
            ):
                self.assertEqual(lease.index, 5)
            self.assertEqual(len(waits), 2)

    def test_a_killed_run_gives_its_slot_back_when_its_lock_is_closed(self) -> None:
        # A gate that is killed never reaches the release, so closing the
        # descriptor has to be what returns the slot. Otherwise one killed run
        # would take capacity away from the host until the file was deleted.
        declared = self._declared_lock()
        abandoned = os.open(declared, os.O_RDWR)
        self.assertTrue(vm_test.claim_vm_slot(abandoned, 0))
        with self._open_lock(declared) as observer:
            self.assertFalse(vm_test.claim_vm_slot(observer, 0))
            os.close(abandoned)
            self.assertTrue(vm_test.claim_vm_slot(observer, 0))

    def test_a_slot_survives_closing_an_unrelated_descriptor_for_its_lock(self) -> None:
        # A plain POSIX record lock is dropped when the process closes any
        # descriptor for the file, and this harness opens the lock more than
        # once. The reservation must belong to the open file, not the process.
        with self._with_declared_lock() as declared, vm_test.admitted_vm_slot() as lease:
            os.close(os.open(declared, os.O_RDWR))
            with self._open_lock(declared) as handle:
                self.assertFalse(vm_test.claim_vm_slot(handle, lease.index))


class InotifyInstanceLimitTests(unittest.TestCase):
    """The shared kernel limit the privileged startup raises, as VKMS proves it."""

    LIMIT = "fs.inotify.max_user_instances"
    JOURNAL_COMMAND = "sudo journalctl -t seeddesk --no-pager -o cat"

    def record(self, event: str, **fields: object) -> str:
        return journal_line(
            event,
            prefix="Sep 05 seeddesk[1720]: ",
            span={"pid": 1720},
            **{"limit": self.LIMIT, "floor": 1024, **fields},
        )

    def guest(self, reading: str, journal: str) -> types.SimpleNamespace:
        def ssh(command: str, **_kwargs: object) -> subprocess.CompletedProcess[str]:
            if command == "cat /proc/sys/fs/inotify/max_user_instances":
                return completed(reading, args=["ssh"])
            if command == self.JOURNAL_COMMAND:
                return completed(journal, args=["ssh"])
            raise AssertionError(command)

        return ssh_guest(ssh)

    def verify(self, before: int, reading: str, journal: str) -> None:
        def wait(guest, baseline, predicate, seconds):
            self.assertEqual(baseline, "")
            self.assertEqual(seconds, 30.0)
            value = guest.ssh(self.JOURNAL_COMMAND).stdout
            return value, predicate(value)

        with mock.patch.object(launch_module, "wait_for_journal", side_effect=wait):
            vm_test.verify_the_session_left_enough_inotify_instances(
                self.guest(reading, journal), before
            )

    def test_the_floor_is_the_one_the_host_package_declares(self) -> None:
        settings = json.loads((vm_test.ROOT / "config/host-kernel-settings.json").read_text())
        self.assertEqual(settings["inotify_instances_floor"], vm_test.INOTIFY_INSTANCE_FLOOR)
        self.assertEqual(vm_test.INOTIFY_INSTANCE_FLOOR, 1024)
        self.assertEqual(vm_test.INOTIFY_INSTANCE_LIMIT, self.LIMIT)
        self.assertEqual(vm_test.INOTIFY_INSTANCE_LIMIT_FILE,
                         "/proc/sys/" + self.LIMIT.replace(".", "/"))

    def test_a_stock_guest_is_raised_to_exactly_the_floor(self) -> None:
        self.verify(128, "1024\n", self.record("host_limit_raised", previous=128))

    def test_a_guest_already_above_the_floor_is_left_exactly_as_it_was(self) -> None:
        self.verify(
            4096, "4096\n", self.record("host_limit_sufficient", current=4096)
        )

    def test_a_limit_still_below_the_floor_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "is 128 after SeedDesk started, below the 1024"):
            self.verify(128, "128\n", self.record("host_limit_raised", previous=128))

    def test_a_reading_that_is_not_a_whole_number_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "did not read as a whole number"):
            self.verify(128, "lots\n", "")

    def test_a_raise_the_broker_did_not_record_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "recorded no decision"):
            self.verify(128, "1024\n", self.record("startup_stage", stage="begin"))

    def test_a_record_about_another_limit_is_not_this_decision(self) -> None:
        other = self.record("host_limit_raised", previous=128).replace(
            self.LIMIT, "fs.inotify.max_user_watches"
        )
        with self.assertRaisesRegex(RuntimeError, "recorded no decision"):
            self.verify(128, "1024\n", other)

    def test_a_record_that_disagrees_with_what_the_guest_read_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "does not match what the guest read"):
            self.verify(128, "1024\n", self.record("host_limit_raised", previous=256))
        with self.assertRaisesRegex(RuntimeError, "does not match what the guest read"):
            self.verify(128, "1024\n", self.record("host_limit_sufficient", current=1024))

    def test_a_limit_the_broker_lowered_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "is never changed"):
            self.verify(
                4096, "1024\n", self.record("host_limit_sufficient", current=4096)
            )

    def test_a_limit_raised_past_the_floor_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "writes exactly 1024"):
            self.verify(128, "2048\n", self.record("host_limit_raised", previous=128))

    def test_a_warning_about_the_limit_fails_even_beside_a_raise(self) -> None:
        journal = "\n".join(
            [
                self.record("host_limit_raised", previous=128),
                self.record("host_limit_below_floor", current=128),
            ]
        )
        with self.assertRaisesRegex(RuntimeError, "does not match what the guest read"):
            self.verify(128, "1024\n", journal)

    def test_decisions_are_read_from_nested_fields_in_journal_order(self) -> None:
        journal = "\n".join(
            [
                self.record("host_limit_unreadable", error="missing").replace(
                    self.LIMIT, "kernel.other_limit"
                ),
                self.record("host_limit_raised", previous=128),
            ]
        )
        self.assertEqual(
            vm_test.host_limit_decisions(journal, self.LIMIT),
            [
                {
                    "event": "host_limit_raised",
                    "limit": self.LIMIT,
                    "floor": "1024",
                    "previous": "128",
                }
            ],
        )
        self.assertEqual(vm_test.host_limit_decisions("", self.LIMIT), [])


class WaitHelperContractTests(unittest.TestCase):
    """Verifies shared wait helpers deterministically against adversarial scripted_guest.SCHEDULES
    (enforcing scripted_guest.violations's 5 claims, modeled on await_condition), avoiding slow
    real-guest repetition; see docs/agents/reference/TESTING.md.
    """

    def qualify(self, contract, deadline: float) -> None:
        for schedule in scripted_guest.SCHEDULES:
            runs = scripted_guest.qualify(contract, schedule, deadline)
            for index, run in enumerate(runs, start=1):
                broken = scripted_guest.violations(contract, run)
                with self.subTest(
                    helper=contract.helper, schedule=schedule.name, observer=index
                ):
                    self.assertEqual(
                        broken,
                        [],
                        f"\n{contract.helper} broke its contract when {schedule.story}"
                        f" (observer {index} of {schedule.observers}).\n"
                        f"  it should: {contract.postcondition}\n"
                        f"  instead it: {'; '.join(broken)}\n"
                        f"  looks: {len(run.judgements)}, first at "
                        f"{run.judgements[0].taken_at - run.started:g}s, last at "
                        f"{run.judgements[-1].taken_at - run.started:g}s, "
                        f"{sum(j.verdict for j in run.judgements)} of them matching\n"
                        f"  returned {str(run.returned)[:160]!r}, "
                        f"raised {str(run.failure)[:200]!r}",
                    )

    def qualify_contract(
        self,
        helper: str,
        postcondition: str,
        *,
        prepare,
        run,
        matched,
        deadline: float = 4.0,
        unmatched=None,
        boundary: tuple[type[BaseException], ...] = (RuntimeError,),
        named_in_failure: tuple[str, ...] = (),
        overshoot: float = 0.05,
    ) -> None:
        self.qualify(
            scripted_guest.HelperContract(
                helper=helper,
                postcondition=postcondition,
                prepare=prepare,
                run=run,
                matched=matched,
                unmatched=unmatched,
                boundary=boundary,
                named_in_failure=named_in_failure,
                overshoot=overshoot,
            ),
            deadline,
        )


    def test_await_condition_keeps_the_contract_under_every_schedule(self) -> None:
        """The one helper written as a bounded observation from the start."""

        def run(guest, deadline):
            def observe() -> str:
                guest.observe("probe", 0.05)
                return f"probe-{len(guest.judgements)}"

            return causal_wait.await_condition(
                observe,
                lambda value: guest.judge(value, guest.saw("awaited")),
                boundary="probe answer",
                seconds=deadline,
                interval=0.5,
                clock=guest.clock.monotonic,
                sleep=guest.clock.sleep,
            )

        self.qualify_contract(
            "await_condition",
            "return only an observation the predicate held on, and"
            " otherwise fail at this observation boundary",
            prepare=scripted_guest.scripted_guest,
            run=run,
            matched=lambda run, value: isinstance(value, str),
            boundary=(causal_wait.ConditionExpired,),
            named_in_failure=("probe answer",),
        )


    @staticmethod
    def _frame_guest(schedule, deadline):
        return scripted_guest.scripted_guest(schedule, deadline, hmp_cost=0.05)

    def test_settle_frame_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            with guest.clock.drives(visual, causal_wait):
                return visual.settle_frame(
                    guest,
                    "update",
                    lambda frame: guest.judge(frame, guest.saw("awaited", frame)),
                    interval=0.5,
                    deadline_seconds=deadline,
                )

        self.qualify_contract(
            "settle_frame",
            "hand back a screen frame the update was really seen on",
            prepare=self._frame_guest,
            run=run,
            matched=lambda run, value: isinstance(value, Path),
            boundary=(causal_wait.ConditionExpired,),
        )

    def test_settle_frame_or_evidence_keeps_the_contract_under_every_schedule(
        self,
    ) -> None:
        """The deadline hands the caller its own evidence, never someone else's."""

        def run(guest, deadline):
            with guest.clock.drives(visual, causal_wait):
                return visual.settle_frame_or_evidence(
                    guest,
                    "update",
                    lambda frame: guest.judge(frame, guest.saw("awaited", frame)),
                    interval=0.5,
                    deadline_seconds=deadline,
                )

        self.qualify_contract(
            "settle_frame_or_evidence",
            "hand back the last frame it judged, which is the"
            " matching one whenever there was one",
            prepare=self._frame_guest,
            run=run,
            matched=lambda run, value: run.judgements[-1].observation == value
            and run.judgements[-1].verdict,
            unmatched=lambda run, value: run.judgements[-1].observation == value
            and not run.judgements[-1].verdict,
            boundary=(causal_wait.ConditionExpired,),
        )


    def test_settle_caret_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            sightings: list[bool] = []

            def locate(frame, rows):
                landed = guest.saw("awaited", frame)
                sightings.append(landed)
                # Stability is two sightings, so the observation that
                # establishes it is the second one after the keys have landed.
                guest.judge(frame, landed and len(sightings) > 1 and sightings[-2])
                # The caret walks while keys are still being applied, and
                # stands still once the last of them has been.
                return (20 if landed else 10 + len(sightings), 0, 1, 1)

            with guest.clock.drives(visual):
                return visual.settle_caret(
                    guest,
                    "caret",
                    interval=0.5,
                    deadline_seconds=deadline,
                    locate_caret=locate,
                )

        self.qualify_contract(
            "settle_caret",
            "return the frame on which the caret held one column"
            " across two sightings, and otherwise say it never did",
            prepare=self._frame_guest,
            run=run,
            matched=lambda run, value: value[1] is not None,
            unmatched=lambda run, value: value[1] is None,
        )

    def test_settle_message_field_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            def bounds(frame, rows=None):
                arrived = guest.saw("awaited", frame)
                guest.judge(frame, arrived)
                return (20 if arrived else 5, 0, 1, 1)

            with guest.clock.drives(visual), mock.patch.object(
                visual, "caret_bounds", bounds
            ):
                return visual.settle_message_field(
                    guest, "field", (0, 10), 20, deadline_seconds=deadline
                )

        self.qualify_contract(
            "settle_message_field",
            "return the frame whose caret stands on the named"
            " column, and otherwise the last caret it did see",
            prepare=self._frame_guest,
            run=run,
            matched=lambda run, value: value[1] is not None
            and abs(value[1][0] - 20) <= 1,
            unmatched=lambda run, value: value[1] is None
            or abs(value[1][0] - 20) > 1,
        )

    def test_settle_caret_departure_keeps_the_contract_under_every_schedule(
        self,
    ) -> None:
        def run(guest, deadline):
            def locate(frame, rows):
                departed = guest.saw("awaited", frame)
                guest.judge(frame, departed)
                return (40 if departed else 20, 0, 1, 1)

            with guest.clock.drives(visual):
                return visual.settle_caret_departure(
                    guest,
                    "departure",
                    (0, 10),
                    20,
                    deadline_seconds=deadline,
                    locate_caret=locate,
                )

        self.qualify_contract(
            "settle_caret_departure",
            "return the frame whose caret has left the named"
            " column, and otherwise the last caret it did see",
            prepare=self._frame_guest,
            run=run,
            matched=lambda run, value: value[1] is not None
            and abs(value[1][0] - 20) > 1,
            unmatched=lambda run, value: value[1] is None
            or abs(value[1][0] - 20) <= 1,
        )


    AWAITED_RECORD = '{"event":"capture_stream_ended","outcome":"completed"}'

    @classmethod
    def _journal_text(cls, guest, when: float) -> str:
        lines = ["boot"]
        if guest.timeline.visible_at("sibling", when):
            lines.append('{"event":"capture_stream_started"}')
        lines += [cls.AWAITED_RECORD] * guest.timeline.count_at("awaited", when)
        return "\n".join(lines) + "\n"

    @classmethod
    def _journal_guest(cls, schedule, deadline, *, judge_each_read: bool):
        def answer(guest, command):
            text = cls._journal_text(guest, guest.started_at)
            if judge_each_read:
                guest.judge(text, '"event":"capture_stream_ended"' in text)
            return (text, "", 0)

        return scripted_guest.scripted_guest(
            schedule, deadline, answer=answer, ssh_cost=0.05
        )

    def test_wait_for_journal_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            # The wait makes the budget it is handed generous; the schedule
            # states the budget it finally spends, so the factor is pinned.
            with guest.clock.drives():
                return journal_observation.wait_for_journal(
                    guest,
                    self._journal_text(guest, guest.clock.now),
                    lambda text: guest.judge(text, self.AWAITED_RECORD in text),
                    deadline,
                    clock=guest.clock.timing(),
                )

        self.qualify_contract(
            "wait_for_journal",
            "say whether the predicate ever held on a journal it"
            " read, and hand back the journal it said that about",
            prepare=functools.partial(self._journal_guest, judge_each_read=False),
            run=run,
            matched=lambda run, value: value[1] is True,
            unmatched=lambda run, value: value[1] is False,
        )

    def test_await_journal_event_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            with mock.patch.object(
                journal_observation, "SYSTEM_CLOCK", guest.clock.timing()
            ), guest.clock.drives():
                return journal_observation.await_journal_event(
                    guest, "capture_stream_ended", 1, outcome="completed"
                )

        self.qualify_contract(
            "await_journal_event",
            "return the records it was asked for, and fail at its"
            " own boundary rather than hand back a short list in silence",
            prepare=functools.partial(self._journal_guest, judge_each_read=True),
            run=run,
            matched=lambda run, value: len(value) >= 1,
            named_in_failure=("capture_stream_ended",),
            deadline=45.0,
        )

    def test_await_mutator_diagnostic_keeps_the_contract_under_every_schedule(
        self,
    ) -> None:
        def run(guest, deadline):
            with mock.patch.object(
                journal_observation, "SYSTEM_CLOCK", guest.clock.timing()
            ), guest.clock.drives():
                return mutator_chat.await_mutator_diagnostic(
                    guest,
                    self._journal_text(guest, guest.clock.now),
                    lambda text: guest.judge(text, self.AWAITED_RECORD in text),
                    "the recording never ended",
                    "inspect the capture writer and the sink process closing it",
                    timeout_seconds=deadline,
                )

        self.qualify_contract(
            "await_mutator_diagnostic",
            "return a journal the caller's own condition holds on,"
            " and otherwise require it in the caller's own words",
            prepare=functools.partial(self._journal_guest, judge_each_read=False),
            run=run,
            matched=lambda run, value: isinstance(value, str),
            named_in_failure=("the recording never ended",),
        )


    AWAITED_NODE = {
        "role": "button",
        "label": "Start",
        "interaction": {"supports_press": True, "enabled": True},
    }

    @classmethod
    def _inventory_document(
        cls,
        *,
        answered: bool,
        with_sibling: bool = False,
        unavailable_when_missing: bool = False,
    ) -> str:
        nodes = [dict(cls.AWAITED_NODE)] if answered else []
        sources = [
            {
                "application_id": "stopwatch",
                "status": (
                    "complete"
                    if answered or not unavailable_when_missing
                    else "unavailable"
                ),
                "nodes": nodes,
            }
        ]
        if with_sibling:
            # A control, and a whole settled provider, that are not the
            # ones being waited for -- and that answer first.
            nodes.insert(
                0,
                {
                    "role": "button",
                    "label": "Reset",
                    "interaction": {"supports_press": True, "enabled": True},
                },
            )
            sources.append(
                {"application_id": "seedterm", "status": "complete", "nodes": []}
            )
        return json.dumps({"sources_complete": True, "sources": sources})

    @classmethod
    def _inventory_guest(cls, schedule, deadline, *, bound: float, slow: float):
        clock = scripted_guest.ScriptedClock()

        def document(taken_at: float) -> str:
            answered = guest.timeline.visible_at("awaited", taken_at)
            text = cls._inventory_document(
                answered=answered,
                with_sibling=guest.timeline.visible_at("sibling", taken_at),
                unavailable_when_missing=True,
            )
            guest.judge(text, answered)
            return text

        def answer(asked, command):
            return asked.service.call() if "ui-inventory" in command else ("", "", 0)

        guest = scripted_guest.scripted_guest(
            schedule, deadline, clock=clock, answer=answer
        )
        guest.service = scripted_guest.BoundedService(
            clock=clock,
            bound=bound,
            services=(slow, 0.05) if schedule.outlives_its_bound else (0.05,),
            busy=interactive.INVENTORY_COLLECTION_BUSY,
            answer=document,
        )
        return guest

    def test_wait_inventory_node_keeps_the_contract(self) -> None:
        def run(guest, deadline):
            with guest.clock.drives(interactive):
                return interactive.wait_inventory_node(
                    guest, "stopwatch", "button", "Start", enabled=True
                )

        self.qualify_contract(
            "wait_inventory_node",
            "return the exact provider node in the state asked for,"
            " and otherwise require it at its own boundary",
            prepare=functools.partial(self._inventory_guest, bound=1.0, slow=2.5),
            run=run,
            matched=lambda run, value: value.get("label") == "Start",
            named_in_failure=("stopwatch", "Start"),
            overshoot=1.0,
            deadline=visual_constants.ACTION_OUTCOME_TIMEOUT,
        )


    PORTAL_CLIENT = {
        "state": "/run/user/1000/seeddesk-portal-vm-contract.json",
        "log": "/run/user/1000/seeddesk-portal-vm-contract.log",
    }

    def test_await_portal_client_keeps_the_contract_under_every_schedule(self) -> None:
        def prepare(schedule, deadline):
            def answer(guest, command):
                if self.PORTAL_CLIENT["state"] in command:
                    # Only the state read is an observation; the log this
                    # helper reads to report a failure is not, and charging it
                    # would count the evidence against the wait.
                    guest.clock.charge("portal state read", 0.05)
                    bound = guest.saw("awaited")
                    text = json.dumps({"phase": "bound" if bound else "starting"})
                    guest.judge(text, bound)
                    return (text, "", 0)
                return ("the fixture wrote no log", "", 0)

            return scripted_guest.scripted_guest(schedule, deadline, answer=answer)

        def run(guest, deadline):
            with guest.clock.drives(portals):
                return portals.await_portal_client(
                    guest,
                    self.PORTAL_CLIENT,
                    lambda state: state.get("phase") == "bound",
                    "a bound public portal session",
                    timeout=deadline,
                )

        self.qualify_contract(
            "await_portal_client",
            "return the client state the caller accepted, and"
            " otherwise require it with the fixture's own state and log",
            prepare=prepare,
            run=run,
            matched=lambda run, value: value.get("phase") == "bound",
            named_in_failure=("a bound public portal session",),
        )


    def test_appearance_await_keeps_the_contract_under_every_schedule(self) -> None:
        def run(guest, deadline):
            def predicate():
                guest.observe("appearance read", 0.05)
                applied = guest.saw("awaited")
                guest.judge("appearance", applied)
                return {"applied": True} if applied else None

            return appearance_fixture_backend._await(
                Deadline.after(deadline, dilate=False, clock=guest.clock.timing()),
                "its applied appearance", predicate,
            )

        self.qualify_contract(
            "_await",
            "return the truthy fixture reading, and otherwise"
            " require the label it never reached",
            prepare=scripted_guest.scripted_guest,
            run=run,
            matched=lambda run, value: bool(value),
            named_in_failure=("its applied appearance",),
        )


    def test_an_awaited_journal_event_that_never_arrives_is_this_waits_failure(
        self,
    ) -> None:
        """Callers waiting on `desktop_reload_failed` / `desktop_generation_activated` for ordering
        must not silently treat an empty timeout return as the opposite event.
        """
        clock = scripted_guest.ScriptedClock()
        guest = scripted_guest.ScriptedGuest(
            clock,
            scripted_guest.Timeline(clock),
            answer=lambda asked, command: ("boot\n", "", 0),
        )

        # The journal wait makes the written 45 seconds generous; a pinned
        # factor of one states the budget the wait spends exactly.
        with mock.patch.object(
            journal_observation, "SYSTEM_CLOCK", clock.timing()
        ), clock.drives():
            with self.assertRaises(RuntimeError) as expired:
                journal_observation.await_journal_event(
                    guest, "desktop_generation_activated", 1
                )

        self.assertIn("desktop_generation_activated", str(expired.exception))
        self.assertIn("0 of the 1", str(expired.exception))
        self.assertAlmostEqual(clock.now, 45.0)

    def test_a_settling_caret_spends_the_last_poll_of_its_own_budget(self) -> None:
        """Poll sleep must clamp to the remaining budget so a caret settling 0.4s before deadline is
        still observed instead of skipped by a 0.5s poll.
        """
        clock = scripted_guest.ScriptedClock()
        timeline = scripted_guest.Timeline(clock)
        timeline.declare("awaited", (2.6,))
        guest = scripted_guest.ScriptedGuest(clock, timeline, hmp_cost=0.05)

        def locate(frame, rows):
            return (20 if guest.saw("awaited", frame) else 10, 0, 1, 1)

        with guest.clock.drives(visual):
            frame, caret = visual.settle_caret(
                guest, "caret", interval=0.5, deadline_seconds=3.0,
                locate_caret=locate, accepts=lambda seen: seen[0] == 20,
            )

        self.assertIsNotNone(caret, "the settled caret was one clamped poll away")
        self.assertEqual(caret[0], 20)
        self.assertLessEqual(clock.now, 3.0 + guest.hmp_cost)

    def test_an_inventory_wait_bounds_the_read_it_takes_inside_itself(self) -> None:
        """A stretched read must not outlast the outcome wait taking it.

        `wait_inventory_node` is written against `ACTION_OUTCOME_TIMEOUT`
        while the collection inside it carried its own budget, stretched for
        host pressure. At the multiplier this machine reaches under four
        concurrent layers, one read could therefore outlive the whole wait,
        which then required the application to have named a control after
        looking exactly once. Both are stretched by the same pressure now, and
        the read is bounded by what is left of the wait.
        """
        pressure = 4.0
        clock = scripted_guest.ScriptedClock()
        timeline = scripted_guest.Timeline(clock)
        # The control appears well inside the stretched outcome budget, and
        # well after the first collection manages to answer at all.
        timeline.declare("awaited", (60.0,))
        service = scripted_guest.BoundedService(
            clock=clock,
            bound=interactive.INVENTORY_CALL_SECONDS * pressure,
            services=(45.0, 0.1),
            busy=interactive.INVENTORY_COLLECTION_BUSY,
            answer=lambda taken_at: self._inventory_document(
                answered=timeline.visible_at("awaited", taken_at)
            ),
        )
        guest = scripted_guest.ScriptedGuest(
            clock, timeline, answer=lambda asked, command: service.call()
        )

        with guest.clock.drives(interactive, dilation=pressure):
            found = interactive.wait_inventory_node(
                guest, "stopwatch", "button", "Start", enabled=True
            )

        self.assertEqual(found["label"], "Start")
        self.assertLessEqual(
            clock.now,
            visual_constants.ACTION_OUTCOME_TIMEOUT * pressure + service.bound,
            "the wait outlived the budget its own host pressure gives it",
        )
        self.assertGreater(
            len([call for call in guest.calls if "ui-inventory" in call]),
            1,
            "the wait spent its whole budget inside a single collection",
        )


class XwaylandServerIdentityTests(unittest.TestCase):

    def guest(self, *listings: str):
        answers = iter(listings)
        return ssh_guest(mock.Mock(side_effect=lambda *_args, **_kwargs: completed(next(answers))))

    def test_a_server_that_takes_a_stopped_servers_display_is_still_new(self) -> None:
        # The session's autostart server held :0 when the launch began, and the
        # terminal's own server took :0 the moment it stopped.
        guest = self.guest(
            " 1201 /var/lib/seeddesk/artifact/xserver/Xwayland :0 -rootless -terminate\n",
            " 1388 /var/lib/seeddesk/artifact/xserver/Xwayland :0 -rootless -terminate\n",
            "",
        )
        before = xwayland.running_xwayland_servers(guest)
        self.assertEqual(before, {1201: ":0"})
        self.assertEqual(xwayland.xwayland_servers_started_since(guest, before), {1388: ":0"})
        # Once the terminal's server exits nothing the launch started remains,
        # although the server that ran before is gone too.
        self.assertEqual(xwayland.xwayland_servers_started_since(guest, before), {})

    def test_servers_that_ran_before_are_not_counted_as_started(self) -> None:
        guest = self.guest(
            " 77 /usr/bin/Xwayland :1 -rootless\n",
            " 77 /usr/bin/Xwayland :1 -rootless\n 90 /usr/bin/Xwayland :2 -rootless\n",
        )
        before = xwayland.running_xwayland_servers(guest)
        self.assertEqual(xwayland.xwayland_servers_started_since(guest, before), {90: ":2"})


class FreshGuestStartTests(unittest.TestCase):
    def test_dedication_witness_plan_gets_four_vcpus_without_changing_other_plans(self):
        guest = idle_guest(self.addCleanup)
        for mode, cases, expected in [
                ('full', ('session-ready', 'shell-input'), 4),
                ('full', ('session-ready', 'protocols'), 2),
                ('desktop', ('session-ready', 'shell-input'), 2),
                ('mutator', ('shell-input',), 2)]:
            guest.args = types.SimpleNamespace(mode=mode)
            guest.planned_cases = cases
            self.assertEqual(guest.vcpus(), expected)

    def test_every_start_is_a_fresh_guest_with_nothing_to_resume(self):
        guest = idle_guest(self.addCleanup)
        started = []
        guest._start = lambda: started.append("fresh guest setup")
        guest.start()
        self.assertEqual(started, ["fresh guest setup"])
        # There is no saved guest a start could be handed any more.
        with self.assertRaises(TypeError):
            guest.start(continuation=object())
        self.assertEqual(started, ["fresh guest setup"])


class AudioToneDecodeTests(unittest.TestCase):
    def run_script(self, pcm, status=0):
        import io
        from vm_acceptance.media import AUDIO_TONE_LEVELS_SCRIPT

        class Decoder:
            def __init__(self):
                self.stdout = io.BytesIO(pcm)
                self.waited = False

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                pass

            def wait(self):
                self.waited = True
                return status

        decoder = Decoder()
        output = io.StringIO()
        namespace = {}
        with mock.patch("subprocess.Popen", return_value=decoder), mock.patch.object(sys, "argv", ["tone", "fixture"]), mock.patch.object(sys, "stdout", output):
            try:
                exec(AUDIO_TONE_LEVELS_SCRIPT, namespace)
            finally:
                self.assertEqual(decoder.stdout.tell(), len(pcm))
                self.assertTrue(decoder.waited)
        self.assertLessEqual(len(namespace["retained"]), 998400)
        return json.loads(output.getvalue())

    def test_whole_decode_matches_shared_measurement_for_short_and_long_tones(self):
        import array
        import math
        from vm_acceptance.audio_measurement import measure_tones
        rate = 48000
        for frequencies in ((440,), (880,), (440, 880)):
            second = array.array("h", (round(sum(8000 * math.sin(2 * math.pi * f * i / rate) for f in frequencies)) for i in range(rate)))
            if sys.byteorder != "little":
                second.byteswap()
            for seconds in (5, 40):
                with self.subTest(frequencies=frequencies, seconds=seconds):
                    pcm = second.tobytes() * seconds
                    samples = array.array("h")
                    samples.frombytes(pcm)
                    if sys.byteorder != "little":
                        samples.byteswap()
                    expected = measure_tones(samples)
                    actual = self.run_script(pcm)
                    self.assertEqual(actual, expected)

    def test_late_decoder_failure_odd_output_and_too_few_samples_are_refused(self):
        for pcm, status, code in ((b"\0\0" * 600000, 1, 2), (b"\0" * 60001, 0, 2), (b"\0\0" * 100, 0, 3)):
            with self.subTest(status=status, bytes=len(pcm)), self.assertRaises(SystemExit) as raised:
                self.run_script(pcm, status)
            self.assertEqual(raised.exception.code, code)


class PlannedInputAttachmentTests(unittest.TestCase):
    def make_guest(self):
        from vm_transport import InputStateFollower

        followers, events = [], []
        startup_failure = {}

        class Follower(InputStateFollower):
            def __init__(self, *args):
                super().__init__(*args)
                self.number = len(followers) + 1
                self._identity_allocation = f"{self.number:032x}"
                followers.append(self)

            def start(self):
                events.append(("start", self.number))
                self._process = types.SimpleNamespace(poll=lambda: None)
                if self.number in startup_failure:
                    raise startup_failure[self.number]
                self._edge_epoch = 1
                self._identity = (1, 100 + self.number, 200 + self.number, [{
                    "ordinal": 1, "kernel_device": 31,
                    "kernel_input_id": 5, "device_class": "virtio_relative",
                }])
                self._relative_available = True

            def close(self):
                events.append(("close", self.number))
                self._closed = True
                self._process = None

        guest = idle_guest(self.addCleanup)
        guest.work = Path("/fixture")
        guest.journal_follower = object()
        guest.json_state_observer = object()
        guest.ssh_transport = mock.Mock()
        guest.hmp = mock.Mock()
        guest.qmp_many = mock.Mock()
        patcher = mock.patch.object(guest_lifecycle, "InputStateFollower", Follower)
        patcher.start()
        self.addCleanup(patcher.stop)
        guest._start_input_observer()
        guest.relative_pointer_expected = (13, -8)
        followers[0]._relative_x, followers[0]._relative_y = (13, -8)

        def retire(*_args, **_kwargs):
            self._assert_input_reader_retired(guest, followers[:1])
            events.append(("retire",))
            return completed("stopped")

        guest.ssh_transport.command_ending_remote_session.side_effect = retire
        return guest, followers, events, startup_failure

    def _assert_input_reader_retired(
        self, guest, followers, *, expected_relative: tuple[int, int] | None = (13, -8)
    ) -> None:
        self.assertTrue(all(follower._closed for follower in followers))
        self.assertIsNone(guest.input_state_follower)
        self.assertIsNone(guest.relative_pointer_identity)
        if expected_relative is not None:
            self.assertEqual(guest.relative_pointer_expected, expected_relative)

    def test_planned_retirement_starts_a_fresh_lease_without_retiring_guest_authority(self):
        from vm_acceptance.operation import check_operation, operation_scope
        guest, followers, events, _failure = self.make_guest()
        old_lease = guest.relative_pointer_identity
        authority = guest.observation_authority
        fixture_token = authority.capture()
        epoch, journal, json_observer = guest._observation_epoch, guest.journal_follower, guest.json_state_observer
        clock = scripted_guest.ScriptedClock()
        with operation_scope(Deadline.after(10, dilate=False, clock=clock.timing()), guest=guest):
            result = guest.ssh_ending_session("stop session")
            check_operation("after planned attachment")
            fixture_token.check()
        self.assertEqual(result.returncode, 0)
        self.assertEqual(events, [("start", 1), ("close", 1), ("retire",), ("start", 2)])
        fresh = guest.relative_pointer_identity
        self.assertNotEqual(fresh, old_lease)
        self.assertEqual(guest.relative_pointer_expected, (0, 0))
        self.assertEqual(followers[1].relative_snapshot(fresh), (0, 0))
        with mock.patch("vm_transport.time.monotonic", clock.monotonic):
            self.assertEqual(guest.wait_for_relative_pointer_delivery(1), (True, True))
        with self.assertRaisesRegex(RuntimeError, "original relative input observer or device was replaced"):
            followers[1].relative_snapshot(old_lease)
        self.assertIs(guest.observation_authority, authority)
        self.assertEqual(authority.generation, 0)
        self.assertIs(guest._observation_epoch, epoch)
        self.assertIs(guest.journal_follower, journal)
        self.assertIs(guest.json_state_observer, json_observer)
        guest.ssh_transport.command_ending_remote_session.assert_called_once()
        guest.hmp.assert_not_called()
        guest.qmp_many.assert_not_called()

    def test_unexpected_reader_replacement_does_not_renew_the_guest_lease(self):
        guest, followers, events, _failure = self.make_guest()
        old_lease = guest.relative_pointer_identity
        follower = followers[0]
        follower._edge_epoch += 1
        follower._identity = (follower._edge_epoch, 999, 333, follower._identity[3])
        with self.assertRaisesRegex(RuntimeError, "observer was replaced.*cannot be counted"):
            guest.wait_for_relative_pointer_delivery(1)
        self.assertIs(guest.relative_pointer_identity, old_lease)
        self.assertEqual(guest.relative_pointer_expected, (13, -8))
        self.assertEqual(events, [("start", 1)])
        guest.ssh_transport.command_ending_remote_session.assert_not_called()
        guest.hmp.assert_not_called()
        guest.qmp_many.assert_not_called()

    def test_fatal_reader_failure_survives_navigation_delivery_wait(self):
        guest, followers, _events, _failure = self.make_guest()
        followers[0]._set_fatal("kernel input events were lost")
        with self.assertRaises(RuntimeError) as raised:
            guest.wait_for_relative_pointer_delivery(1)
        self.assertEqual(
            str(raised.exception),
            "the guest input-state follower failed: kernel input events were lost",
        )
        guest.hmp.assert_not_called()
        guest.qmp_many.assert_not_called()

    def test_retirement_exception_keeps_its_error_and_leaves_no_live_input_reader(self):
        for failure_type in (RuntimeError, KeyboardInterrupt, SystemExit):
            with self.subTest(failure=failure_type):
                guest, followers, events, _failure = self.make_guest()
                failure = failure_type("retirement failed")
                guest.ssh_transport.command_ending_remote_session.side_effect = failure
                with self.assertRaises(failure_type) as raised:
                    guest.ssh_ending_session("stop session")
                self.assertIs(raised.exception, failure)
                self.assertEqual(events, [("start", 1), ("close", 1)])
                self._assert_input_reader_retired(guest, followers)
                guest.ssh_transport.command_ending_remote_session.assert_called_once()

    def test_nonzero_retirement_keeps_its_result_without_starting_an_input_reader(self):
        for status in (1, 255):
            with self.subTest(status=status):
                guest, followers, events, _failure = self.make_guest()
                result = completed("partial", "refused", returncode=status)
                guest.ssh_transport.command_ending_remote_session.side_effect = None
                guest.ssh_transport.command_ending_remote_session.return_value = result
                self.assertIs(guest.ssh_ending_session("stop session", check=False), result)
                self.assertEqual(events, [("start", 1), ("close", 1)])
                self._assert_input_reader_retired(guest, followers, expected_relative=None)
                guest.ssh_transport.command_ending_remote_session.assert_called_once()
                self.assertFalse(guest.ssh_transport.command_ending_remote_session.call_args.kwargs["check"])

    def test_failed_fresh_attachment_retires_the_partly_started_input_reader(self):
        guest, followers, events, startup_failure = self.make_guest()
        failure = RuntimeError("fresh input startup failed")
        startup_failure[2] = failure
        with self.assertRaises(RuntimeError) as raised:
            guest.ssh_ending_session("stop session")
        self.assertIs(raised.exception, failure)
        self.assertEqual(events, [("start", 1), ("close", 1), ("retire",), ("start", 2), ("close", 2)])
        self._assert_input_reader_retired(guest, followers)


class GuestSideBoundsComeFromTheCallersDeadline(unittest.TestCase):
    """Fixes fixed guest-side timeouts (Item 48 review 119: seq 60 x 0.25s = 15s spent during 12-20s
    guest freezes in FINDINGS M1, and one-shot timeout 20 X11 clipboard reads) by deriving wait
    bounds from operation.event_seconds.
    """

    def test_the_session_activation_poll_lasts_as_long_as_its_operation(self):
        with operation_scope(Deadline.after(300, dilate=False)):
            command = guest_lifecycle.host_session_wait_command("probe")
        self.assertRegex(command, r"seq 1(19\d|200)\b")
        self.assertIn("(probe) && exit 0", command)

    def test_an_x11_clipboard_read_lasts_as_long_as_its_operation(self):
        from vm_acceptance import media
        commands = []
        guest = ssh_guest(lambda command, **_: commands.append(command) or completed("image/png\n"))
        with operation_scope(Deadline.after(300, dilate=False)):
            media.x_clipboard(guest, ":3", "-t TARGETS -o")
        self.assertEqual(len(commands), 1)
        self.assertRegex(commands[0], r"timeout (29\d|300) xclip")


class QuestionSettleAfterPickTests(unittest.TestCase):
    """A press confirmed with the point picker waits for a file question's
    settle: the picker took the question's keyboard, and given back, the
    question holds its pointer input for half a second."""

    QUESTION = {"application_id": "file-explorer", "window": 7, "nodes": [
        {"role": "dialog", "label": "Save as — /home/seedtest"},
        {"role": "status", "label": "Asked for by Notepad."},
    ]}
    BROWSER = {"application_id": "file-explorer", "window": 8, "nodes": [
        {"role": "button", "label": "Fixture projects — Connected"},
    ]}

    def test_only_a_window_answering_a_program_is_a_file_question(self) -> None:
        inventory = {"sources": [self.QUESTION, self.BROWSER,
                                 {**self.QUESTION, "application_id": "notepad", "window": 9}]}
        find = interactive.file_question_window
        self.assertEqual(find({"provider_window": 7}, inventory), 7)
        self.assertIsNone(find({"provider_window": 8}, inventory))
        self.assertIsNone(find({"provider_window": 9}, inventory))
        self.assertIsNone(find({"provider_window": 7}, None))
        self.assertIsNone(find({}, inventory))

    def _settled_frame(self, names: list[str]) -> Path:
        frames = [Path(name) for name in names]
        guest = types.SimpleNamespace(observe_desktop=lambda: {"windows": [
            {"id": 7, "shown": True, "geometry": {"x": 0, "y": 0, "width": 10, "height": 10}}]})

        def settle(guest, name, shows, **kwargs):
            return next(frame for frame in frames if shows(frame))

        with mock.patch.object(visual, "settle_frame", settle), \
                mock.patch.object(visual, "widget_picker_caption",
                                  lambda frame: (0, 0, 1, 1) if "caption" in frame.name else None), \
                mock.patch.object(visual, "window_drawn_unshaded",
                                  lambda frame, geometry: "unshaded" in frame.name):
            return visual.await_dialog_settled_after_pick(guest, 7, "settled", deadline_seconds=1)

    def test_a_frame_under_the_picker_never_stands_for_the_settles_end(self) -> None:
        self.assertEqual(
            self._settled_frame(["caption-unshaded", "shaded", "shaded-2", "unshaded-after"]),
            Path("unshaded-after"))

    def test_a_question_already_settled_takes_the_press_at_once(self) -> None:
        self.assertEqual(self._settled_frame(["unshaded"]), Path("unshaded"))

    def test_only_a_press_into_a_file_question_waits_for_its_settle(self) -> None:
        waited = []
        navigator = types.SimpleNamespace(latest={"sources": [self.QUESTION, self.BROWSER]})
        deadline = types.SimpleNamespace(remaining=5.0)
        with mock.patch.object(interactive, "_point_confirmation", lambda *args, **kwargs: True), \
                mock.patch.object(interactive, "await_dialog_settled_after_pick",
                                  lambda guest, window, name, **kwargs: waited.append(window)):
            for window in (7, 8):
                picked = interactive.PickedTarget(object(), "file-explorer", deadline, navigator)
                self.assertTrue(picked.confirm({"provider_window": window}))
            self.assertFalse(interactive.PickedTarget(object(), "file-explorer", deadline, navigator)
                             .settled({"provider_window": 7}, False))
        self.assertEqual(waited, [7], "only a confirmed pick in a file question waits")

    def test_a_desktop_question_answers_its_press_once_it_offers_one_again(self) -> None:
        looks = iter([None, None, {"label": "Print"}])
        read = []

        def current(selector, deadline, **state):
            read.append((selector.label, state))
            return next(looks)

        def await_condition(look, done, **kwargs):
            while not done(value := look()):
                pass
            return value

        navigator = types.SimpleNamespace(latest={"sources": []}, current=current)
        deadline = types.SimpleNamespace(remaining=5.0)
        node = {"role": "button", "label": "Print", "provider_window": None,
                "provider_build_id": "build", "provider_ancestors": []}
        with mock.patch.object(interactive, "await_condition", await_condition):
            picked = interactive.PickedTarget(object(), "seeddesk-desktop", deadline, navigator)
            self.assertTrue(picked.settled(node, True))
        self.assertEqual(len(read), 3, "the control is looked at until it takes a press")
        self.assertEqual(read[-1], ("Print", {"enabled": True, "supports_press": True}))

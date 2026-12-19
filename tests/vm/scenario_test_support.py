from __future__ import annotations

import contextlib
import json
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Iterator, Sequence
from pathlib import Path
from typing import Any
from unittest import mock

VM_TESTS = Path(__file__).resolve().parent
ROOT = VM_TESTS.parent.parent
SCRIPTS = ROOT / "scripts"

for _path in (VM_TESTS, SCRIPTS):
    _text = str(_path)
    if _text not in sys.path:
        sys.path.insert(0, _text)

import atomic_file  # noqa: E402
from vm_acceptance.configuration import Clock  # noqa: E402
from vm_acceptance.operation import Deadline  # noqa: E402


class ManualClock:

    def __init__(
        self,
        start: float = 0.0,
        *,
        sleep_error: str | None = None,
    ) -> None:
        self.now = float(start)
        self.sleeps: list[float] = []
        self._sleep_error = sleep_error

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        if self._sleep_error is not None:
            raise AssertionError(self._sleep_error)
        self.sleeps.append(seconds)
        self.now += seconds

    def advance(self, seconds: float) -> float:
        self.now += seconds
        return self.now

    def clock(self) -> Clock:
        return Clock(self.monotonic, self.sleep)

    def deadline(self, seconds: float = 10.0, *, dilate: bool = False) -> Deadline:
        return Deadline.after(seconds, dilate=dilate, clock=self.clock())


def frozen_clock(now: float = 0.0, *, sleep_error: str | None = None) -> Clock:
    if sleep_error is None:
        return Clock(lambda: now, lambda _seconds: None)

    def forbid_sleep(_seconds: float) -> None:
        raise AssertionError(sleep_error)

    return Clock(lambda: now, forbid_sleep)


def temp_dir(case: unittest.TestCase) -> Path:
    directory = tempfile.TemporaryDirectory()
    case.addCleanup(directory.cleanup)
    return Path(directory.name)


def write_json(path: Path, data: object) -> Path:
    atomic_file.write_text(path, json.dumps(data), encoding="utf-8")
    return path


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


@contextlib.contextmanager
def patch_attrs(
    target: object, /, *mock_names: str, **attrs: object
) -> Iterator[dict[str, Any]]:
    with contextlib.ExitStack() as stack:
        entered = {
            name: stack.enter_context(mock.patch.object(target, name))
            for name in mock_names
        }
        for name, value in attrs.items():
            entered[name] = stack.enter_context(mock.patch.object(target, name, value))
        yield entered


def ssh_result(
    stdout: str = "",
    stderr: str = "",
    returncode: int = 0,
    args: Any = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess([] if args is None else args, returncode, stdout, stderr)


def proc_stat_line(
    pid: int,
    start_ticks: int,
    *,
    comm: str = "fixture worker",
    state: str = "S",
    ppid: int = 1,
) -> str:
    fields = [state, str(ppid), *("0" for _ in range(17)), str(start_ticks)]
    return f"{pid} ({comm}) " + " ".join(fields)


def write_ppm(
    path: Path,
    width: int,
    height: int,
    fill: tuple[int, int, int] = (0, 0, 0),
    rects: Sequence[tuple[int, int, int, int, tuple[int, int, int]]] = (),
) -> Path:
    if width < 0 or height < 0:
        raise ValueError(f"PPM dimensions must be non-negative: {width}x{height}")
    if len(fill) != 3:
        raise ValueError(f"PPM fill color must have 3 channels: {fill!r}")
    pixels = bytearray(bytes(fill) * (width * height))
    for left, top, right, bottom, color in rects:
        if len(color) != 3:
            raise ValueError(f"PPM rectangle color must have 3 channels: {color!r}")
        if not (0 <= left <= right <= width and 0 <= top <= bottom <= height):
            raise ValueError(
                f"PPM rectangle {(left, top, right, bottom)!r} out of bounds for {width}x{height}"
            )
        row_bytes = bytes(color) * (right - left)
        if not row_bytes:
            continue
        for row in range(top, bottom):
            start = (row * width + left) * 3
            pixels[start : start + len(row_bytes)] = row_bytes
    atomic_file.write_bytes(path, f"P6\n{width} {height}\n255\n".encode("ascii") + bytes(pixels))
    return path


def desktop_snapshot(
    *,
    session_id: str = "session-1",
    launches: Sequence[dict[str, Any]] = (),
    windows: Sequence[dict[str, Any]] = (),
) -> dict[str, Any]:
    launch_list = list(launches)
    window_list = list(windows)
    return {
        "schema": 1,
        "session_id": session_id,
        "launches_complete": True,
        "launches_total": len(launch_list),
        "launches": launch_list,
        "windows_complete": True,
        "windows_total": len(window_list),
        "windows": window_list,
    }


def drain_subprocess(process: subprocess.Popen[Any], *, timeout: float = 5.0) -> None:
    try:
        if process.stdin is not None and not process.stdin.closed:
            process.stdin.close()
    finally:
        try:
            try:
                process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=timeout)
        finally:
            for stream in (process.stdout, process.stderr):
                if stream is not None and not stream.closed:
                    stream.close()

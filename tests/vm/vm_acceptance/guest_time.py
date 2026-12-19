"""
Counts wall time minus cgroup v2 cpu/memory/io.pressure full totals (loaded servers stalled guests
12-20 s under memory pressure); falls back to wall clock if unreadable.
Approximates guest run time (can undercount partial stalls or overcount harness/QEMU I/O waits and
overlapping PSI); installed into configuration.SYSTEM_CLOCK by vm_test.py.
"""

from __future__ import annotations

from collections.abc import Callable
import os
from pathlib import Path
import threading

PRESSURE_FILES = ("cpu.pressure", "memory.pressure", "io.pressure")
MICROS = 1_000_000
NANOS = 1_000_000_000
PROC = Path("/proc")
#: Comm prefix of QEMU guest processes whose thread runqueue delay is tracked when no PID is registered explicitly.
QEMU_COMM_PREFIX = "qemu-system-"

#: Orders every reading of every `GuestTime` and live QEMU PID registration. A VM job's mode worker is forked from a
#: harness whose other threads may hold it at that moment; the child takes a lock of its own, never their copy.
_LOCK = threading.Lock()
_GUEST_PIDS: set[int] = set()


def _new_lock_in_child() -> None:
    global _LOCK
    _LOCK = threading.Lock()
    _GUEST_PIDS.clear()


os.register_at_fork(after_in_child=_new_lock_in_child)


def register_guest_pid(pid: int) -> None:
    if pid > 0:
        with _LOCK:
            _GUEST_PIDS.add(pid)


def unregister_guest_pid(pid: int) -> None:
    with _LOCK:
        _GUEST_PIDS.discard(pid)


def _schedstat_wait_ns(text: str) -> int | None:
    """`schedstat`'s runqueue wait delay (field 2), in nanoseconds, or None when malformed."""
    fields = text.split()
    if len(fields) < 2 or not (fields[0].isdigit() and fields[1].isdigit()):
        return None
    return int(fields[1])


def _group_qemu_pids(group: Path, *, proc: Path = PROC) -> set[int]:
    try:
        raw_pids = (group / "cgroup.procs").read_text(encoding="ascii").split()
    except (OSError, UnicodeDecodeError):
        return set()
    found: set[int] = set()
    for raw in raw_pids:
        if not raw.isdigit():
            continue
        pid = int(raw)
        try:
            comm = (proc / str(pid) / "comm").read_text(encoding="ascii", errors="replace").strip()
        except OSError:
            continue
        if comm.startswith(QEMU_COMM_PREFIX):
            found.add(pid)
    return found


def _read_process_wait_ns(pids: set[int], *, proc: Path = PROC) -> dict[tuple[int, int], int]:
    snapshot: dict[tuple[int, int], int] = {}
    for pid in pids:
        task_dir = proc / str(pid) / "task"
        try:
            tids = os.listdir(task_dir)
        except OSError:
            continue
        for tid_name in tids:
            if not tid_name.isdigit():
                continue
            try:
                wait_ns = _schedstat_wait_ns((task_dir / tid_name / "schedstat").read_text(encoding="ascii"))
            except (OSError, UnicodeDecodeError):
                continue
            if wait_ns is not None:
                snapshot[(pid, int(tid_name))] = wait_ns
    return snapshot


class QemuRunwait:
    """
    Tracks max per-thread schedstat wait delta across QEMU threads: cgroup full CPU PSI misses a
    starved vCPU whenever the harness, QEMU I/O, or another vCPU is awake.
    Max-delta measures actual guest vCPU preemption without counting idle/hung guests or inflating
    multi-vCPU waits past wall time.
    """

    def __init__(self, pids: Callable[[], set[int]], *, proc: Path = PROC):
        self._pids = pids
        self._proc = proc
        self._previous: dict[tuple[int, int], int] | None = None

    def delta_seconds(self) -> float | None:
        pids = self._pids()
        if not pids:
            self._previous = None
            return None
        current = _read_process_wait_ns(pids, proc=self._proc)
        previous = self._previous
        self._previous = current
        if not current:
            return None
        if previous is None:
            return 0.0
        max_wait_ns = 0
        for key, wait_ns in current.items():
            prior = previous.get(key)
            if prior is not None and wait_ns > prior:
                max_wait_ns = max(max_wait_ns, wait_ns - prior)
        return max_wait_ns / NANOS


class CombinedStalls:
    """Combines cgroup `full` PSI (CPU/memory/IO) with QEMU thread runqueue wait without double-counting CPU."""

    def __init__(self, group: GroupStalls, runwait: QemuRunwait):
        self._group = group
        self._runwait = runwait
        self._previous_psi: dict[str, int] = {}
        self._total = 0.0

    def seconds(self) -> float | None:
        psi = self._group.components()
        qemu_delta = self._runwait.delta_seconds()
        if not psi and qemu_delta is None:
            return None
        deltas: dict[str, float] = {}
        for name, value in psi.items():
            prior = self._previous_psi.get(name)
            self._previous_psi[name] = value
            if prior is not None and value > prior:
                deltas[name] = (value - prior) / MICROS
            else:
                deltas[name] = 0.0
        cpu_delta = max(deltas.get("cpu.pressure", 0.0), qemu_delta or 0.0)
        self._total += cpu_delta + deltas.get("memory.pressure", 0.0) + deltas.get("io.pressure", 0.0)
        return self._total


def full_total(text: str) -> int | None:
    """The `total=` of a pressure file's `full` line, in microseconds; None where it has none."""
    for line in text.splitlines():
        fields = line.split()
        if fields[:1] == ["full"]:
            for field in fields[1:]:
                if field.startswith("total="):
                    value = field[len("total="):]
                    return int(value) if value.isdigit() else None
    return None


class GroupStalls:

    def __init__(self, group: Path):
        self.group = group

    @classmethod
    def of_process(cls, *, membership: Path = Path("/proc/self/cgroup"),
                   root: Path = Path("/sys/fs/cgroup")) -> GroupStalls | None:
        """This process's own group (its unified `0::` line), or None where it names none."""
        try:
            rows = membership.read_text(encoding="ascii").splitlines()
        except (OSError, UnicodeDecodeError):
            return None
        for row in rows:
            if row.startswith("0::"):
                relative = Path(row[3:].lstrip("/"))
                if ".." in relative.parts:
                    return None
                return cls(root / relative)
        return None

    def components(self) -> dict[str, int]:
        totals: dict[str, int] = {}
        for name in PRESSURE_FILES:
            try:
                total = full_total((self.group / name).read_text(encoding="ascii"))
            except (OSError, UnicodeDecodeError):
                continue
            if total is not None:
                totals[name] = total
        return totals

    def seconds(self) -> float | None:
        totals = self.components()
        return sum(totals.values()) / MICROS if totals else None


class GuestTime:
    """Wall clock minus lost execution share under _LOCK; starts at the wall clock's reading so
    deadlines taken before installation keep their meaning.
    """

    def __init__(self, stalled: Callable[[], float | None]):
        self._stalled = stalled
        self._first: float | None = None
        self._wall = 0.0
        self._stall: float | None = None
        self._ran = 0.0
        self._lost = 0.0

    def at(self, wall: float) -> float:
        with _LOCK:
            stall = self._stalled()
            if self._first is None:
                self._first = self._wall = self._ran = wall
                self._stall = stall
                return wall
            interval = max(0.0, wall - self._wall)
            lost = 0.0
            if stall is not None:
                if self._stall is not None:
                    lost = min(interval, max(0.0, stall - self._stall))
                # A total that went unread meanwhile counts against the next interval only.
                self._stall = stall
            self._wall = max(self._wall, wall)
            self._ran += interval - lost
            self._lost += lost
            return self._ran

    def summary(self) -> dict[str, float]:
        with _LOCK:
            wall = 0.0 if self._first is None else self._wall - self._first
            return {"wall_seconds": round(wall, 3), "ran_seconds": round(wall - self._lost, 3),
                    "stalled_seconds": round(self._lost, 3)}

    @classmethod
    def for_process(cls) -> GuestTime | None:
        stalls = GroupStalls.of_process()
        if stalls is None:
            return None

        def live_qemu_pids() -> set[int]:
            # `_LOCK` is already held by `GuestTime.at()`.
            return set(_GUEST_PIDS) if _GUEST_PIDS else _group_qemu_pids(stalls.group)

        return cls(CombinedStalls(stalls, QemuRunwait(live_qemu_pids)).seconds)

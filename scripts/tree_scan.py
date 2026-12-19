"""Parallel tree-check scanner sharing one python_source parse per file; splits costly files via
PART_SHARE and queues largest-first in a pipe (single-item reads are atomic; closed writer EOF ends
workers). Reassembles results in fixed order independent of worker scheduling and returns exceptions
in Outcome to re-raise via Outcome.value.
"""
from __future__ import annotations

import ctypes
from dataclasses import dataclass
import fcntl
import os
import pickle
import selectors
import signal
import struct
import threading
import traceback
from typing import Any, Callable, Mapping, Sequence

import python_source

#: The tree check's processes at most, the caller included: it runs on the
#: gate's machine before the gate's own work starts, never beside it.
MAX_PROCESSES = 12
_PR_SET_PDEATHSIG = 1
#: A worker's signals: the default action, never the caller's handlers.
_WORKER_SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGQUIT)
#: One entry of the queue: the number of a batch of units.
_ENTRY = struct.Struct("=I")
#: A unit of the scan costs at most about this share of one process's part of the whole (each file's size times
#: the rules that read it): a costlier file is read in parts, each by every `n`th of its rules.
PART_SHARE = 8


@dataclass(frozen=True)
class Rule:
    """One rule's reading of single files: `paths` it reads and `read(path,
    data)`, which must depend on nothing but its arguments and what the
    caller settled before the scan started."""
    paths: Sequence[str]
    read: Callable[[str, bytes], Any]


@dataclass(frozen=True)
class Outcome:
    result: Any = None
    error: BaseException | None = None

    @property
    def value(self) -> Any:
        if self.error is not None:
            raise self.error
        return self.result


class WorkerFailed(RuntimeError):
    """A scan worker ended without sending its results."""


def processes() -> int:
    """How many processes a scan uses here: the CPUs this process may run on,
    at most `MAX_PROCESSES`; one, without forking, beside other threads,
    whose locks a fork could copy while they are held."""
    if threading.active_count() > 1:
        return 1
    return max(1, min(MAX_PROCESSES, len(os.sched_getaffinity(0))))


def worker_processes() -> int:
    available = processes()
    budget = os.environ.get("SEEDDESK_TEST_WORKER_CPUS", "").strip()
    if budget.isdigit() and int(budget) >= 1:
        available = min(available, int(budget))
    return max(1, available)


def scan_tree(contents: Mapping[str, bytes], paths: Sequence[str],
              read_fn: Callable[[str, bytes], Sequence[tuple[str, str]]], *,
              stale_fn: Callable[[Mapping[str, bytes]], Sequence[tuple[str, str, str]]] | None = None,
              count: int | None = None) -> list[tuple[str, str, str]]:
    ordered = sorted(paths)
    workers = worker_processes() if count is None else max(1, min(count, MAX_PROCESSES))
    if workers < 2 or len(ordered) < 16:
        found = [(path, finding, rule) for path in ordered for finding, rule in read_fn(path, contents[path])]
        if stale_fn is not None:
            found.extend(stale_fn(contents))
        return found
    with Scan(contents, {"rule": Rule(ordered, read_fn)}, count=workers) as scan:
        stale = list(stale_fn(contents)) if stale_fn is not None else []
        outcomes = scan.results()["rule"]
    found = [(path, finding, rule) for path in ordered for finding, rule in outcomes[path].value]
    found.extend(stale)
    return found


def _read_file(rules: Mapping[str, Rule], names: tuple[str, ...], path: str, data: bytes) -> dict[str, Outcome]:
    outcomes = {}
    with python_source.shared():
        for name in names:
            try:
                outcomes[name] = Outcome(rules[name].read(path, data))
            except Exception as error:
                outcomes[name] = Outcome(error=error)
    return outcomes


def _portable(outcomes: dict[str, Outcome]) -> dict[str, Outcome]:
    """Outcomes a pipe can carry: one that cannot be pickled goes as the text
    of why, raised where its result is taken."""
    for name, outcome in outcomes.items():
        try:
            pickle.loads(pickle.dumps(outcome))
        except Exception as error:
            text = "".join(traceback.format_exception(outcome.error if outcome.error is not None else error))
            outcomes[name] = Outcome(error=WorkerFailed(f"a tree check worker could not send a result:\n{text}"))
    return outcomes


def _queue_entries(writer: int, wanted: int) -> int:
    """How many numbers the queue pipe holds without its writer waiting:
    enough for `wanted` where the pipe may grow that far."""
    try:
        capacity = fcntl.fcntl(writer, fcntl.F_SETPIPE_SZ, max(1, wanted) * _ENTRY.size)
    except OSError:
        capacity = fcntl.fcntl(writer, fcntl.F_GETPIPE_SZ)
    return capacity // _ENTRY.size


def _batches(order: list, entries: int) -> list[list]:
    """`order` in at most `entries` batches: one unit each where the queue
    holds a number per unit, else runs of neighbours in size, largest first."""
    size = max(1, -(-len(order) // max(1, entries)))
    return [order[start:start + size] for start in range(0, len(order), size)]


class Scan:
    """Starts workers on entry so caller work before results() overlaps with scanning; with one
    process, results() scans inline. Leaving the with-block terminates and reaps every worker still
    running regardless of how it exits.
    """

    def __init__(self, contents: Mapping[str, bytes], rules: Mapping[str, Rule], *,
                 count: int | None = None):
        self.contents = contents
        self.rules = dict(rules)
        wanted: dict[str, list[str]] = {}
        for name, rule in self.rules.items():
            for path in rule.paths:
                names = wanted.setdefault(path, [])
                if name not in names:
                    names.append(name)
        self.wanted = {path: tuple(names) for path, names in wanted.items()}
        # Largest first, so that no process is left with a large file at the end.
        self.order = sorted(self.wanted, key=lambda path: (-len(contents[path]), path))
        count = processes() if count is None else count
        self.count = max(1, min(count, MAX_PROCESSES, len(self.order)))
        self.units = self._units()
        self.batches: list[list[tuple[str, tuple[str, ...]]]] = [[unit] for unit in self.units]
        self.queue: int | None = None
        self.workers: list[tuple[int, int]] = []

    def _units(self) -> list[tuple[str, tuple[str, ...]]]:
        """Partition (rule, file) pairs into work units costliest-first, splitting costly files so
        every pair lies in exactly one unit.
        """
        costs = {path: max(1, len(self.contents[path])) * len(names) for path, names in self.wanted.items()}
        budget = max(1, sum(costs.values()) // (self.count * PART_SHARE))
        units = []
        for path in self.order:
            names = self.wanted[path]
            parts = 1 if self.count < 2 else max(1, min(len(names), -(-costs[path] // budget)))
            units.extend((path, names[index::parts]) for index in range(parts))
        return sorted(units, key=lambda unit: (-max(1, len(self.contents[unit[0]])) * len(unit[1]), unit[0], unit[1]))

    def __enter__(self) -> Scan:
        if self.count < 2:
            return self
        try:
            self._fill_queue()
            for _ in range(self.count - 1):
                self.workers.append(self._fork())
        except BaseException:
            self._stop()
            raise
        return self

    def __exit__(self, *_exception) -> None:
        self._stop()

    def _fill_queue(self) -> None:
        reader, writer = os.pipe()
        self.queue = reader
        try:
            self.batches = _batches(self.units, _queue_entries(writer, len(self.units)))
            payload = memoryview(b"".join(_ENTRY.pack(number) for number in range(len(self.batches))))
            while payload:
                payload = payload[os.write(writer, payload):]
        finally:
            os.close(writer)

    def _take(self) -> list[tuple[str, tuple[str, ...]]] | None:
        entry = os.read(self.queue, _ENTRY.size)
        if not entry:
            return None
        if len(entry) != _ENTRY.size:
            raise WorkerFailed(f"the tree check queue gave a torn entry of {len(entry)} bytes")
        return self.batches[_ENTRY.unpack(entry)[0]]

    def _read_queue(self, results: dict[str, dict[str, Outcome]], portable: bool) -> None:
        while (batch := self._take()) is not None:
            for path, names in batch:
                outcomes = _read_file(self.rules, names, path, self.contents[path])
                results.setdefault(path, {}).update(_portable(outcomes) if portable else outcomes)

    def _fork(self) -> tuple[int, int]:
        reader, writer = os.pipe()
        parent = os.getpid()
        try:
            pid = os.fork()
        except BaseException:
            os.close(reader)
            os.close(writer)
            raise
        if pid == 0:  # pragma: no cover - the worker leaves only through os._exit
            status = 1
            try:
                os.close(reader)
                for _pid, other in self.workers:
                    os.close(other)
                for number in _WORKER_SIGNALS:
                    signal.signal(number, signal.SIG_DFL)
                # A worker never outlives the check that started it.
                ctypes.CDLL(None, use_errno=True).prctl(_PR_SET_PDEATHSIG, signal.SIGKILL, 0, 0, 0)
                if os.getppid() == parent:
                    results: dict[str, dict[str, Outcome]] = {}
                    self._read_queue(results, portable=True)
                    view = memoryview(pickle.dumps(results, protocol=pickle.HIGHEST_PROTOCOL))
                    while view:
                        view = view[os.write(writer, view):]
                    status = 0
            except BaseException:
                traceback.print_exc()
            finally:
                os._exit(status)
        os.close(writer)
        return pid, reader

    def results(self) -> dict[str, dict[str, Outcome]]:
        read: dict[str, dict[str, Outcome]] = {}
        if self.queue is None:
            for path in self.order:
                read[path] = _read_file(self.rules, self.wanted[path], path, self.contents[path])
        else:
            self._read_queue(read, portable=False)
            for payload in self._receive():
                for path, outcomes in pickle.loads(payload).items():
                    read.setdefault(path, {}).update(outcomes)
        missing = [(name, path) for path in self.order for name in self.wanted[path] if name not in read.get(path, {})]
        if missing:
            raise WorkerFailed(f"no tree check process read {missing[0][1]} for {missing[0][0]}")
        # In the scan's own order, whichever process read which file or part.
        found: dict[str, dict[str, Outcome]] = {name: {} for name in self.rules}
        for path in self.order:
            for name in self.wanted[path]:
                found[name][path] = read[path][name]
        return found

    def _receive(self) -> list[bytes]:
        """Every worker's results, read as they come; every worker reaped."""
        chunks: dict[int, list[bytes]] = {reader: [] for _pid, reader in self.workers}
        with selectors.DefaultSelector() as selector:
            for _pid, reader in self.workers:
                selector.register(reader, selectors.EVENT_READ)
            while selector.get_map():
                for key, _events in selector.select():
                    chunk = os.read(key.fd, 1 << 20)
                    if chunk:
                        chunks[key.fd].append(chunk)
                    else:
                        selector.unregister(key.fd)
        failed = []
        order = list(self.workers)
        while self.workers:
            pid, reader = self.workers[0]
            _pid, status = os.waitpid(pid, 0)
            del self.workers[0]
            os.close(reader)
            if status != 0:
                failed.append(status)
        if failed:
            raise WorkerFailed(f"a tree check worker ended with wait status {failed[0]} before sending its results")
        return [b"".join(chunks[reader]) for _pid, reader in order]

    def _stop(self) -> None:
        workers, self.workers = self.workers, []
        for pid, _reader in workers:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for pid, reader in workers:
            os.close(reader)
            try:
                os.waitpid(pid, 0)
            except ChildProcessError:
                pass
        if self.queue is not None:
            os.close(self.queue)
            self.queue = None

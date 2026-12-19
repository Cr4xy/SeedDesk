"""
Fresh per-test cgroup fixtures (with owned_cgroup() as group) keeping the parent private (no
caller-supplied parent/lease) and retiring the exact child tree via context or TestOwnership.
Missing delegation must raise an explicit fixture error, never skip locally or run outside the pool.
"""
from __future__ import annotations

from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
import os
from pathlib import Path
import secrets
import select
import sys
import threading
import time

import process_scope

LEASE_ENV = "SEEDDESK_TEST_WORKER_LEASE"


def _lease_standing(value):
    del value
    return None


class CgroupFixtureError(RuntimeError):
    """The runner could not provide or retire an owned cgroup fixture."""


@dataclass(frozen=True)
class OwnedCgroup:
    root: Path
    main: Path
    device: int
    inode: int
    ceiling: int
    cpus: tuple[int, ...]


_runner_factory = ContextVar("python_cgroup_runner", default=None)
_test_owner = ContextVar("python_cgroup_test", default=None)
_DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW


def _write(group: int, name: str, value: str) -> None:
    descriptor = os.open(name, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=group)
    try:
        os.write(descriptor, value.encode("ascii"))  # atomic-write: exempt kernel cgroup controls, never published files
    finally:
        os.close(descriptor)


def _remove_children(group: int) -> None:
    """Remove empty descendants relative to the pinned owned root only."""
    with os.scandir(group) as entries:
        for entry in entries:
            if entry.is_dir(follow_symlinks=False):
                child = os.open(entry.name, _DIRECTORY, dir_fd=group)
                try:
                    _remove_children(child)
                finally:
                    os.close(child)
                os.rmdir(entry.name, dir_fd=group)


class _Fixture:
    def __init__(self, group: OwnedCgroup, descriptor: int):
        self.group = group
        self.descriptor = descriptor

    def dispose(self) -> None:
        if self.descriptor is not None:
            os.close(self.descriptor)
            self.descriptor = None

    def _matches(self) -> bool:
        try:
            entry = self.group.root.stat(follow_symlinks=False)
        except FileNotFoundError:
            return False
        if (entry.st_dev, entry.st_ino) != (self.group.device, self.group.inode):
            raise CgroupFixtureError("the owned fixture cgroup was replaced; refusing retirement")
        return True

    def close(self) -> None:
        if self.descriptor is None:
            return
        # A worker may already have retired this exact group. Never operate on
        # a replacement found at its former name, or follow a symlink there.
        if not self._matches():
            self.dispose()
            return
        _write(self.descriptor, "cgroup.kill", "1\n")
        events = os.open("cgroup.events", os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW,
                         dir_fd=self.descriptor)
        try:
            poller = select.poll()
            poller.register(events, select.POLLPRI | select.POLLERR)
            next_report = time.monotonic() + 60
            while True:
                os.lseek(events, 0, os.SEEK_SET)
                fields = dict(line.split() for line in os.read(events, 4096).decode("ascii").splitlines())
                if fields.get("populated") == "0":
                    break
                if fields.get("populated") != "1":
                    raise CgroupFixtureError("the owned fixture cgroup has no population evidence")
                # Like process_scope, retain ownership through kernel waits.
                # A kill request alone never proves the tree has ended.
                poller.poll(1000)
                if time.monotonic() >= next_report:
                    print("Waiting for the owned fixture cgroup to empty after retirement.",
                          file=sys.stderr, flush=True)
                    next_report = time.monotonic() + 60
        finally:
            os.close(events)
        _remove_children(self.descriptor)
        if self._matches():
            os.rmdir(self.group.root)
        self.dispose()


class _Factory:
    def __init__(self, parent: str | None):
        self.parent = parent
        self._groups = None
        self.lease = os.environ.get(LEASE_ENV)
        self.pid = os.getpid()

    @property
    def groups(self):
        if self._groups is None:
            # Ordinary copied Python runners need none of the Rust runtime's
            # resources. Load its allocator only when a fixture requests one.
            from rust_test_runtime import TestCgroups
            self._groups = TestCgroups(self.parent)
            # Multiple runners may share admission without sharing counters.
            self._groups.made = secrets.randbits(64)
        return self._groups

    def make(self, owner) -> _Fixture:
        with process_scope.cancellation_scope() as cancellation:
            # The child and its descriptor must acquire an owner before any
            # pending cancellation can unwind acquisition, including the gap
            # between successful mkdir/open and their return to Python.
            with cancellation.defer():
                fixture = self._acquire(owner)
            try:
                cancellation.checkpoint()
            except BaseException:
                with cancellation.defer():
                    fixture.close()
                raise
            return fixture

    def _acquire(self, owner) -> _Fixture:
        if os.getpid() != self.pid:
            raise CgroupFixtureError("a child process cannot borrow the runner's fixture authority")
        refusal = _lease_standing(self.lease)
        if refusal is not None:
            raise CgroupFixtureError(f"a cgroup fixture requires live Test Worker Pool admission: {refusal}")
        parent = self.groups.parent
        if parent is None:
            raise CgroupFixtureError("the admitted Python job has no delegated memory cgroup")
        ceiling = (parent / "memory.max").read_text(encoding="ascii").strip()
        if not ceiling.isdigit() or int(ceiling) <= 0:
            raise CgroupFixtureError("the admitted Python job has no finite memory ceiling")
        try:
            root = self.groups.make(required=True)
        except OSError as error:
            raise CgroupFixtureError(f"the admitted Python job could not create a fresh fixture cgroup: {error}") from error
        if root is None:
            raise CgroupFixtureError("the admitted Python job could not create a fresh fixture cgroup")
        descriptor = fixture = None
        registered = False
        try:
            descriptor = os.open(root, _DIRECTORY)
            entry = os.fstat(descriptor)
            fixture = _Fixture(OwnedCgroup(root, root / "main", entry.st_dev, entry.st_ino,
                                          int(ceiling), tuple(sorted(os.sched_getaffinity(0)))), descriptor)
            # Register before configuring; synchronous failures before this
            # registration also retire the already acquired child below.
            owner.fixtures.append(fixture)
            registered = True
            _write(descriptor, "memory.max", ceiling + "\n")
            _write(descriptor, "memory.oom.group", "1\n")
            os.mkdir("main", mode=0o755, dir_fd=descriptor)
            _write(descriptor, "cgroup.subtree_control", "+memory\n")
        except BaseException:
            if fixture is not None:
                try:
                    fixture.close()
                finally:
                    if not registered:
                        fixture.dispose()
            else:
                if descriptor is not None:
                    os.close(descriptor)
                self.groups.remove(root)
            raise
        return fixture


@contextmanager
def _runner(parent: str | None):
    """Runner-only installation from captured admission, before discovery."""
    token = _runner_factory.set(_Factory(parent))
    try:
        yield
    finally:
        _runner_factory.reset(token)


class _TestScope:
    def __init__(self):
        self.fixtures: list[_Fixture] = []
        self.pid = os.getpid()
        self.thread = threading.get_ident()
        self.active = True
        self.factory = _runner_factory.get()

    def close(self) -> None:
        problems = []
        for fixture in reversed(self.fixtures):
            try:
                fixture.close()
            except Exception as error:
                problems.append(str(error))
            finally:
                fixture.dispose()
        if problems:
            raise CgroupFixtureError("; ".join(problems))


@contextmanager
def _test_scope():
    owner = _TestScope()
    token = _test_owner.set(owner)
    try:
        yield
    finally:
        _test_owner.reset(token)
        owner.active = False
        owner.close()


@contextmanager
def owned_cgroup():
    """
    Issue and auto-retire one child cgroup for an active standard-runner test with genuine admission
    and delegated memory control.
    Forbidden in class/module setup and subprocesses; returned metadata grants no parent cleanup
    authority.
    """
    owner = _test_owner.get()
    if (owner is None or not owner.active or owner.pid != os.getpid()
            or owner.thread != threading.get_ident() or owner.factory is None):
        raise CgroupFixtureError("owned_cgroup() requires an active standard Python runner test")
    fixture = owner.factory.make(owner)
    try:
        yield fixture.group
    finally:
        fixture.close()

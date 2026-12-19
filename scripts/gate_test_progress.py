#!/usr/bin/env python3
"""Observe the existing Python/libtest harness without changing its concurrency."""
from __future__ import annotations

import os
from pathlib import Path
import re
import sys
import unittest

import gate_history
import host_storage
import job_trace as progress


def harness_identity(test_id: str) -> str:
    """How `scripts/check_identity.py` names a `unittest` method."""

    return f"harness:{test_id}"


class TestObserver:
    #: Env vars stripped from tests and their subprocesses so observer state never leaks and test
    #: fixtures running failing gates cannot corrupt the real gate-failure record.
    OWNED_ENVIRONMENT = (
        progress.DIRECTORY_ENV, progress.PARENT_ENV, progress.ATTEMPT_ENV,
        gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV,
    )

    def __init__(self):
        self.environment = {name: os.environ.pop(name) for name in self.OWNED_ENVIRONMENT
                            if name in os.environ}
        self.started = {}

    def call(self, function, *args, **kwargs):
        # Tests and the subprocesses they create never inherit gate observer
        # state. Only these brief hooks write to the outer trace and record.
        previous = {name: os.environ.get(name) for name in self.environment}
        os.environ.update(self.environment)
        try:
            return function(*args, **kwargs)
        finally:
            for name, value in previous.items():
                if value is None:
                    os.environ.pop(name, None)
                else:
                    os.environ[name] = value

    def start(self, name, check=None):
        self.started[name] = self.call(progress.start, name, kind="tests", check=check)

    def finish(self, name, success, outcome=None, memory_peak_bytes=None):
        identifier = self.started.pop(name, None)
        if identifier is not None:
            self.call(progress.finish, identifier, success, outcome, memory_peak_bytes=memory_peak_bytes)


def test_result_class(observer: TestObserver):
    class Result(unittest.TextTestResult):
        host_unusable = False

        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.storage_failures = set()

        def addError(self, test, err):
            if host_storage.storage_error(err[1]):
                self.storage_failures.add(test)
            super().addError(test, err)

        def addFailure(self, test, err):
            if host_storage.storage_error(err[1]):
                self.storage_failures.add(test)
            super().addFailure(test, err)

        def addSubTest(self, test, subtest, err):
            if err is not None and host_storage.storage_error(err[1]):
                self.storage_failures.add(test)
            super().addSubTest(test, subtest, err)

        def startTest(self, test):
            observer.start(test.id(), harness_identity(test.id()))
            super().startTest(test)

        def stopTest(self, test):
            failed = any(item is test for item, _ in self.failures + self.errors)
            failed |= test in self.unexpectedSuccesses
            failed |= any(item.test_case is test for item, _ in self.failures + self.errors
                          if isinstance(item, unittest.case._SubTest))
            skipped = any(item is test for item, _ in self.skipped)
            # Formatted tracebacks include source and fixture messages. Keep
            # the actual exception before unittest turns it into arbitrary text.
            storage_failure = test in self.storage_failures
            observer.finish(test.id(), not failed,
                            "interrupted" if storage_failure else "failed" if failed else "skipped" if skipped else "passed")
            if storage_failure:
                self.host_unusable = True
                observer.call(host_storage.report, f"Python check {test.id()} ran out of disk space")
                self.stop()
            super().stopTest(test)

    return Result


class RustObserver(TestObserver):

    #: The Rust runtime keeps the gate environment off the test executable it
    #: starts itself, so only the observer state moves here.
    OWNED_ENVIRONMENT = (progress.DIRECTORY_ENV, progress.PARENT_ENV, progress.ATTEMPT_ENV)
    OUTCOMES = {"ok": "passed", "failed": "failed", "ignored": "skipped"}

    def __init__(self, executable: str):
        super().__init__()
        from rust_test_runtime import identity_prefix

        name = "Rust tests " + re.sub(r"-[0-9a-f]{8,}$", "", Path(executable).name)
        # `root:<package>::` or `app:<package>::`, from the package Cargo names
        # to its runner; the executable's file name names only its target.
        self.prefix = identity_prefix()
        try:
            self.suite = self.call(progress.start, name, kind="tests")
        except BaseException:
            os.environ.update(self.environment)
            raise

    def start(self, name, check=None):
        self.started[name] = self.call(progress.start, name, parent=self.suite, kind="tests",
                                       check=None if self.prefix is None else self.prefix + name)

    def observe(self, record: dict) -> None:
        if record.get("type") == "test" and isinstance(record.get("name"), str):
            name, event = record["name"], record.get("event")
            if event == "started":
                self.start(name)
            elif event in self.OUTCOMES:
                peak = record.get("memory_peak_bytes")
                self.finish(name, event != "failed", self.OUTCOMES[event],
                            memory_peak_bytes=peak if isinstance(peak, int) and not isinstance(peak, bool) else None)

    def close(self, success: bool) -> None:
        try:
            # These never reported an end: their executable stopped while they
            # ran. That is not the test failing, and the record says so.
            for name in list(self.started):
                self.finish(name, False, "interrupted")
            self.call(progress.finish, self.suite, success)
        finally:
            os.environ.update(self.environment)


def rust_tests(arguments: list[str]) -> int:
    from rust_test_runtime import run
    return run(arguments)


if __name__ == "__main__":
    # The Python lane is `checkpoint_unittest.py`, which composes this
    # module's observer onto the one runner every operation uses.
    operation, *arguments = sys.argv[1:]
    if operation != "rust":
        print("usage: gate_test_progress.py rust EXECUTABLE [ARGUMENT ...]", file=sys.stderr)
        raise SystemExit(2)
    raise SystemExit(rust_tests(arguments))

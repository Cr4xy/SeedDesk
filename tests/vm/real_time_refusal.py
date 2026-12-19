"""
Refuse real clocks, sleeps, timed waits, and raw threads inside tests via
`RealTimeInTest(BaseException)` so `except Exception:` cannot swallow it.
Unbounded waits and zero-timeout polls stay allowed; enter via `refuse_real_time()` in `setUp` or
`@refusing_real_time`.
"""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
from collections.abc import Iterator
import functools
import select
import socket
import subprocess
import threading
import time
from unittest import mock


class RealTimeInTest(BaseException):
    """A test reached the real clock, slept, waited with a limit or started a thread."""


def _refused(what: str):
    def call(*_arguments, **_keywords):
        raise RealTimeInTest(f"{what} in a test that its inputs must decide: pass a manual clock "
                             "or wait for the event itself")
    return call


@contextmanager
def refuse_real_time() -> Iterator[None]:
    original_wait = subprocess.Popen.wait
    original_poll = select.poll

    def wait(process, timeout=None):
        if timeout is not None:
            _refused("Popen.wait with a time limit")()
        return original_wait(process)

    class Poll:
        def __init__(self):
            self._poll = original_poll()

        def register(self, *arguments):
            return self._poll.register(*arguments)

        def unregister(self, *arguments):
            return self._poll.unregister(*arguments)

        def modify(self, *arguments):
            return self._poll.modify(*arguments)

        def poll(self, timeout=None):
            if timeout not in (None, 0, -1):
                _refused("poll with a time limit")()
            return self._poll.poll(timeout)

    def settimeout(_connection, value):
        if value is not None:
            _refused("a socket time limit")()

    with ExitStack() as stack:
        for name in ("monotonic", "monotonic_ns", "time", "time_ns", "sleep"):
            stack.enter_context(mock.patch.object(time, name, _refused("time." + name)))
        stack.enter_context(mock.patch.object(threading.Thread, "start", _refused("a raw thread")))
        stack.enter_context(mock.patch.object(subprocess.Popen, "wait", wait))
        stack.enter_context(mock.patch.object(select, "poll", Poll))
        stack.enter_context(mock.patch.object(socket.socket, "settimeout", settimeout))
        yield


def refusing_real_time(test):
    @functools.wraps(test)
    def refusing(*arguments, **keywords):
        with refuse_real_time():
            return test(*arguments, **keywords)
    return refusing

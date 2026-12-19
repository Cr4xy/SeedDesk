"""Event-driven wait via libc inotify + pidfd (no stdlib inotify, matching
`scripts/performance.py`), evaluated before waiting and on every wake; `seconds` is a stall bound,
never a behaviour assertion. Imported by both tests and fixture programs.
"""

from __future__ import annotations

import ctypes
import os
from pathlib import Path
import select
import shlex
import sys
import time
from typing import Callable, Iterable, TypeVar

# Run as a program (`await_command`) only this directory is on the path.
_SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
if os.fspath(_SCRIPTS) not in sys.path:
    sys.path.append(os.fspath(_SCRIPTS))
from process_scope import pin_process  # noqa: E402

T = TypeVar("T")

# <sys/inotify.h>
_IN_MODIFY = 0x002
_IN_ATTRIB = 0x004
_IN_CLOSE_WRITE = 0x008
_IN_MOVED_FROM = 0x040
_IN_MOVED_TO = 0x080
_IN_CREATE = 0x100
_IN_DELETE = 0x200
_IN_DELETE_SELF = 0x400
_IN_MOVE_SELF = 0x800
_IN_ONLYDIR = 0x01000000
_MASK = (_IN_MODIFY | _IN_ATTRIB | _IN_CLOSE_WRITE | _IN_MOVED_FROM | _IN_MOVED_TO | _IN_CREATE
         | _IN_DELETE | _IN_DELETE_SELF | _IN_MOVE_SELF | _IN_ONLYDIR)

_libc = ctypes.CDLL(None, use_errno=True)
_libc.inotify_init1.argtypes = [ctypes.c_int]
_libc.inotify_init1.restype = ctypes.c_int
_libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
_libc.inotify_add_watch.restype = ctypes.c_int


def _checked(result: int) -> int:
    if result < 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    return result


def _nearest_directory(path: Path) -> Path:
    """`path` itself once it is a directory, until then its nearest existing
    ancestor: a change there is how the directory itself appears."""
    path = Path(os.path.abspath(path))
    while not path.is_dir() and path != path.parent:
        path = path.parent
    return path


class DirectoryWatch:
    """Wake on entry changes in `directories` (and subtrees when `recursive`). Non-existent
    directories are watched via their nearest existing ancestor and upgraded to direct watches once
    created.
    """

    def __init__(self, directories: Iterable[Path | str], *, recursive: bool = False) -> None:
        self.directories = [Path(directory) for directory in directories]
        self.recursive = recursive
        self.descriptor = _checked(_libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC))
        self.watched: set[Path] = set()
        try:
            self.refresh()
        except BaseException:
            os.close(self.descriptor)
            raise

    def refresh(self) -> None:
        for directory in self.directories:
            nearest = _nearest_directory(directory)
            self._watch(nearest)
            if self.recursive and nearest == Path(os.path.abspath(directory)):
                for parent, children, _files in os.walk(nearest):
                    for child in children:
                        self._watch(Path(parent) / child)

    def _watch(self, directory: Path) -> None:
        if directory in self.watched:
            return
        try:
            _checked(_libc.inotify_add_watch(self.descriptor, os.fsencode(directory), _MASK))
        except (FileNotFoundError, NotADirectoryError):
            return  # Removed meanwhile; the next refresh finds what replaced it.
        self.watched.add(directory)

    def wait(self, seconds: float | None, *, readable: Iterable[int] = ()) -> bool:
        """Return whether a watched entry changed or a `readable` FD became readable within
        `seconds` (`None` = unbounded). Inotify events are drained, while `readable` FDs remain for
        the caller to read.
        """
        descriptors = [self.descriptor, *readable]
        ready = select.select(descriptors, [], [], None if seconds is None else max(0.0, seconds))[0]
        if self.descriptor in ready:
            self.drain()
        self.refresh()
        return bool(ready)

    def drain(self) -> None:
        while True:
            try:
                if not os.read(self.descriptor, 65536):
                    return
            except BlockingIOError:
                return

    def close(self) -> None:
        os.close(self.descriptor)

    def __enter__(self) -> DirectoryWatch:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def wait_until(
    condition: Callable[[], T],
    *,
    seconds: float | None,
    what: str,
    watching: Iterable[Path | str] = (),
    recursive: bool = False,
    exits: Iterable[int] = (),
    readable: Iterable[int] = (),
) -> T:
    """Evaluate `condition` now and on `watching` inotify events, `exits` pidfd exits, or `readable`
    FDs until truthy or `TimeoutError` after `seconds` (`None` = unbounded for owner-ended
    fixtures). Already-exited PIDs wake once; `condition` must drain `readable` FDs (e.g. terminals)
    so they do not re-wake immediately.
    """
    watching, exits, readable = tuple(watching), tuple(exits), tuple(readable)
    if not watching and not exits and not readable:
        raise ValueError("a wait needs a directory or a process whose change ends it")
    deadline = None if seconds is None else time.monotonic() + seconds
    handles = []
    try:
        for pid in exits:
            try:
                handles.append(pin_process(pid))
            except ProcessLookupError:
                pass  # Already gone: the condition below sees that.
        with DirectoryWatch(watching, recursive=recursive) as watch:
            poller = select.poll()
            poller.register(watch.descriptor, select.POLLIN)
            for handle in handles:
                poller.register(handle, select.POLLIN)
            for descriptor in readable:
                poller.register(descriptor, select.POLLIN)
            # wall deadline: the shared event wait; only a caller that gives `seconds` bounds it, and None waits for the event alone
            while True:
                result = condition()
                if result:
                    return result
                remaining = None if deadline is None else deadline - time.monotonic()
                if remaining is not None and remaining <= 0:
                    raise TimeoutError(f"{what} did not happen within {seconds:g} s")
                for ready, _ in poller.poll(None if remaining is None else remaining * 1000):
                    if ready == watch.descriptor:
                        watch.drain()
                    elif ready in readable:
                        pass  # The condition reads it.
                    else:
                        # An exit stays readable: it wakes this wait once.
                        poller.unregister(ready)
                watch.refresh()
    finally:
        for handle in handles:
            os.close(handle)


def await_path(path: Path | str, *, seconds: float | None, what: str | None = None) -> Path:
    path = Path(path)
    return wait_until(lambda: path if path.exists() else None, seconds=seconds,
                      what=what or f"{path} to exist", watching=(path.parent,))


def await_exit(pid: int, *, seconds: float) -> bool:
    """Wait up to `seconds` for `pid` to end; returns True for missing PIDs and exited zombies
    awaiting reap by an uncontrolled subreaper.
    """
    try:
        handle = pin_process(pid)
    except ProcessLookupError:
        return True
    try:
        return bool(select.select([handle], [], [], seconds)[0])
    finally:
        os.close(handle)


def await_command(path: str) -> str:
    """A shell command that returns once `path` exists, for a fixture job that
    waits on a file: `path` is spelled as the shell is to read it, so a
    quoted `"$MARKS/release"` names a variable the job is given."""
    return f"{shlex.quote(sys.executable)} -B {shlex.quote(os.path.abspath(__file__))} await {path}"


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "await":
        raise SystemExit("usage: directory_watch.py await PATH")
    await_path(sys.argv[2], seconds=None)

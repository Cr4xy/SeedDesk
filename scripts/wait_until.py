#!/usr/bin/env python3
"""Wait, without using a CPU, until a file appears, changes or goes, or a
process ends: for an agent with no tool that waits for that thing.

    python3 scripts/wait_until.py --exists PATH --timeout 600
    python3 scripts/wait_until.py --changes PATH --timeout 600
    python3 scripts/wait_until.py --gone PATH --timeout 600
    python3 scripts/wait_until.py --pid PID --timeout 600

It blocks on the kernel's own notice of the event (inotify on the path's
directory, a pidfd for the process), never polls and never pauses, and says
which condition ended the wait. It exits 0 once a condition holds, 1 when the
timeout came first, and 2 for a wait it refuses. A wait needs something to
wait for: a timeout alone is a pause, which never helps (`sleep_check.py`
says why). Gates and other chats have their own waits in the Mutator's park
tools; a spin such as `read -t N < /dev/zero` keeps a whole CPU busy for as
long as it waits.
"""

from __future__ import annotations

import argparse
import ctypes
import os
from pathlib import Path
import select
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

from process_scope import pin_process  # noqa: E402


class FileChanges:
    """Watch a directory with inotify for closes, atomic replacements, and lifecycle changes."""

    def __init__(self, directory):
        self.directory = Path(directory)
        self.libc = ctypes.CDLL(None, use_errno=True)
        self.libc.inotify_init1.argtypes = [ctypes.c_int]
        self.libc.inotify_init1.restype = ctypes.c_int
        self.libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
        self.libc.inotify_add_watch.restype = ctypes.c_int
        self.descriptor = self.libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
        if self.descriptor < 0:
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code))
        try:
            # Closed writes, atomic replacements and directory lifecycle changes.
            if self.libc.inotify_add_watch(self.descriptor, os.fsencode(self.directory), 0xFC8) < 0:
                code = ctypes.get_errno()
                raise OSError(code, os.strerror(code), str(self.directory))
        except BaseException:
            os.close(self.descriptor)
            raise

    def __enter__(self):
        return self

    def __exit__(self, *_):
        os.close(self.descriptor)

#: The longest one wait may last. A longer one is a park.
MAXIMUM_SECONDS = 3600


def stamp(path: Path):
    try:
        info = path.stat()
    except FileNotFoundError:
        return None
    return info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def condition(arguments, start):
    if arguments.exists is not None and arguments.exists.exists():
        return f"{arguments.exists} exists"
    if arguments.gone is not None and not arguments.gone.exists():
        return f"{arguments.gone} is gone"
    if arguments.changes is not None and stamp(arguments.changes) != start:
        return f"{arguments.changes} changed"
    return None


def readable(descriptor) -> bool:
    poll = select.poll()
    poll.register(descriptor, select.POLLIN)
    return bool(poll.poll(0))


def watched_directory(path: Path) -> Path:
    directory = path.absolute().parent
    while not directory.is_dir() and directory != directory.parent:
        directory = directory.parent
    return directory


def wait(arguments, *, clock=time.monotonic) -> tuple[bool, str]:
    paths = [path for path in (arguments.exists, arguments.changes, arguments.gone) if path is not None]
    process = None
    if arguments.pid is not None:
        try:
            process = pin_process(arguments.pid)
        except ProcessLookupError:
            return True, f"process {arguments.pid} has ended"
    start = stamp(arguments.changes) if arguments.changes is not None else None
    deadline = clock() + arguments.timeout
    watches: dict[Path, FileChanges] = {}
    try:
        while True:
            # Watch first, then look: a change between the two still wakes
            # the next wait.
            directories = {watched_directory(path) for path in paths}
            for directory in set(watches) - directories:
                os.close(watches.pop(directory).descriptor)
            for directory in directories - set(watches):
                watches[directory] = FileChanges(directory)
            met = condition(arguments, start)
            if met is not None:
                return True, met
            if process is not None and readable(process):
                return True, f"process {arguments.pid} has ended"
            remaining = deadline - clock()
            if remaining <= 0:
                return False, f"none of the conditions held within {arguments.timeout:g} s"
            poll = select.poll()
            for watch in watches.values():
                poll.register(watch.descriptor, select.POLLIN)
            if process is not None:
                poll.register(process, select.POLLIN)
            for descriptor, _ in poll.poll(max(1, int(remaining * 1000))):
                if descriptor != process:
                    try:
                        os.read(descriptor, 65536)
                    except BlockingIOError:
                        pass
    finally:
        for watch in watches.values():
            os.close(watch.descriptor)
        if process is not None:
            os.close(process)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exists", type=Path, help="wait until this path exists")
    parser.add_argument("--changes", type=Path, help="wait until this file is written, replaced, made or removed")
    parser.add_argument("--gone", type=Path, help="wait until this path no longer exists")
    parser.add_argument("--pid", type=int, help="wait until this process has ended")
    parser.add_argument("--timeout", type=float, required=True,
                        help=f"give up after this many seconds (at most {MAXIMUM_SECONDS})")
    arguments = parser.parse_args(argv)
    if all(value is None for value in (arguments.exists, arguments.changes, arguments.gone, arguments.pid)):
        print("Name what to wait for (--exists, --changes, --gone or --pid). A timeout alone is a pause; "
              "for a gate or another chat, use the Mutator's park tools.", file=sys.stderr)
        return 2
    if not 0 < arguments.timeout <= MAXIMUM_SECONDS:
        print(f"--timeout must be more than 0 and at most {MAXIMUM_SECONDS} seconds; a longer wait is a park.",
              file=sys.stderr)
        return 2
    met, reason = wait(arguments)
    print(reason)
    return 0 if met else 1


if __name__ == "__main__":
    sys.exit(main())

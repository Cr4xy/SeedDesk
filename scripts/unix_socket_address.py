"""
Works around the 107-byte `sockaddr_un.sun_path` limit (exceeded by `.git` sockets in deep dirs) by
opening the folder with `O_PATH` and addressing `/proc/self/fd/<folder>/<name>` (as systemd does);
`getsockname`/`getpeername` see the short path while the socket lives at the full path.
Kept aligned with `seeddesk_core::unix_socket` and `SocketAddress` (`sdscheduler/src/service.hpp`).
"""

from __future__ import annotations

import contextlib
import errno
import os
import socket
from typing import Iterator

#: The most bytes of path `sun_path` holds before its terminating zero.
SUN_PATH_BYTES = 107


@contextlib.contextmanager
def address(path: str | os.PathLike[str]) -> Iterator[str]:
    """The address for the socket at `path`, valid while the context lasts."""
    raw = os.fsencode(path)
    if not raw or b"\0" in raw:
        raise OSError(errno.EINVAL, "Unix socket path is empty or contains NUL", os.fsdecode(raw))
    if len(raw) <= SUN_PATH_BYTES:
        yield os.fsdecode(raw)
        return
    folder, name = os.path.split(raw)
    if not name:
        raise OSError(errno.EINVAL, "Unix socket path names no file", os.fsdecode(raw))
    descriptor = os.open(folder or b".", os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        short = b"/proc/self/fd/%d/%s" % (descriptor, name)
        if len(short) > SUN_PATH_BYTES:
            raise OSError(errno.ENAMETOOLONG, "Unix socket name is too long for a socket address",
                          os.fsdecode(raw))
        yield os.fsdecode(short)
    finally:
        os.close(descriptor)


def bind(sock: socket.socket, path: str | os.PathLike[str]) -> None:
    with address(path) as reached:
        sock.bind(reached)


def connect(sock: socket.socket, path: str | os.PathLike[str]) -> None:
    with address(path) as reached:
        sock.connect(reached)

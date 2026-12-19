"""
Maps TCP ports to owning accounts from the kernel's socket tables.
Uses only the stdlib because the fresh-install tool imports it without the VM harness configuration.
"""

from __future__ import annotations

from pathlib import Path

TCP_TABLES = (Path("/proc/net/tcp"), Path("/proc/net/tcp6"))
#: The state field of a listening socket.
LISTEN = b"0A"


def port_owners(ports, tables=TCP_TABLES, *, listening_only: bool = False,
                require_readable: bool = False) -> dict[int, set[int]]:
    """
    Returns owning UIDs per port from /proc/net/tcp* (read as bytes; optional listening_only
    filter).
    Unreadable tables are skipped unless require_readable=True and no table could be read, which
    raises OSError.
    """
    wanted = set(ports)
    owners: dict[int, set[int]] = {}
    readable = False
    for table in tables:
        try:
            lines = Path(table).read_bytes().splitlines()[1:]
        except OSError:
            continue
        readable = True
        for line in lines:
            fields = line.split()
            if len(fields) < 8 or b":" not in fields[1]:
                continue
            if listening_only and fields[3] != LISTEN:
                continue
            try:
                port = int(fields[1].rsplit(b":", 1)[1], 16)
                uid = int(fields[7])
            except ValueError:
                continue
            if port in wanted:
                owners.setdefault(port, set()).add(uid)
    if require_readable and not readable:
        raise OSError(f"none of the socket tables could be read: {', '.join(map(str, tables))}")
    return owners

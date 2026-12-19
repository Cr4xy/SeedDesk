"""Publish a file whole: a process waiting for it sees none of it or all of it.

A plain write (`Path.write_text`, `Path.write_bytes`, `open(path, "w")`)
creates the file before it fills it, so a process that polls for the name and
then reads the file can read nothing or half of it. The flake hunt
met that five times ("Anti-pattern: publishing a file another process waits
for, in place" in docs/agents/reference/TESTING.md). Every Python write in this repository goes
through here instead; `tests/vm/test_atomic_writes.py` refuses a plain write
anywhere else unless its line says `# atomic-write: exempt <reason>`.

Each write goes to a new sibling file that is then renamed over the target, so
the target changes in one step. Otherwise it behaves as the plain write did:
it follows a symbolic link to the file the link names, an existing file keeps
its permission bits (and its owner, when root writes it), and a new file gets
the mode the process's umask gives a plain write.
"""

from __future__ import annotations

import contextlib
import os
from pathlib import Path
import secrets
import stat
from typing import IO, Iterator


def _target(path: str | os.PathLike[str]) -> Path:
    target = Path(path)
    # A plain write fills the file a symbolic link names; replace that file,
    # never the link itself.
    return Path(os.path.realpath(target)) if target.is_symlink() else target


def _staged(target: Path) -> tuple[int, Path]:
    try:
        mode = os.stat(target).st_mode & 0o666
    except FileNotFoundError:
        mode = 0o666
    while True:
        staged = target.with_name(f".{target.name}.{secrets.token_hex(6)}.partial")
        try:
            # The umask shapes a new file as a plain write's; an existing
            # target also caps access to the stage before it holds any content.
            descriptor = os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, mode)
        except FileExistsError:
            continue
        return descriptor, staged


def _publish(staged: Path, target: Path) -> None:
    try:
        existing = os.stat(target)
    except FileNotFoundError:
        existing = None
    if existing is not None:
        os.chmod(staged, stat.S_IMODE(existing.st_mode))
        if os.geteuid() == 0 and (existing.st_uid, existing.st_gid) != (0, 0):
            os.chown(staged, existing.st_uid, existing.st_gid)
    os.replace(staged, target)


@contextlib.contextmanager
def replacing(path: str | os.PathLike[str], mode: str = "w", *, encoding: str | None = None,
              errors: str | None = None, newline: str | None = None) -> Iterator[IO]:
    """Stream a file's new content; it replaces the file only when the block
    ends without an error, and never exists half-written under its name."""

    if mode not in ("w", "wt", "wb", "w+", "w+b", "wb+"):
        raise ValueError(f"atomic_file.replacing writes whole files, not mode {mode!r}")
    target = _target(path)
    descriptor, staged = _staged(target)
    try:
        binary = "b" in mode
        with os.fdopen(descriptor, mode, **({} if binary else
                       {"encoding": encoding, "errors": errors, "newline": newline})) as stream:
            yield stream
        _publish(staged, target)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(staged)
        raise


def write_bytes(path: str | os.PathLike[str], data: bytes) -> int:
    """`Path.write_bytes`, published whole."""

    with replacing(path, "wb") as stream:
        return stream.write(memoryview(data))


def write_text(path: str | os.PathLike[str], data: str, encoding: str | None = None,
               errors: str | None = None, newline: str | None = None) -> int:
    """`Path.write_text`, published whole."""

    if not isinstance(data, str):
        raise TypeError(f"data must be str, not {type(data).__name__}")
    with replacing(path, "w", encoding=encoding, errors=errors, newline=newline) as stream:
        return stream.write(data)

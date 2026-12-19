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

EXEMPTION = "atomic-write: exempt"


def _target(path: str | os.PathLike[str]) -> Path:
    target = Path(path)
    # A plain write fills the file a symbolic link names; replace that file,
    # never the link itself.
    return Path(os.path.realpath(target)) if target.is_symlink() else target


def _staged(target: Path, permissions: int | None = None) -> tuple[int, Path]:
    if permissions is None:
        try:
            mode = os.stat(target).st_mode & 0o666
        except FileNotFoundError:
            mode = 0o666
    else:
        mode = permissions
    while True:
        staged = target.with_name(f".{target.name}.{secrets.token_hex(6)}.partial")
        try:
            # The umask shapes a new file as a plain write's; an existing
            # target or explicit permissions also cap access before any write.
            descriptor = os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, mode)
        except FileExistsError:
            continue
        if permissions is not None:
            try:
                os.fchmod(descriptor, permissions)
            except BaseException:
                os.close(descriptor)
                with contextlib.suppress(FileNotFoundError):
                    os.unlink(staged)
                raise
        return descriptor, staged


def _publish(staged: Path, target: Path, permissions: int | None = None) -> None:
    try:
        existing = os.stat(target)
    except FileNotFoundError:
        existing = None
    if existing is not None:
        if permissions is None:
            os.chmod(staged, stat.S_IMODE(existing.st_mode))
        if os.geteuid() == 0 and (existing.st_uid, existing.st_gid) != (0, 0):
            os.chown(staged, existing.st_uid, existing.st_gid)
    os.replace(staged, target)


def _publish_once(staged: Path, target: Path) -> None:
    """Install one complete inode without replacing a competing publisher's winner."""
    import ctypes
    library = ctypes.CDLL(None, use_errno=True)
    rename = library.renameat2
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    # AT_FDCWD and RENAME_NOREPLACE: a name that already exists is never followed
    # or replaced, including a symlink or a competing immutable publication.
    if rename(-100, os.fsencode(staged), -100, os.fsencode(target), 1) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), target)


@contextlib.contextmanager
def replacing(path: str | os.PathLike[str], mode: str = "w", *, encoding: str | None = None,
              errors: str | None = None, newline: str | None = None, replace: bool = True,
              permissions: int | None = None) -> Iterator[IO]:
    """
    Atomically replace target on clean exit (never half-written); with replace=False, existing names
    including symlinks raise FileExistsError unfollowed.
    When permissions is set, the staged file is created with that mode and explicitly fchmod'd
    before any bytes are written or published.
    """

    if mode not in ("w", "wt", "wb", "w+", "w+b", "wb+"):
        raise ValueError(f"atomic_file.replacing writes whole files, not mode {mode!r}")
    target = _target(path) if replace else Path(path)
    descriptor, staged = _staged(target, permissions=permissions)
    try:
        binary = "b" in mode
        with os.fdopen(descriptor, mode, **({} if binary else
                       {"encoding": encoding, "errors": errors, "newline": newline})) as stream:
            yield stream
        if replace:
            _publish(staged, target, permissions=permissions)
        else:
            _publish_once(staged, target)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(staged)
        raise


def write_bytes(path: str | os.PathLike[str], data: bytes, *, permissions: int | None = None) -> int:

    with replacing(path, "wb", permissions=permissions) as stream:
        return stream.write(memoryview(data))


def write_text(path: str | os.PathLike[str], data: str, encoding: str | None = None,
               errors: str | None = None, newline: str | None = None, *,
               permissions: int | None = None) -> int:

    if not isinstance(data, str):
        raise TypeError(f"data must be str, not {type(data).__name__}")
    with replacing(path, "w", encoding=encoding, errors=errors, newline=newline,
                   permissions=permissions) as stream:
        return stream.write(data)

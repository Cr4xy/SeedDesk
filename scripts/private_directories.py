"""Directories for tests whose mode reaches every level they make, whatever the caller's file mask.

`Path.mkdir(parents=True, mode=…)`, `os.makedirs(…, mode=…)`, `mkdir -p -m` and `install -d -m` give the mode only
to the last directory: every parent they make takes the file mask of whoever started the test, 0755 under a gate
job's 022 and 0775 under a shell's usual 002. A Rust test's home made so had a group-writable `.local`, which the
account runtime refuses, and a test passed in every gate job and failed in every run started from a terminal.
Test code makes such directories here (`private_directory`), in the text it sends a guest or a server
(`private_directory_command` for shell, `private_directory_program` for Python), or, in a program that runs where
`scripts/` is not installed, with a word-for-word copy of `private_directory` that scripts/parents_mode_check.py
holds to this text. Only tests and their machinery use this module; the product keeps its own directories.
"""

from __future__ import annotations

import errno
import os
from pathlib import Path


def private_directory(path: str | os.PathLike[str], mode: int = 0o700, *, exist_ok: bool = False) -> Path:
    """Make `path` and every missing parent, each missing level by `os.mkdir(level, mode)` alone, and return `path`.

    `Path.mkdir(parents=True, mode=mode)` gives `mode` only to the last directory: every parent it makes gets
    0777 masked by the caller's file mask, group-writable under a shell's 002, so a directory meant to be private
    is private only for some callers. Here each missing level gets `mode` masked by the caller's mask: the mask can
    only narrow a level, never widen it, so 0700 stays 0700 under every mask that leaves the owner's bits, and a mask
    that takes owner bits away narrows the owner as the caller asked. No mode is changed afterwards: nothing follows
    a link to change one, and a setgid bit a level inherits stays. A level that exists already is left as it is; an
    existing `path` raises FileExistsError unless `exist_ok`, and so does a file there. scripts/parents_mode_check.py
    refuses every other way of giving a mode together with its parents in test code and holds every copy of this
    function to this text.
    """
    target = Path(path)
    missing = []
    level = target
    while not os.path.lexists(level):
        missing.append(level)
        if level.parent == level:
            break
        level = level.parent
    if not missing and (not exist_ok or not target.is_dir()):
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), os.fspath(target))
    for level in reversed(missing):
        try:
            os.mkdir(level, mode)
        except FileExistsError:
            if level == target and not exist_ok:
                raise
    if not target.is_dir():
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), os.fspath(target))
    return target


#: The shell form of `private_directory`, for a command sent to a guest or a server as text:
#: `private_directory MODE DIRECTORY` makes each missing level by `mkdir -m MODE` alone (so each gets exactly MODE:
#: `mkdir -m` sets the mode whatever the shell's mask) and leaves levels that exist as they are. `private_directory_command` writes it.
SHELL_PRIVATE_DIRECTORY = (
    'private_directory() { _pd_mode=$1; _pd_path=$2; set --; '
    'while [ ! -e "$_pd_path" ] && [ ! -L "$_pd_path" ]; do set -- "$_pd_path" "$@"; '
    'case $_pd_path in */?*) _pd_path=${_pd_path%/*}; [ -n "$_pd_path" ] || _pd_path=/ ;; *) break ;; esac; done; '
    'for _pd_level do mkdir -m "$_pd_mode" -- "$_pd_level" || return; done; }')


def private_directory_command(*directories: str, mode: int = 0o700, owner: str | None = None) -> str:
    """Shell text that makes each of `directories` as `private_directory` does: each is one shell word as the
    command line will read it (quoted, or with its variables), and each missing level gets exactly `mode`
    (`mkdir -m` is not narrowed by the shell's mask). A directory that exists already keeps its mode: unlike
    `install -d -m`, nothing re-applies one. With `owner` (`user:group`) each named directory is then given to that owner, as `install -d -o`
    gave it. A caller that needs root wraps the text in `sudo sh -c`."""
    made = "; ".join(f"private_directory {mode:o} {directory}" for directory in directories)
    given = f"; chown {owner} -- {' '.join(directories)}" if owner else ""
    return f"{SHELL_PRIVATE_DIRECTORY}; {made}{given}"


def private_directory_program() -> str:
    """Python source text that defines `private_directory`, for a program sent as text: its own imports, then the
    function's source, so the program carries the one helper rather than a copy that could drift. It begins with
    `from __future__ import annotations`, so it must begin the program too: the annotations are then never
    evaluated, and the text runs on every Python 3 the guests have (3.12 is the oldest today)."""
    import inspect
    return ("from __future__ import annotations\nimport errno\nimport os\nfrom pathlib import Path\n"
            + inspect.getsource(private_directory))

"""
Publishes staged guest files across filesystems (Fedora puts /home on a separate Btrfs subvolume,
breaking cross-FS hard links).
Copies with mode/owner to a glob-ignored dot sibling and links into place without overwriting
existing files or exposing partial writes.
"""
from __future__ import annotations

from pathlib import PurePosixPath
import shlex


def _staging(destination: str) -> str:
    path = PurePosixPath(destination)
    return str(path.with_name("." + path.name + ".new"))


def publish_copy(source: str, destination: str) -> str:
    """Hard-links source copy at destination and fails if destination exists; safely replaces any
    leftover copy at the reserved staging name.
    """
    source, staged, destination = map(shlex.quote, (source, _staging(destination), destination))
    return (f"rm -f -- {staged} && cp -p -- {source} {staged} && "
            f"{{ ln -- {staged} {destination}; linked=$?; rm -f -- {staged}; test $linked -eq 0; }}")


def retire_copy(source: str, destination: str) -> str:
    """Removes destination only while it is a regular non-symlink file matching source content, plus
    any leftover staged copy from an interrupted attempt.
    """
    source, staged, destination = map(shlex.quote, (source, _staging(destination), destination))
    return (f"if test -e {destination} || test -L {destination}; then "
            f"test -f {destination} && test ! -L {destination} && "
            f'test "$(cat -- {source})" = "$(cat -- {destination})" && rm -- {destination}; fi && '
            f"rm -f -- {staged}")

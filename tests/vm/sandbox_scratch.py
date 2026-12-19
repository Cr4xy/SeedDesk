"""
Sandboxes mounting fresh /dev, /tmp, /run, or home tmpfs hide TMPDIR (/tmp/sdgr-<uid>, ~/.sdgr,
/dev/shm), causing location-dependent failures (e.g. PhysicalTargets hidden-source check).
Place scratch_bound() after fresh mounts and before sandbox masks so TMPDIR remains visible
(enforced by scripts/scratch_hidden_check.py).
"""

from __future__ import annotations

import os
import shlex
import tempfile


def scratch_bound(*, read_only: bool = False) -> tuple[str, ...]:
    spelled = os.path.abspath(tempfile.gettempdir())
    real = os.path.realpath(spelled)
    option = "--ro-bind" if read_only else "--bind"
    arguments = [option, real, real]
    if spelled != real:
        arguments += [option, real, spelled]
    return tuple(arguments)


def scratch_bound_text(*, read_only: bool = False) -> str:
    return shlex.join(scratch_bound(read_only=read_only))

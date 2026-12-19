"""Builds an unstarted Guest via its real constructor (scripts/bypassed_constructor_check.py forbids
Guest.__new__, which caused AttributeError drift), registering cleanup for its /tmp control dir and
serial log while starting no QEMU, SSH master, or QMP connection; tests replace only controlled
collaborators like qmp_session.
"""

from __future__ import annotations

from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
from typing import Callable

from vm_acceptance.guest import Guest


def idle_guest(cleanup: Callable[..., object], *, mode: str = "desktop", work: Path | None = None,
               slot: object | None = None) -> Guest:

    if work is None:
        directory = tempfile.TemporaryDirectory()
        cleanup(directory.cleanup)
        work = Path(directory.name)
    guest = Guest(SimpleNamespace(mode=mode, application=[]), work,
                  SimpleNamespace(index=0) if slot is None else slot,
                  work / "provisioned.qcow2", work / "key", "idle-guest")
    cleanup(shutil.rmtree, guest.control_directory, ignore_errors=True)
    cleanup(guest.serial.close)
    return guest

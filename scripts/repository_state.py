"""Locate repository state for read-only tools, without creating directories.

A Mutator canonical-source snapshot has no Git checkout of its own. Its
resolved path identifies the common state that owns it.
"""
from pathlib import Path
import os
import subprocess


def shared_state(root: Path) -> Path:

    try:
        common = subprocess.run(
            ["git", "-C", os.fspath(root), "rev-parse", "--path-format=absolute", "--git-common-dir"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
    except subprocess.CalledProcessError:
        copies = root.parent
        if copies.name == "commits" and copies.parent.name == "canonical-source" \
                and copies.parent.parent.name == "seeddesk":
            return copies.parent.parent
        raise
    return Path(common) / "seeddesk"


GATE_LOCK_PATH_ENV = "SEEDDESK_VALIDATION_GATE_LOCK"
SHARED_STATE_ENV = "SEEDDESK_SHARED_STATE"
GATE_SLOT_LOCK_FILE_NAME = "gate-slots.lock"


def pool_file(root: Path, declared: Path | None = None) -> Path:

    if declared is not None:
        return declared
    named = os.environ.get(GATE_LOCK_PATH_ENV)
    if named:
        return Path(named)
    shared = os.environ.get(SHARED_STATE_ENV)
    if shared:
        return Path(shared) / GATE_SLOT_LOCK_FILE_NAME
    return shared_state(root) / GATE_SLOT_LOCK_FILE_NAME

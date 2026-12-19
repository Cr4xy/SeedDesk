#!/usr/bin/env python3
"""Typed cross-process flocks and advisory acquisition context for root scripts."""

from __future__ import annotations

# fixture-dependency: root/package/power/lock_context.py
from enum import Enum
import importlib.util
import json
import os
from pathlib import Path
import stat
import sys


class LockPurpose(str, Enum):
    """Closed catalog of lock purposes used by root scripts and controllers."""

    CANONICAL_LAUNCH = "canonical_launch"
    DEPENDENCY_COMPILATION = "dependency_compilation"
    DEPENDENCY_PUBLIC_RECORD = "dependency_public_record"
    DEPENDENCY_PUBLIC_NETWORK = "dependency_public_network"
    DEPENDENCY_PUBLIC_PUBLICATION = "dependency_public_publication"
    HOST_BACKLIGHT_ACCESS = "host_backlight_access"
    HOST_DDC_ACCESS = "host_ddc_access"
    PACKAGE_UPDATE_CACHE = "package_update_cache"
    LAUNCHER_CLEANUP = "launcher_cleanup"
    LAUNCHER_LAUNCH = "launcher_launch"
    LAUNCHER_STOP = "launcher_stop"
    LAUNCHER_UNINSTALL = "launcher_uninstall"


_CORE_SPEC = importlib.util.spec_from_file_location(
    "_seeddesk_scripts_lock_context_core",
    Path(__file__).resolve().parents[1] / "package/power/lock_context.py",
)
if _CORE_SPEC is None or _CORE_SPEC.loader is None:
    raise ImportError("could not load root/package/power/lock_context.py")
_CORE = importlib.util.module_from_spec(_CORE_SPEC)
sys.modules[_CORE_SPEC.name] = _CORE
try:
    _CORE_SPEC.loader.exec_module(_CORE)
except BaseException:
    sys.modules.pop(_CORE_SPEC.name, None)
    raise

globals().update(_CORE.bind_purpose(LockPurpose))


def _read_up_to(descriptor: int, limit: int) -> bytes:
    chunks: list[bytes] = []
    read = 0
    while read < limit:
        chunk = os.read(descriptor, limit - read)
        if not chunk:
            break
        chunks.append(chunk)
        read += len(chunk)
    return b"".join(chunks)


def read_context(path: Path) -> dict[str, object] | None:
    flags = os.O_RDONLY | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    descriptor = os.open(path, flags)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode):
            raise ValueError("lock acquisition context is not a regular file")
        contents = _read_up_to(descriptor, MAXIMUM_RECORD_BYTES + 1)
    finally:
        os.close(descriptor)
    if not contents:
        return None
    if len(contents) > MAXIMUM_RECORD_BYTES:
        raise ValueError("lock acquisition context exceeds its byte limit")
    decoded = json.loads(contents)
    if not isinstance(decoded, dict):
        raise ValueError("lock acquisition context is not an object")
    validate_context(decoded)
    return decoded


def describe_context(context: dict[str, object]) -> str:
    validate_context(context)
    return (
        f"purpose={context['purpose']} mode={context['mode']} "
        f"provenance={context['provenance']} uid={context['uid']} "
        f"pid={context['pid']} "
        f"tid={context['tid']} start_ticks={context['start_ticks']} "
        f"executable_device={context['executable_device']} "
        f"executable_inode={context['executable_inode']} "
        f"acquired_unix_ms={context['acquired_unix_ms']} "
        f"nonce={context['nonce']}"
    )


def describe_lock(lock_path: Path) -> str:
    try:
        context = read_context(lock_path)
    except (OSError, ValueError, json.JSONDecodeError):
        context = None
    if context is None:
        return "published acquisition context is unavailable"
    return describe_context(context)

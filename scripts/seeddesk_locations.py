"""
Python reader for SeedDesk's data-only location defaults under src/ (also compiled by Rust and
sourced by shell entrypoints).
Read once per process without env-dependent lookup; expands guest snippet placeholders before
crossing into the guest.
"""
from __future__ import annotations

# fixture-dependency: src/locations.conf
# Location defaults configure the machinery itself, never the gated checkout.

import json
from pathlib import Path
import re
import sys


def _read_table() -> dict[str, str]:
    entries = {}
    declaration = re.compile(r"([A-Z][A-Z0-9_]*)=([A-Za-z0-9/._@-]+)")
    for number, line in enumerate((Path(__file__).resolve().parents[1] / "src/locations.conf").read_text(encoding="utf-8").splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        match = declaration.fullmatch(line)
        if match is None or match[1] in entries:
            raise ValueError(f"invalid location declaration on line {number}")
        entries[match[1]] = match[2]
    if not entries:
        raise ValueError("the location table is empty")
    return entries


_LOCATIONS = _read_table()
_PLACEHOLDER = re.compile(r"@([A-Z][A-Z0-9_]*)@")


def resolve(name: str) -> str:
    """Resolve a named default; callers retain their existing overrides."""
    return _LOCATIONS[name]


class RuntimeLocations:
    """Explicit account layout; `resolve` alone returns the unmoved defaults."""
    _MOVABLE = frozenset("PRIVATE_ROOT ARTIFACT_DIRECTORY PREVIOUS_ARTIFACT_DIRECTORY TRUSTED_CONTROLLER_PATH BROKER_PATH DESKTOP_WORKER_PATH SDSCHEDULER_PATH INITIAL_APPLICATIONS_DIRECTORY ACTIVE_APPLICATIONS_DIRECTORY GENERATION_SNAPSHOTS_DIRECTORY X_SERVER_DIRECTORY X_SERVER_PATH STATE_DIRECTORY DESKTOP_STATE_PATH PERFORMANCE_DIRECTORY APPLICATION_CRASH_DIRECTORY REPORT_DIRECTORY STAGED_DIRECTORY GENERATION_CATALOG_DIRECTORY CANONICAL_GENERATION_PATH RUNTIME_DIRECTORY APPLICATION_RUNTIME_DIRECTORY PROCESS_PRIORITY_SOCKET_PATH GENERATION_CONTROL_PATH ARTIFACT_QUARANTINE_PATH APP_REPOSITORY_HOST_INPUT_MOUNT APPLICATION_NETWORK_ACCOUNTING_PATH SESSION_PROGRAM_DIRECTORY SESSION_PROGRAM_PATH SAVED_BUILDS_DIRECTORY LOADED_BUILD_PATH SUPPRESS_READY_RECORD_PATH".split())

    def __init__(self, uid: int, home: Path | str):
        self.uid, self.home = uid, Path(home)

    @classmethod
    def for_account(cls, uid: int, nss_home: Path | str):
        import ctypes
        import os
        import stat
        home = Path(nss_home)
        if uid <= 0 or not home.is_absolute() or home == Path("/") or ".." in home.parts:
            raise ValueError("invalid account runtime identity/home")
        for ancestor in [*reversed(home.parents), home]:
            metadata = ancestor.lstat()
            if not stat.S_ISDIR(metadata.st_mode):
                raise ValueError("account home ancestry must contain only real directories")
        metadata = home.lstat()
        if metadata.st_uid != uid or metadata.st_mode & 0o300 != 0o300:
            raise ValueError("account home must be owned, writable and searchable by the account")
        libc = ctypes.CDLL(None, use_errno=True)
        libc.statfs.argtypes = [ctypes.c_char_p, ctypes.c_void_p]
        storage = ctypes.create_string_buffer(256)
        if libc.statfs(os.fsencode(home), storage) != 0:
            raise OSError(ctypes.get_errno(), "inspect the account home filesystem")
        kind = ctypes.cast(storage, ctypes.POINTER(ctypes.c_long))[0]
        if kind in {0x6969, 0xff534d42, 0xfe534d42, 0x73757245, 0x5346414f, 0x65735546}:
            raise ValueError("account home must be on a local filesystem")
        return cls(uid, home)

    @classmethod
    def for_uid(cls, uid: int):
        import pwd
        return cls.for_account(uid, pwd.getpwuid(uid).pw_dir)

    def resolve(self, name: str) -> str:
        default = Path(resolve(name))
        if name not in self._MOVABLE:
            return str(default)
        root = self.home / resolve("ACCOUNT_RUNTIME_ROOT_RELATIVE")
        if name in {"STATE_DIRECTORY", "DESKTOP_STATE_PATH", "PERFORMANCE_DIRECTORY", "APPLICATION_CRASH_DIRECTORY", "REPORT_DIRECTORY"}:
            return str(root / resolve("ACCOUNT_DATA_DIRECTORY_NAME") / default.relative_to(resolve("PRIVATE_ROOT")))
        if name in {"SESSION_PROGRAM_DIRECTORY", "SESSION_PROGRAM_PATH"}:
            path = root / resolve("ACCOUNT_SESSION_DIRECTORY_RELATIVE")
            return str(path / default.name if name == "SESSION_PROGRAM_PATH" else path)
        if default.is_relative_to(resolve("PRIVATE_ROOT")):
            return str(root / default.relative_to(resolve("PRIVATE_ROOT")))
        runtime = Path(f"/run/user/{self.uid}") / resolve("ACCOUNT_RUNTIME_NAME")
        return str(runtime / default.relative_to(resolve("RUNTIME_DIRECTORY")))


def expand(template: str) -> str:
    """Resolve @NAME@ in an embedded command before sending it to a guest."""
    return _PLACEHOLDER.sub(lambda match: resolve(match[1]), template)


if __name__ == "__main__":
    print(json.dumps(_LOCATIONS, sort_keys=True) if sys.argv[1:] == ["--json"] else resolve(sys.argv[1]))

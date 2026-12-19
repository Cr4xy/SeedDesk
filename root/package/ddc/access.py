#!/usr/bin/python3
"""Fixed connector-scoped account ACL grants; never loads a module or sends I2C.

An administrator's named account entry and ACL mask are authoritative. Grants
do not widen the mask, and removal restores only an unchanged recorded grant.
"""
from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import pwd
import re
import stat
import struct
import sys

# These are fixed package-owned primitives, not code from an account checkout.
sys.path.insert(0, "/usr/lib/seeddesk")
import atomic_file
import lock_context

CONFIG = "usr/lib/seeddesk/ddc/account.json"
STATE = "run/seeddesk-ddc-access"
ACL = "system.posix_acl_access"
UNDEFINED = 2**32 - 1
USER_OBJ, USER, GROUP_OBJ, GROUP, MASK, OTHER = 1, 2, 4, 8, 16, 32
EXTERNAL = re.compile(r"card[0-9]+-(?:DP|HDMI-A|HDMI-B|DVI-D|DVI-I|DVI-A|VGA)-[0-9]+(?:-[0-9]+)*\Z")
BUS = re.compile(r"i2c-([0-9]+)\Z")


def acl_entries(raw: bytes | None, mode: int) -> list[tuple[int, int, int]]:
    if raw is None:
        return [(USER_OBJ, (mode >> 6) & 7, UNDEFINED),
                (GROUP_OBJ, (mode >> 3) & 7, UNDEFINED), (OTHER, mode & 7, UNDEFINED)]
    if len(raw) < 28 or len(raw) > 65536 or (len(raw) - 4) % 8 or struct.unpack_from("<I", raw)[0] != 2:
        raise ValueError("unsupported ACL format")
    entries = list(struct.iter_unpack("<HHI", raw[4:]))
    for tag, permissions, identifier in entries:
        if tag not in (USER_OBJ, USER, GROUP_OBJ, GROUP, MASK, OTHER) or permissions > 7:
            raise ValueError("unsupported ACL entry")
        if (tag in (USER, GROUP)) == (identifier == UNDEFINED):
            raise ValueError("invalid ACL identity")
    if any(sum(tag == required for tag, _, _ in entries) != 1 for required in (USER_OBJ, GROUP_OBJ, OTHER)):
        raise ValueError("missing or duplicate base ACL entries")
    if sum(tag == MASK for tag, _, _ in entries) > 1 or len({(tag, identifier) for tag, _, identifier in entries}) != len(entries):
        raise ValueError("duplicate ACL entries")
    if any(tag in (USER, GROUP) for tag, _, _ in entries) and not any(tag == MASK for tag, _, _ in entries):
        raise ValueError("extended ACL has no mask")
    return entries


def grant_acl(raw: bytes | None, mode: int, uid: int) -> bytes | None:
    if type(uid) is not int or not 0 < uid < UNDEFINED:
        raise ValueError("DDC access requires a non-root account")
    entries = acl_entries(raw, mode)
    if any(tag == USER and identifier == uid for tag, _, identifier in entries):
        return None  # Never override an administrator's account-specific entry.
    mask = next((permissions for tag, permissions, _ in entries if tag == MASK), (mode >> 3) & 7)
    if mask & 6 != 6:
        return None  # Widening a mask could grant unrelated users more access.
    if not any(tag == MASK for tag, _, _ in entries):
        entries.append((MASK, mask, UNDEFINED))
    entries.append((USER, 6, uid))
    entries.sort(key=lambda entry: (entry[0], entry[2]))
    return struct.pack("<I", 2) + b"".join(struct.pack("<HHI", *entry) for entry in entries)


def restore_acl(current: bytes | None, saved: dict) -> tuple[bool, bytes | None]:
    granted = bytes.fromhex(saved["granted"])
    before = None if saved["before"] is None else bytes.fromhex(saved["before"])
    return current == granted, before


def connected_buses(root: Path) -> set[int]:
    """Read only DRM connector links; never scan or probe I2C adapters."""
    directory = root / "sys/class/drm"
    if not directory.exists():
        return set()
    devices = (root / "sys/devices").resolve(strict=True)
    counts: dict[int, int] = {}
    for index, connector in enumerate(directory.iterdir()):
        if index >= 4096:
            raise ValueError("DRM inventory exceeds discovery bound")
        if not EXTERNAL.fullmatch(connector.name):
            continue
        try:
            actual = connector.resolve(strict=True)
            if not actual.is_relative_to(devices) or (actual / "status").read_bytes() != b"connected\n":
                continue
            adapter = (actual / "ddc").resolve(strict=True)
            match = BUS.fullmatch(adapter.name)
            if not adapter.is_relative_to(devices) or match is None:
                continue
            bus = int(match[1])
            if bus >= 256 or (root / f"sys/class/i2c-dev/i2c-{bus}/device").resolve(strict=True) != adapter:
                continue
            counts[bus] = counts.get(bus, 0) + 1
        except (OSError, ValueError):
            continue
    return {bus for bus, count in counts.items() if count == 1}


def account(root: Path) -> int:
    path = root / CONFIG
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
            raise ValueError("DDC account configuration must be protected")
        raw = source.read(4097)
    if len(raw) > 4096:
        raise ValueError("DDC account configuration exceeds its bound")
    data = json.loads(raw)
    if set(data) != {"version", "user", "uid"} or type(data["version"]) is not int or data["version"] != 1:
        raise ValueError("unsupported DDC account configuration")
    uid = data["uid"]
    if type(uid) is not int or not 0 < uid < UNDEFINED or not isinstance(data["user"], str):
        raise ValueError("invalid DDC account")
    if pwd.getpwnam(data["user"]).pw_uid != uid:
        raise ValueError("DDC account identity has changed")
    return uid


def get_acl(descriptor: int) -> bytes | None:
    try:
        return os.getxattr(descriptor, ACL)
    except OSError as error:
        if error.errno == errno.ENODATA:
            return None
        raise


def save(directory: Path, record: dict) -> None:
    atomic_file.write_text(directory / "grants.json", json.dumps(record, sort_keys=True) + "\n")


def node(root: Path, bus: int) -> int:
    descriptor = os.open(root / f"dev/i2c-{bus}", os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    metadata = os.fstat(descriptor)
    if not stat.S_ISCHR(metadata.st_mode) or os.major(metadata.st_rdev) != 89 or os.minor(metadata.st_rdev) != bus:
        os.close(descriptor)
        raise ValueError("DDC node is not its declared I2C adapter")
    return descriptor


def reconcile(root: Path, mode: str) -> None:
    directory = root / STATE
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    metadata = directory.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077:
        raise ValueError("DDC grant state must be a private root-owned directory")
    lock = os.open(directory / "lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    try:
        with lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                                    purpose=lock_context.LockPurpose.HOST_DDC_ACCESS):
            lock_context.publish_exclusive_context(lock, lock_context.LockPurpose.HOST_DDC_ACCESS)
            path = directory / "grants.json"
            if path.exists():
                if path.is_symlink() or path.stat().st_size > 1024 * 1024:
                    raise ValueError("unsafe DDC grant record")
                record = json.loads(path.read_text())
                if (set(record) != {"version", "disabled", "entries"} or record["version"] != 1
                        or type(record["disabled"]) is not bool or not isinstance(record["entries"], dict)
                        or len(record["entries"]) > 256):
                    raise ValueError("unsupported DDC grant record")
            else:
                record = {"version": 1, "disabled": False, "entries": {}}
            if mode == "device" and record["disabled"]:
                return
            uid = None if mode == "remove" else account(root)
            selected = set() if mode == "remove" else connected_buses(root)
            record["disabled"] = mode == "remove"
            save(directory, record)
            # Recorded nodes also get considered after disconnection/removal.
            for bus in sorted(selected | {int(value) for value in record["entries"]}):
                if not 0 <= bus < 256:
                    raise ValueError("invalid recorded DDC adapter")
                key = str(bus)
                saved = record["entries"].get(key)
                try:
                    descriptor = node(root, bus)
                except FileNotFoundError:
                    record["entries"].pop(key, None)
                    continue
                try:
                    metadata = os.fstat(descriptor)
                    identity = [metadata.st_dev, metadata.st_ino, metadata.st_rdev]
                    current = get_acl(descriptor)
                    if saved is not None:
                        if saved["identity"] != identity:
                            record["entries"].pop(key, None)
                            saved = None
                        elif saved.get("state") != "granted" or current != bytes.fromhex(saved["granted"]):
                            # An absent account entry, including an exact
                            # restoration of the original ACL, may be an
                            # administrator's withdrawal. A pending/legacy
                            # record cannot distinguish that from a crash.
                            # Keep its provenance, and never regrant or restore
                            # permissions on this same node in either case.
                            saved["state"] = "withdrawn"
                            save(directory, record)
                            continue
                        elif bus not in selected or saved["uid"] != uid:
                            restore, before = restore_acl(current, saved)
                            if restore:
                                if before is None:
                                    os.removexattr(descriptor, ACL)
                                else:
                                    os.setxattr(descriptor, ACL, before)
                            # A changed administrator ACL is preserved wholesale.
                            record["entries"].pop(key, None)
                            current = get_acl(descriptor)
                            saved = None
                    if bus in selected and saved is None:
                        granted = grant_acl(current, metadata.st_mode, uid)
                        if granted is not None:
                            entry = {"identity": identity, "uid": uid, "state": "pending",
                                     "before": None if current is None else current.hex(), "granted": granted.hex()}
                            # Record the exact intended bytes before changing
                            # anything; a crash leaves recoverable provenance.
                            record["entries"][key] = entry
                            save(directory, record)
                            if bus not in connected_buses(root):
                                record["entries"].pop(key, None)
                                continue
                            if get_acl(descriptor) != current:
                                entry["state"] = "withdrawn"
                                save(directory, record)
                                continue
                            os.setxattr(descriptor, ACL, granted)
                            entry["state"] = "granted" if get_acl(descriptor) == granted else "withdrawn"
                            save(directory, record)
                finally:
                    os.close(descriptor)
            save(directory, record)
    finally:
        os.close(lock)


def main() -> int:
    try:
        if os.geteuid() != 0 or sys.argv[1:] not in (["configure"], ["remove"], ["device"]):
            raise ValueError("DDC access is a fixed host-package operation")
        os.umask(0o077)
        reconcile(Path("/"), sys.argv[1])
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"SeedDesk monitor access warning: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

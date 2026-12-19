#!/usr/bin/python3
"""Fixed host-package policy, run at boot and once per NVMe arrival by udev.

The desktop and controller only inspect these settings. This helper and its
configuration are installed as root-owned package files, independent of a
checkout, a desktop session, or a runtime build.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import sys

CONFIGURATION = Path("/usr/lib/seeddesk/host-kernel-settings.json")
INOTIFY_PATH = "proc/sys/fs/inotify/max_user_instances"
QOS_PATH = "sys/fs/cgroup/io.cost.qos"


def number_at(path: Path) -> int:
    with path.open() as source:
        value = source.read(65)
    if re.fullmatch(r"(?:0|[1-9][0-9]*)\n?", value) is None or len(value) > 64:
        raise ValueError(f"{path} is not a whole number")
    return int(value)


def write_setting(path: Path, value: str) -> None:
    # Never create a missing kernel interface. Each write addresses one drive.
    descriptor = os.open(path, os.O_WRONLY | os.O_CLOEXEC)
    try:
        data = value.encode("ascii")
        if os.write(descriptor, data) != len(data):
            raise OSError(f"short kernel-setting write to {path}")
    finally:
        os.close(descriptor)


def apply_inotify_floor(root: Path, floor: int) -> None:
    path = root / INOTIFY_PATH
    before = number_at(path)
    if before < floor:
        write_setting(path, f"{floor}\n")
        if number_at(path) != floor:
            raise OSError(f"{path} did not keep the inotify floor {floor}")
    print(json.dumps({"fields": {
        "event": "host_limit_raised" if before < floor else "host_limit_sufficient",
        "limit": "fs.inotify.max_user_instances", "floor": floor,
        "previous" if before < floor else "current": before,
    }}), flush=True)


def apply_nvme(root: Path, name: str, qos: str) -> None:
    if re.fullmatch(r"nvme[0-9]+(?:c[0-9]+)?n[0-9]+", name) is None:
        raise ValueError(f"{name!r} is not an NVMe namespace or multipath path")
    device = root / "sys/block" / name
    # Multipath heads have no request queue; their paths do. Partitions,
    # encrypted mappings and other drives are never configured here.
    if not (device / "mq").is_dir():
        return
    try:
        number = (device / "dev").read_text().strip()
    except FileNotFoundError:
        # Native multipath path nodes may have a queue but no addressable
        # block device. A vanished device needs no settings either.
        return
    if re.fullmatch(r"[0-9]+:[0-9]+", number) is None:
        raise ValueError(f"{name} has an unreadable device number {number!r}")
    path = root / QOS_PATH
    if qos_matches(path.read_text(), number, qos):
        return
    write_setting(path, f"{number} {qos}\n")
    if not qos_matches(path.read_text(), number, qos):
        raise OSError(f"{name} ({number}) did not keep SeedDesk's I/O cost settings")


def qos_matches(state: str, number: str, qos: str) -> bool:
    expected = dict(field.split("=", 1) for field in qos.split())
    for line in state.splitlines():
        fields = line.split()
        if fields and fields[0] == number:
            actual = dict(field.split("=", 1) for field in fields[1:] if "=" in field)
            return all(actual.get(key) == value for key, value in expected.items())
    return False


def apply_boot(root: Path, settings: dict) -> None:
    failures = []
    try:
        apply_inotify_floor(root, settings["inotify_instances_floor"])
    except (OSError, ValueError) as error:
        print(f"SeedDesk warning: the directory-watch allowance could not be raised: {error}", file=sys.stderr)
    for device in sorted((root / "sys/block").iterdir()):
        if device.name.startswith("nvme") and (device / "mq").is_dir():
            try:
                apply_nvme(root, device.name, settings["io_cost_qos"])
            except (OSError, ValueError) as error:
                failures.append(str(error))
    if failures:
        raise OSError("; ".join(failures))


def main(arguments: list[str]) -> int:
    try:
        settings = json.loads(CONFIGURATION.read_text())
        if arguments == ["boot"]:
            apply_boot(Path("/"), settings)
        elif len(arguments) == 2 and arguments[0] == "nvme":
            apply_nvme(Path("/"), arguments[1], settings["io_cost_qos"])
        else:
            raise ValueError("expected boot or nvme <namespace>")
        return 0
    except (OSError, ValueError, KeyError) as error:
        print(f"SeedDesk's host kernel settings could not be applied: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

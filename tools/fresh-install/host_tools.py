"""Discover host tools and UEFI firmware without a host package database."""

import os
from pathlib import Path
import stat

from xwayland_server import immutable_root_owner

# The same trust invariant as SeedDesk's stable system helpers: root ownership,
# no group/other writes, and trusted parents. Resolve system compatibility
# symlinks first (Arch merges /bin and /usr/sbin into /usr/bin).


def trusted_file(path: Path, *, executable: bool = False) -> Path | None:
    try:
        uid_map = Path("/proc/self/uid_map").read_text()
    except OSError:
        uid_map = None
    try:
        overflow = int(Path("/proc/sys/kernel/overflowuid").read_text().strip())
    except (OSError, ValueError):
        overflow = 65534
    try:
        resolved = path.resolve(strict=True)
        info = resolved.stat()
        if (not stat.S_ISREG(info.st_mode)
                or not immutable_root_owner(info.st_uid, overflow, uid_map)
                or info.st_mode & 0o022
                or (executable and not os.access(resolved, os.X_OK))):
            return None
        for parent in resolved.parents:
            info = parent.stat()
            if (not stat.S_ISDIR(info.st_mode)
                    or not immutable_root_owner(info.st_uid, overflow, uid_map)
                    or info.st_mode & 0o022):
                return None
        return resolved
    except (OSError, RuntimeError):
        return None


TOOL_DIRECTORIES = ("/usr/bin", "/bin", "/usr/sbin", "/usr/local/bin")
# A Mutator chat's sandbox installs an account-owned Git adapter over
# /usr/bin/git and binds the host's native Git read-only here, in a /run the
# account owns.
SANDBOX_PINNED = {"git": "/run/seeddesk-native-git"}


def read_only_mount_point(path: Path, mountinfo: str | None = None) -> bool:
    """Return whether `path` is the latest mount at its name and read-only; no account can replace a
    mount point or write through a read-only bind, so parent ownership does not matter.
    """
    try:
        mountinfo = Path("/proc/self/mountinfo").read_text() if mountinfo is None else mountinfo
    except OSError:
        return False
    options = None
    for line in mountinfo.splitlines():
        fields = line.split(" ")
        if len(fields) > 5 and fields[4] == str(path):
            options = fields[5].split(",")
    return options is not None and "ro" in options


def pinned_tool(path: Path) -> Path | None:
    try:
        uid_map = Path("/proc/self/uid_map").read_text()
        overflow = int(Path("/proc/sys/kernel/overflowuid").read_text().strip())
        info = path.stat()
    except (OSError, ValueError):
        return None
    if (stat.S_ISREG(info.st_mode) and immutable_root_owner(info.st_uid, overflow, uid_map)
            and not info.st_mode & 0o022 and os.access(path, os.X_OK) and read_only_mount_point(path)):
        return path
    return None


def find_tool(*names: str) -> str:
    for name in names:
        pinned = SANDBOX_PINNED.get(name)
        found = pinned and pinned_tool(Path(pinned))
        if found:
            return str(found)
        for directory in TOOL_DIRECTORIES:
            found = trusted_file(Path(directory) / name, executable=True)
            if found is not None:
                return str(found)
    raise RuntimeError("no trusted executable for " + " or ".join(names) + "; searched "
                       + ", ".join(str(Path(directory) / name) for name in names for directory in TOOL_DIRECTORIES)
                       + ". Resolved executables and their parent directories must be root-owned and not group/other-writable; "
                       "see docs/agents/reference/FRESH_INSTALL.md under What the host needs")


# Pair matching layouts only (never mix 2 MiB/4 MiB VARS): Ubuntu paths first, Arch
# `/usr/share/edk2/x64/OVMF_{CODE,VARS}.4m.fd`, then Fedora 44's raw
# `/usr/share/edk2/ovmf/OVMF_{CODE,VARS}.fd` (Fedora's 4M names are qcow2).
FIRMWARE_PAIRS = (
    ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
    ("/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
    ("/usr/share/edk2/ovmf/OVMF_CODE.fd", "/usr/share/edk2/ovmf/OVMF_VARS.fd"),
    ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
)


def find_firmware() -> tuple[Path, Path]:
    for code, variables in FIRMWARE_PAIRS:
        found_code, found_vars = trusted_file(Path(code)), trusted_file(Path(variables))
        if found_code is not None and found_vars is not None:
            return found_code, found_vars
    raise RuntimeError("this host lacks a trusted OVMF code/variables pair; see docs/agents/reference/FRESH_INSTALL.md under What the host needs")

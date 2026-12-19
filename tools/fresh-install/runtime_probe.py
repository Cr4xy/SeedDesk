"""Discover installed controllers for read-only probes without choosing launch mode: account queries
verify committed runtime selection/endpoint, while root commands must use the fixed documented
controller for the spawner-reported mode, never an account-controlled executable.
"""

import importlib.util
import json
import os
from pathlib import Path
import pwd
import socket
import stat
import struct
import subprocess

MAINTENANCE_CONTROLLER = "/var/lib/seeddesk/maintenance/seeddeskctl"
ROOT_MODE_QUERY = "/usr/lib/seeddesk/spawner/seeddesk-spawner --broker-launch-mode 2>/dev/null || true"


def root_controller(mode):
    if mode == "account-v1":
        return MAINTENANCE_CONTROLLER
    raise ValueError("the installed spawner reported an unknown launch mode")


def discover(checkout="/home/seedtest/SeedDesk", account="seedtest"):
    identity = pwd.getpwnam(account)
    source = Path(checkout) / "scripts/seeddesk_locations.py"
    if source.is_file():
        spec = importlib.util.spec_from_file_location("fresh_install_locations", source)
        locations = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(locations)
        try:
            layout_type = getattr(locations, "RuntimeLocations", None)
            layout = layout_type.for_uid(identity.pw_uid) if layout_type is not None else None
        except (OSError, ValueError):
            # An unusable NSS home has no account controller to probe.
            layout = None
        if layout is not None:
            candidate = Path(layout.resolve("TRUSTED_CONTROLLER_PATH"))
            try:
                metadata = candidate.lstat()
            except FileNotFoundError:
                metadata = None
            if metadata is not None:
                if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != identity.pw_uid
                        or metadata.st_mode & 0o022 or not metadata.st_mode & 0o100):
                    raise ValueError("the installed account controller is unsafe")
                return {"path": str(candidate), "account_controller": True, "uid": identity.pw_uid}
    return None


def command(controller, operation, account="seedtest", *, privileged=False):
    if operation not in ("observe-desktop", "installation-footprint", "ui-inventory"):
        raise ValueError("only read-only controller probes may use discovery")
    arguments = [controller["path"], operation]
    # A root collector must never execute the account's executable as root.
    if controller["account_controller"] and privileged:
        arguments = ["runuser", "--user", account, "--", *arguments]
    return arguments


def discovery_program():
    return Path(__file__).read_text() + "\nimport json; print(json.dumps(discover()))\n"


def event_lines(data, session_id, events):
    """Keep only this broker run's complete structured events, never old login output."""
    result = []
    for line in data.decode(errors="replace").splitlines():
        try:
            entry = json.loads(line)
        except (ValueError, TypeError):
            continue
        if not isinstance(entry, dict):
            continue
        fields = entry.get("fields")
        nested = entry.get("spans", [])
        spans = [entry.get("span"), *(nested if isinstance(nested, list) else [])]
        if (isinstance(fields, dict) and fields.get("event") in events
                and any(isinstance(span, dict) and span.get("run_id") == session_id for span in spans)):
            result.append(line)
    return result


def session_events(events, checkout="/home/seedtest/SeedDesk", account="seedtest", proc=Path("/proc")):
    """Read a regular stderr log belonging to the observed account broker (display managers may not
    send inherited stderr to the journal, and journal entries omit auth fields); refuse pipes, ttys,
    sockets, and prior brokers' logs.
    """
    controller = discover(checkout, account)
    if controller is None or not controller["account_controller"]:
        return {"events": [], "source": None, "reason": "no account controller"}
    observed = subprocess.check_output(command(controller, "observe-desktop", privileged=os.geteuid() == 0), text=True)
    session_id = json.loads(observed)["session_id"]
    source = Path(checkout) / "scripts/seeddesk_locations.py"
    spec = importlib.util.spec_from_file_location("fresh_event_locations", source)
    locations = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(locations)
    layout = locations.RuntimeLocations.for_uid(controller["uid"])
    broker = Path(layout.resolve("BROKER_PATH")).stat()
    # Forked helpers can retain the broker's image, environment and command
    # line. The kernel's socket peer identifies the actual listening broker.
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
        peer.connect(layout.resolve("GENERATION_CONTROL_PATH"))
        pid, uid, _ = struct.unpack("3i", peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    process = proc / str(pid)
    executable = (process / "exe").stat()
    environment = (process / "environ").read_bytes().split(b"\0")
    # Nondumpable processes expose root-owned proc directories even when all
    # their credentials belong to the account. Read the kernel credential row.
    credentials = [line.split()[1:] for line in (process / "status").read_text().splitlines()
                   if line.startswith("Uid:")]
    if (uid != controller["uid"] or credentials != [[str(uid)] * 4]
            or (executable.st_dev, executable.st_ino) != (broker.st_dev, broker.st_ino)
            or ("SEEDDESK_RUN_ID=" + session_id).encode() not in environment):
        raise ValueError(f"the socket's broker does not match the observed session and installed image (pid={pid}, uid={uid})")
    birth = (process / "stat").read_text().rsplit(")", 1)[1].split()[19]
    stream = process / "fd/2"
    metadata = stream.stat()
    evidence = {"pid": int(process.name), "start_ticks": birth, "session_id": session_id,
                "descriptor": 2, "target": os.readlink(stream),
                "device": metadata.st_dev, "inode": metadata.st_ino,
                "file_type": stat.S_IFMT(metadata.st_mode)}
    if not stat.S_ISREG(metadata.st_mode):
        return {"events": [], "source": evidence, "reason": "stderr is not a regular file"}
    fd = os.open(stream, os.O_RDONLY | os.O_NONBLOCK)
    try:
        metadata = os.fstat(fd)
        evidence.update(device=metadata.st_dev, inode=metadata.st_ino,
                        file_type=stat.S_IFMT(metadata.st_mode))
        if not stat.S_ISREG(metadata.st_mode):
            return {"events": [], "source": evidence, "reason": "stderr is not a regular file"}
        limit = 2 * 1024 * 1024
        offset = max(0, metadata.st_size - limit)
        data = os.pread(fd, limit, offset)
        if offset:
            data = data.partition(b"\n")[2]
        if (process / "stat").read_text().rsplit(")", 1)[1].split()[19] != birth:
            raise ValueError("broker changed while reading its log")
        return {"events": event_lines(data, session_id, events), "source": evidence, "reason": None}
    finally:
        os.close(fd)


def session_events_program(events):
    return Path(__file__).read_text() + "\nprint(json.dumps(session_events(" + repr(tuple(events)) + ")))\n"

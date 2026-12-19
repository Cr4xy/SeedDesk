"""Self-enroll a pool child through the fixed privileged service, then exec."""
from __future__ import annotations

import array
import os
from pathlib import Path
import socket
import signal
import struct
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import seeddesk_locations as locations

SOCKET = locations.resolve("PRIVILEGED_SERVICE_SOCKET_PATH")
APPLIED = 1  # privileged-service v1 outcome
OFFER = "SEEDDESK_BACKGROUND_WORK_SOCKET"
CLAIMS = (OFFER, "SEEDDESK_BACKGROUND_WORK_CPU_IDLE", "SEEDDESK_BACKGROUND_WORK_ALLOWED_CPUS")


def immutable_root_peer(uid):
    if uid == 0:
        return True
    # Match the root library: an unmapped owner cannot be impersonated inside
    # this namespace. A mapped overflow UID is an ordinary mutable account.
    try:
        overflow = int(Path("/proc/sys/kernel/overflowuid").read_text())
        mapping = Path("/proc/self/uid_map").read_text()
    except (OSError, ValueError):
        return False
    if uid != overflow:
        return False
    try:
        return not any(int(row.split()[0]) <= overflow < int(row.split()[0]) + int(row.split()[2])
                       for row in mapping.splitlines())
    except (ValueError, IndexError):
        return False


def enroll():
    descriptor = os.pidfd_open(os.getpid())
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(1)
            connection.connect(SOCKET)
            _, uid, _ = struct.unpack("3i", connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            if not immutable_root_peer(uid):
                raise ValueError("SeedDesk's privileged service is not root-owned.")
            request = struct.pack("<4sB3xiQ", b"SDV1", 2, 0, 0)
            written = connection.sendmsg([request], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                                      array.array("i", [descriptor]))])
            if written <= 0:
                raise OSError("The background enrollment request was not sent.")
            if written < len(request):
                connection.sendall(request[written:])
            reply = connection.recv(1)
            if reply != bytes([APPLIED]):
                outcomes = {2: "The service reported a missing process or resource", 3: "The caller's ownership was refused",
                            4: "The service refused background work", 5: "The request was malformed",
                            6: "The service could not complete enrollment"}
                if reply:
                    reason = outcomes.get(reply[0], "The service returned an unsupported outcome")
                    detail = f"{reason} (reply {reply[0]})."
                else:
                    detail = "The service closed without a reply."
                raise ValueError("SeedDesk could not enroll this background process. " + detail)
    finally:
        os.close(descriptor)


def prepare(enroll_process=enroll, wait=time.sleep):
    # Match the account controller: one retry after the service restart backoff.
    for attempt in range(2):
        try:
            enroll_process()
            os.environ.pop(OFFER, None)
            return
        except (OSError, ValueError) as error:
            if attempt == 0:
                wait(2.25)
            else:
                print(f"SeedDesk could not enroll background work: {error}. "
                      "Using per-process niceness only. Run sudo make run-fast to repair the fixed service.",
                      file=sys.stderr)
    for name in CLAIMS:
        os.environ.pop(name, None)
    os.environ["SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE"] = "10"
    os.setpriority(os.PRIO_PROCESS, 0, max(10, os.getpriority(os.PRIO_PROCESS, 0)))


def required_command(arguments):
    """Enroll before the child can open sockets; refusal must prevent exec."""
    return ("/usr/bin/python3", "-I", "-B", str(Path(__file__).resolve()), "--required", "--", *arguments)


def main(arguments):
    required = arguments[:1] == ["--required"]
    if required:
        arguments = arguments[1:]
    if not arguments or arguments[0] != "--" or len(arguments) < 2:
        raise ValueError("Background work requires a program after --.")
    if required:
        enroll()
        os.environ.pop(OFFER, None)
    else:
        prepare()
    for name in (signal.SIGPIPE, signal.SIGXFSZ):
        signal.signal(name, signal.SIG_DFL)
    os.execvp(arguments[1], arguments[1:])


if __name__ == "__main__":
    main(sys.argv[1:])

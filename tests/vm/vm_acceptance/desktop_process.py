from __future__ import annotations

from . import account_locations as locations

import shlex

from .core import require


DESKTOP_WORKER_PROBE = r'''
from pathlib import Path
import sys

broker = int(sys.argv[1])
artifact = Path(sys.argv[2])
children = Path(f"/proc/{broker}/task/{broker}/children").read_text().split()
workers = []
for child in children:
    try:
        relative = Path(f"/proc/{child}/exe").readlink().relative_to(artifact)
    except (OSError, ValueError):
        continue
    parts = relative.parts
    if parts == ("seeddesk-desktop",) or (
        len(parts) == 3 and parts[0] == "generation-snapshots"
        and parts[2] == "seeddesk-desktop"
    ):
        workers.append(child)
if len(workers) != 1:
    sys.exit(f"Expected one desktop worker directly owned by the broker; found {len(workers)}.")
print(workers[0])
'''


def desktop_worker_pid(guest, broker_pid: int) -> int:
    require(type(broker_pid) is int and broker_pid > 0,
            "the desktop broker has no live process",
            "wait for the disposable desktop to start", "systemctl status seeddesk")
    result = guest.ssh("sudo python3 -c " + shlex.quote(DESKTOP_WORKER_PROBE)
                       + (f" {broker_pid} {locations.resolve('ARTIFACT_DIRECTORY')}"), check=False)
    value = result.stdout.strip()
    require(result.returncode == 0 and value.isdecimal(),
            "the desktop broker does not have exactly one identifiable worker: " + result.stderr,
            "inspect the broker's installed or generation-snapshot child before reloading",
            f"cat /proc/{broker_pid}/task/{broker_pid}/children")
    return int(value)

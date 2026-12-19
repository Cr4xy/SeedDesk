"""Wait for profile-declared stock package work before measuring a baseline."""

import argparse
import errno
import fcntl
import http.client
import json
from pathlib import Path
import socket
import time


class SnapConnection(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def pending(locks, snap_socket, timeout):
    busy = []
    for path in locks:
        try:
            with Path(path).open("r+b") as stream:
                try:
                    fcntl.lockf(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except OSError as error:
                    if error.errno not in (errno.EACCES, errno.EAGAIN):
                        raise
                    busy.append("package manager holds " + path)
        except FileNotFoundError:
            pass
    if snap_socket:
        connection = SnapConnection(snap_socket, timeout)
        try:
            connection.request("GET", "/v2/changes?select=in-progress")
            response = connection.getresponse()
            document = json.loads(response.read())
            if response.status != 200 or document.get("type") != "sync" or not isinstance(document.get("result"), list):
                raise ValueError("snapd did not return its in-progress changes")
            for change in document["result"]:
                if not isinstance(change, dict) or type(change.get("ready")) is not bool:
                    raise ValueError("snapd returned an invalid change")
                if not change["ready"]:
                    busy.append("snapd change " + str(change.get("id")) + ": " + str(change.get("summary")))
        finally:
            connection.close()
    return busy


def settle(locks, snap_socket, seconds, *, probe=pending, clock=time.monotonic, wait=time.sleep):
    deadline = clock() + seconds
    while True:
        remaining = deadline - clock()
        if remaining <= 0:
            raise RuntimeError("Stock package work did not settle before the operation deadline; baseline not taken.")
        busy = probe(locks, snap_socket, remaining)
        if not busy:
            print("Stock package work has settled; the baseline can be measured.", flush=True)
            return
        print("Waiting for stock package work: " + "; ".join(busy), flush=True)
        wait(min(5, max(0, deadline - clock())))  # sleep: exempt package locks and snapd changes have no shared notification transport


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--locks", required=True)
    parser.add_argument("--snap-socket")
    parser.add_argument("--seconds", required=True, type=float)
    arguments = parser.parse_args()
    settle(json.loads(arguments.locks), arguments.snap_socket, arguments.seconds)

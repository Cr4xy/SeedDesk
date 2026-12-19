from __future__ import annotations

import json
import shlex

from .application_operations import ProcessIdentity
from .operation import Deadline, StaleObservation, operation_scope
from .owned_process import OwnedProcessSource
from .portal_source import PORTAL_PROCESS_OWNERSHIP


def process_status(guest, process, owner, *, deadline, terminate=False):
    """Reuse the reviewed pidfd/ancestry primitive, without portal phase policy."""
    if type(process) is not ProcessIdentity or type(owner) is not ProcessIdentity:
        raise TypeError("process control requires retained process births")
    request = dict(pid=process.pid, expected_start=process.start_ticks,
                   owner_pid=owner.pid, owner_start=owner.start_ticks,
                   verify_owner=True, terminate=terminate, seconds=deadline.remaining)
    with operation_scope(deadline, guest=guest):
        result = guest.ssh("python3 -c " + shlex.quote(PORTAL_PROCESS_OWNERSHIP)
                           + " " + shlex.quote(json.dumps(request)))
        value = json.loads(result.stdout)
        if type(value) is not dict or value.get("status") not in {"live", "gone", "replaced"}:
            raise RuntimeError("the process ownership helper returned no valid observation")
        return value


def read_record(guest, path, deadline):
    """Read a complete bounded regular fixture record, distinguishing absence."""
    with operation_scope(deadline, guest=guest):
        result = guest.ssh("python3 -c " + shlex.quote(READ_RECORD) + " " + shlex.quote(path))
        envelope = json.loads(result.stdout)
        if type(envelope) is not dict or type(envelope.get("present")) is not bool:
            raise ValueError("the fixture record has no explicit presence observation")
        if not envelope["present"]:
            return None
        text = envelope.get("text")
        if type(text) is not str or len(text.encode("utf-8")) > 65536:
            raise ValueError("the fixture record exceeds its bounded text contract")
        return text


READ_RECORD = r'''
import json, os, stat, sys
try:
    descriptor = os.open(sys.argv[1], os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    print(json.dumps({"present": False}))
else:
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise RuntimeError("the fixture record is not a regular file")
        value = stream.read(65537)
    if len(value) > 65536:
        raise RuntimeError("the fixture record exceeded its bound")
    print(json.dumps({"present": True, "text": value.decode("utf-8")}))
'''


class ToolkitSource:
    """GTK readiness is separate from its already acquired startup owner."""

    def __init__(self, guest, directory, allocation, reader):
        self.guest = guest
        self.directory = directory
        self.allocation = allocation
        self.reader = reader
        self.owner_path = self.path + ".owner-" + allocation
        self.release_path = self.path + ".release-" + allocation
        self.startup_path = self.path + ".startup-" + allocation + ".py"
        self.owner = OwnedProcessSource(guest, reader.terminal.instance, allocation,
                                        self.owner_path, self.release_path)
        self.last = None

    @property
    def path(self):
        return self.directory + "/" + self.reader.toolkit.value[2]

    def read(self, deadline: Deadline):
        # The held launcher owns PID/birth before importing GTK, constructing a
        # private bus or performing a settings read. Absence here is readiness
        # pending; it can never erase the independent signal/cleanup authority.
        self.reader.terminal.instance.check(self.guest)
        text = read_record(self.guest, self.path + ".json", deadline)
        if text is None:
            self.owner.status(deadline)
            return None
        value = json.loads(text)
        if not self.owner.check_record(value, deadline):
            return None
        if (type(value.get("dpi")) is not int or type(value.get("dark")) is not int
                or type(value.get("font")) is not str or type(value.get("bus")) is not str
                or type(value.get("window_visible")) is not bool
                or type(value.get("buttons")) is not list
                or not all(type(button) is str for button in value["buttons"])
                or type(value.get("changes")) is not list
                or not all(type(change) is list and len(change) == 3
                           and type(change[0]) is str and type(change[1]) is str
                           for change in value["changes"])
                or type(value.get("settings")) is not dict
                or type(value.get("decoration_layout")) is not str):
            raise ValueError("GTK state omitted an actual settings or window observation")
        self.last = value
        return value

    def finished(self, deadline):
        text = read_record(self.guest, self.path + ".finished", deadline)
        if text is None:
            return False
        value = json.loads(text)
        owner = self.owner.process_owner
        if (owner is None or not self.owner.released or self.owner.retired
                or value != dict(allocation=self.allocation,
                pid=owner.pid, start_ticks=owner.start_ticks)):
            raise StaleObservation("GTK completion does not name the retained startup producer")
        return self.owner.exited(deadline)

    def terminate(self, deadline):
        # Never wait for a GTK settings sample to learn who needs retirement.
        self.owner.terminate(deadline)

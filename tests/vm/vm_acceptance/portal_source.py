"""Private owned portal-state reader shared by outcomes and fixture control.

Every delivered state passes the same producer-birth and allocation checks.
A retained terminal record proves its published outcome, not a live process.
"""
from __future__ import annotations

from enum import Enum
import json
import shlex

from .application_operations import ApplicationInstance, ProcessIdentity
from .operation import Deadline, StaleObservation, operation_scope


class PortalCodec(Enum):
    GLOBAL_SHORTCUTS = "global-shortcuts"
    PRINTING = "printing"
    FILE_CHOOSER = "file-chooser"


_REQUEST_PREFIX = "/org/freedesktop/portal/desktop/request/"


def _file_chooser_state(value):
    """The public FileChooser client's phases; approval names its exact paths."""
    phase = value.get("phase")
    if phase not in {"starting", "picker", "approved", "cancelled", "closed", "failed"}:
        raise ValueError("the file chooser source has an unknown producer phase")
    if phase == "picker" and (type(value.get("request")) is not str
                              or not value["request"].startswith(_REQUEST_PREFIX)
                              or len(value["request"].encode()) > 512):
        raise ValueError("the file chooser source omitted its actual public request path")
    if phase == "approved":
        paths = value.get("paths")
        if (type(value.get("response")) is not int or value["response"] != 0
                or type(paths) is not list or not paths
                or any(type(path) is not str or not path.startswith("/") for path in paths)):
            raise ValueError("approved file choosing omitted its public response and exact paths")
        return True
    return phase in {"cancelled", "closed"}


def _terminal_state(codec, value):
    phase = value.get("phase")
    if codec is PortalCodec.GLOBAL_SHORTCUTS:
        return phase in {"closed", "refused", "cancelled"}
    if codec is PortalCodec.FILE_CHOOSER:
        return _file_chooser_state(value)
    if codec is not PortalCodec.PRINTING:
        raise ValueError("the portal source has no registered codec")
    if phase not in {"starting", "picker", "prepared", "submitted", "accepted", "checked", "closed", "failed"}:
        raise ValueError("the printing source has an unknown producer phase")
    if phase == "prepared" and (type(value.get("token")) is not int or value["token"] <= 0):
        raise ValueError("prepared printing omitted its actual positive consent token")
    if phase in {"picker", "submitted"} and (
            type(value.get("request")) is not str or not value["request"].startswith(_REQUEST_PREFIX)
            or len(value["request"].encode()) > 512):
        raise ValueError("the printing source omitted its actual public request path")
    if value.get("toolkit") == "GTK 3" and phase in {"picker", "submitted", "accepted"}:
        prepare, request = value.get("prepare_request"), value.get("request")
        sender = value.get("portal_sender")
        if (type(prepare) is not str or not prepare.startswith(_REQUEST_PREFIX)
                or len(prepare.encode()) > 512 or type(sender) is not str or not sender.startswith(":")):
            raise ValueError("GTK omitted its actual preparation request and portal sender")
        if phase == "picker" and request != prepare:
            raise ValueError("GTK picker names another preparation")
        if phase in {"submitted", "accepted"}:
            document, calls = value.get("document"), value.get("method_calls")
            if (type(request) is not str or not request.startswith(_REQUEST_PREFIX)
                    or request == prepare or len(request.encode()) > 512
                    or type(value.get("token")) is not int or value["token"] <= 0
                    or type(document) is not dict or type(document.get("bytes")) is not int
                    or not 0 < document["bytes"] <= 2097152
                    or type(document.get("sha256")) is not str or len(document["sha256"]) != 64
                    or any(c not in "0123456789abcdef" for c in document["sha256"])):
                raise ValueError("GTK submission omitted its actual token, request or PDF")
            if phase == "accepted" and (
                    value.get("response_request") != request or type(value.get("response")) is not int
                    or value["response"] != 0 or type(calls) is not dict
                    or set(calls) != {"PreparePrint", "Print"}
                    or any(type(v) is not int or v <= 0 for v in calls.values())
                    or len(set(calls.values())) != 2):
                raise ValueError("GTK acceptance omitted its exact method/response identities")
    if phase == "accepted":
        if type(value.get("job")) is not int or value["job"] <= 0:
            raise ValueError("accepted printing omitted its actual positive CUPS job identity")
        if value.get("toolkit") != "GTK 3" and (
                type(value.get("response")) is not int or value["response"] != 0
                or type(value.get("reuse_refused")) is not bool):
            raise ValueError("accepted printing omitted its public response and token result")
        return True
    if phase == "checked":
        if type(value.get("response")) is not int or value["response"] not in {0, 1, 2}:
            raise ValueError("checked printing omitted its actual public response")
        return True
    return phase == "closed"


class PortalSource:
    def __init__(self, guest, state_path: str, log_path: str, owner: ApplicationInstance,
                 *, codec: PortalCodec = PortalCodec.GLOBAL_SHORTCUTS, process_source=None):
        if type(codec) is not PortalCodec:
            raise TypeError("portal source requires a finite registered codec")
        if process_source is not None:
            from .owned_process import OwnedProcessSource
            if type(process_source) is not OwnedProcessSource or process_source.owner != owner:
                raise TypeError("the portal source requires its exact owned process allocation")
        if codec is PortalCodec.PRINTING and process_source is None:
            raise TypeError("printing requires its live-verified held startup allocation")
        self.process_source = process_source
        self.codec = codec
        self.guest = guest
        self.state_path = state_path
        self.log_path = log_path
        self.owner = owner
        self.process: ProcessIdentity | None = None
        self.verified_live = False
        self.last: dict | None = None
        self.retired = False

    def _check(self):
        self.owner.check(self.guest)
        if self.guest.observe_desktop().get("session_id") != self.owner.session:
            raise StaleObservation("the portal source belongs to a previous broker session")

    def read(self, deadline: Deadline) -> dict | None:
        with operation_scope(deadline, guest=self.guest):
            self._check()
            if self.retired:
                return self.last
            reply = self.guest.ssh("head -c 65537 -- " + shlex.quote(self.state_path), check=False)
            if reply.returncode != 0:
                return None
            if len(reply.stdout.encode("utf-8")) > 65536:
                raise ValueError("portal receiver exceeded its bounded state schema")
            value = json.loads(reply.stdout)
            if type(value) is not dict:
                raise ValueError("portal receiver state must be an object")
            pid, birth = value.get("pid"), value.get("start_ticks")
            if type(pid) is not int or pid <= 0 or type(birth) is not int or birth < 0:
                raise ValueError("portal state requires its producer-declared PID and process birth")
            if "parent_pid" in value and (type(value["parent_pid"]) is not int or value["parent_pid"] <= 0):
                raise ValueError("portal state has an invalid reported parent PID")
            declared = ProcessIdentity(pid, birth)
            if self.process is not None and self.process != declared:
                raise StaleObservation("the allocated portal source changed its producer birth")
            terminal = _terminal_state(self.codec, value)
            if self.codec in {PortalCodec.PRINTING, PortalCodec.FILE_CHOOSER} and value.get("phase") == "failed":
                raise RuntimeError("the owned " + self.codec.value + " portal client reported failure")
            if self.process_source is None:
                result = self._process(declared, terminate=False, deadline=deadline)
            else:
                read = (self.process_source.check_terminal_record if terminal
                        else self.process_source.check_record)
                live = read(value, deadline)
                self.verified_live = self.process_source.verified_live
                result = {"status": "live" if live else "gone"}
            if result["status"] == "live":
                self.verified_live = True
            elif not terminal:
                # The producer may have exited after this prior sample. A final
                # state publication will be observed on the next read; this
                # stale live state cannot complete an ordinary UI operation.
                return None
            if self.codec is PortalCodec.PRINTING and terminal and not self.verified_live:
                raise StaleObservation("printing completion has no previously verified live producer")
            self.process = declared
            self.last = value
            if terminal:
                self.retired = True
            return value

    def _process(self, process, *, terminate, deadline):
        owner = self.owner.process
        if owner is None:
            raise RuntimeError("the portal allocation has no canonical owning process birth")
        request = {"pid": process.pid, "owner_pid": owner.pid, "owner_start": owner.start_ticks,
                   "expected_start": process.start_ticks, "verify_owner": not self.verified_live,
                   "terminate": terminate, "seconds": deadline.remaining}
        result = self.guest.ssh("python3 -c " + shlex.quote(PORTAL_PROCESS_OWNERSHIP)
                               + " " + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(result.stdout)
        if type(value) is not dict or value.get("status") not in {"live", "gone", "replaced"}:
            raise RuntimeError("the owned process helper returned no valid result")
        return value

    def retire(self, deadline):
        self.read(deadline)
        self.retired = True

    def terminate(self, deadline):
        with operation_scope(deadline, guest=self.guest):
            self._check()
            self.read(deadline)
            if self.process is None:
                raise RuntimeError("the client has no producer-declared process birth to terminate")
            self._process(self.process, terminate=True, deadline=deadline)
            # Killing the producer is fixture control, not Session.Close. Keep
            # the prior evidence but never synthesize phase='closed'.
            self.retired = True


PORTAL_PROCESS_OWNERSHIP = r'''
import json
import os
from pathlib import Path
import select
import signal
import sys

request = json.loads(sys.argv[1])
pid = request["pid"]
expected = request["expected_start"]

def reply(status, **fields):
    print(json.dumps({"status": status, **fields}))

def sample(identity):
    fields = Path(f"/proc/{identity}/stat").read_text().rsplit(")", 1)[1].split()
    return fields[0], int(fields[1]), int(fields[19])

def changed_ancestry(detail):
    # The retained target may finish between its initial live sample and
    # ancestry verification. Only this same open pidfd can supersede a
    # temporal ancestry refusal; gone grants neither live nor signal authority.
    if poll.poll(0):
        reply("gone")
        sys.exit(0)
    raise RuntimeError(detail)

try:
    lease = os.pidfd_open(pid)
except ProcessLookupError:
    reply("gone")
    sys.exit(0)
try:
    poll = select.poll()
    poll.register(lease, select.POLLIN)
    if poll.poll(0):
        reply("gone")
        sys.exit(0)
    try:
        initial = sample(pid)
    except (FileNotFoundError, ProcessLookupError):
        reply("gone")
        sys.exit(0)
    if initial[0] in {"Z", "X", "x"} or poll.poll(0):
        reply("gone")
        sys.exit(0)
    if type(expected) is not int or expected < 0:
        raise RuntimeError("a producer-declared process birth is required")
    if initial[2] != expected:
        reply("replaced")
        sys.exit(0)
    parent = dict(parent_pid=initial[1])
    if request["verify_owner"]:
        try:
            # Registration proves the current process is inside the retained
            # canonical application birth, not merely a reused numeric parent.
            identity = pid
            chain = []
            seen = set()
            while identity not in seen and len(chain) < 256:
                seen.add(identity)
                current = sample(identity)
                if current[0] in {"Z", "X", "x"}:
                    changed_ancestry("the owning process chain is no longer live")
                chain.append((identity, current))
                if identity == request["owner_pid"]:
                    if current[2] != request["owner_start"]:
                        raise RuntimeError("the application PID belongs to another birth")
                    break
                identity = current[1]
                if identity <= 1:
                    raise RuntimeError("the portal process is outside its application launch")
            else:
                raise RuntimeError("the portal process ancestry was not bounded")
            for identity, saved in chain:
                current = sample(identity)
                if current[0] in {"Z", "X", "x"} or current[1:] != saved[1:]:
                    changed_ancestry("the portal process ancestry changed during registration")
            if poll.poll(0):
                reply("gone")
                sys.exit(0)
            if len(chain) > 1:
                # The parent as this one verified walk saw it, birth included:
                # a reader then never samples the parent in a call of its own,
                # whose order against the target's own end it cannot know (a
                # shell that only waits for the target ends right after it).
                parent = dict(parent_pid=chain[1][0], parent_start_ticks=chain[1][1][2])
        except (FileNotFoundError, ProcessLookupError):
            if poll.poll(0):
                reply("gone")
                sys.exit(0)
            raise
    if not request["terminate"]:
        reply("live", start_ticks=initial[2], **parent)
        sys.exit(0)
    try:
        signal.pidfd_send_signal(lease, signal.SIGTERM)
    except ProcessLookupError:
        reply("gone")
        sys.exit(0)
    if not poll.poll(max(1, int(request["seconds"] * 1000))):
        raise TimeoutError("the owned portal process did not exit after SIGTERM")
    reply("gone")
finally:
    os.close(lease)
'''

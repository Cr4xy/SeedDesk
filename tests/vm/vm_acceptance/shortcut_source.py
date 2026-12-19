"""
Exact publications from the allocated public GlobalShortcuts client.
The process owner proves custody; these records prove which request, command, and ordered signal
stream it consumed.
"""
from __future__ import annotations

import copy
import json
import re
import shlex

from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource
from .scheduling import DelayLane, sleep_for


_IDENTITY = ("allocation", "pid", "start_ticks", "sender", "portal_owner")
_PATHS = {"create_request": "request", "bind_request": "request", "session": "session"}


def _natural(value, *, positive=False):
    return type(value) is int and int(positive) <= value < 2 ** 64


def _nonce(value):
    return type(value) is str and re.fullmatch(r"[0-9a-f]{32}", value) is not None


def shortcut_binding(value):
    fields = (*_IDENTITY, "session", "bind_request")
    if any(name not in value for name in fields):
        raise ValueError("the shortcut client has no exact approval request")
    return tuple((name, value[name]) for name in fields)


class ShortcutHistory:
    def __init__(self, allocation):
        if not _nonce(allocation):
            raise ValueError("shortcut history requires its exact fixture allocation")
        self.allocation = allocation
        self.last = None

    def accept(self, value):
        if (type(value) is not dict or type(value.get("shortcut_schema")) is not int
                or value["shortcut_schema"] != 1 or value.get("allocation") != self.allocation
                or value.get("nonce") != self.allocation
                or not _natural(value.get("sequence"), positive=True)
                or not _natural(value.get("pid"), positive=True)
                or not _natural(value.get("start_ticks"))):
            raise ValueError("shortcut publication has an invalid allocation, birth or sequence")
        for name in ("sender", "portal_owner"):
            if type(value.get(name)) is not str or re.fullmatch(r":[0-9]+\.[0-9]+", value[name]) is None:
                raise ValueError("shortcut publication omitted a unique bus owner")
        phase = value.get("phase")
        if phase not in {"creating", "approving", "bound", "closed", "refused", "cancelled", "failed"}:
            raise ValueError("shortcut publication has an unknown phase")
        if phase == "failed" or value.get("protocol_failure") is not None:
            raise RuntimeError("the owned shortcut client refused its protocol history")
        for name, kind in _PATHS.items():
            if name in value and (type(value[name]) is not str or len(value[name].encode()) > 512
                    or not value[name].startswith(f"/org/freedesktop/portal/desktop/{kind}/")):
                raise ValueError("shortcut publication omitted its actual public object path")
        if phase != "creating":
            shortcut_binding(value)
            if (any(name not in value for name in _PATHS)
                    or type(value.get("create_response")) is not int or value["create_response"] != 0):
                raise ValueError("shortcut session has no successful creation response")
        if phase in {"bound", "closed", "refused"} and (
                type(value.get("response")) is not int or value["response"] not in {0, 1, 2}
                or phase != "refused" and value["response"] != 0):
            raise ValueError("shortcut completion omitted its exact binding response")
        events, commands = value.get("events"), value.get("commands")
        if (type(events) is not list or len(events) > 128 or type(commands) is not list
                or len(commands) > 16 or value.get("foreign") != []
                or type(value.get("event_ordinal")) is not int or value["event_ordinal"] != len(events)):
            raise ValueError("shortcut publication has missing, foreign or truncated history")
        for index, event in enumerate(events, 1):
            if (type(event) is not dict or set(event) != {"ordinal", "event", "session", "id", "timestamp"}
                    or type(event["ordinal"]) is not int or event["ordinal"] != index
                    or event["event"] != ("activated" if index % 2 else "deactivated")
                    or event["session"] != value.get("session") or event["id"] != "talk"
                    or not _natural(event["timestamp"])):
                raise ValueError("shortcut signal has a foreign owner, action or event ordinal")
        nonces = set()
        for index, command in enumerate(commands, 1):
            if (type(command) is not dict
                    or set(command) != {"ordinal", "nonce", "operation", "stage", "event_ordinal"}
                    or type(command["ordinal"]) is not int or command["ordinal"] != index
                    or not _nonce(command["nonce"]) or command["nonce"] in nonces
                    or command["operation"] not in {"configure", "close", "list"}
                    or command["stage"] not in {"issued", "completed"}
                    or not _natural(command["event_ordinal"])
                    or command["event_ordinal"] > len(events)
                    or index != len(commands) and command["stage"] != "completed"):
                raise ValueError("shortcut command history is incomplete, stale or duplicated")
            nonces.add(command["nonce"])
            if command["stage"] == "completed" and (
                    command["operation"] == "configure" and value.get("configured") is not True
                    or command["operation"] == "close" and phase != "closed"):
                raise ValueError("shortcut command acknowledgement preceded its effect")
        previous = self.last
        if previous is not None:
            if ((previous["phase"] == "bound" and phase not in {"bound", "closed"})
                    or previous["phase"] == "approving" and phase == "creating"
                    or previous["phase"] in {"closed", "refused", "cancelled"} and value != previous):
                raise StaleObservation("shortcut producer reopened an earlier session phase")
            for name in (*_IDENTITY, *_PATHS):
                if name in previous and value.get(name) != previous[name]:
                    raise StaleObservation("shortcut publication replaced its owned request or session")
            if value["sequence"] < previous["sequence"]:
                raise StaleObservation("shortcut producer sequence moved backwards")
            if value["sequence"] == previous["sequence"] and value != previous:
                raise StaleObservation("shortcut producer changed a publication without advancing its sequence")
            if events[:len(previous["events"])] != previous["events"]:
                raise StaleObservation("shortcut producer rewrote or discarded a signal")
            if len(commands) < len(previous["commands"]):
                raise StaleObservation("shortcut producer discarded a command receipt")
            for old, new in zip(previous["commands"], commands):
                if (any(old[name] != new[name] for name in ("ordinal", "nonce", "operation"))
                        or old["stage"] == "completed" and old != new
                        or new["event_ordinal"] < old["event_ordinal"]):
                    raise StaleObservation("shortcut producer rewrote a command receipt")
        self.last = copy.deepcopy(value)
        return value


class ShortcutSource:
    def __init__(self, guest, state_path, process_source):
        if type(process_source) is not OwnedProcessSource:
            raise TypeError("shortcut source requires its held process owner")
        self.guest, self.state_path, self.process_source = guest, state_path, process_source
        self.history = ShortcutHistory(process_source.allocation)
        self.retired = False

    def read(self, deadline):
        if self.retired:
            self.process_source._check(deadline)
            return self.history.last
        with operation_scope(deadline, guest=self.guest):
            publication = self.process_source.read_publication(self.state_path, deadline)
            value = publication.records[-1]
            if value is not None and "shortcut_schema" not in value and value.get("phase") == "starting":
                value = None
            if value is not None:
                value = self.history.accept(value)
            if publication.ended and (value is None or value["phase"] not in {"closed", "refused", "cancelled"}):
                raise RuntimeError("the owned shortcut process ended without its terminal publication")
            return value

    def retire(self, deadline):
        value = self.read(deadline)
        if value is None or value["phase"] != "closed":
            raise RuntimeError("shortcut retirement requires the exact closed session")
        while not self.process_source.exited(deadline):
            sleep_for(min(.02, deadline.remaining), lane=DelayLane.NAVIGATION,
                      clock=deadline.clock, deadline=deadline)
        self._retire_process(deadline)
        self.retired = True

    def terminate(self, deadline):
        # Malformed business evidence never prevents independent process cleanup.
        if self.retired:
            return
        if not self.process_source.verified_live:
            # No arbitrary PID from an unadmitted state file gains authority.
            # If startup ownership is unavailable, keep cleanup unsuccessful;
            # the outer native owner and Guest teardown still run.
            self.process_source.await_owner(deadline)
        self._retire_process(deadline)
        self.retired = True

    def _retire_process(self, deadline):
        # Reuses the exact-birth pidfd/exit helper because this client execs into one childless
        # process with no descendant scope.
        # Business epoch invalidation never revokes cleanup of a previously authenticated process
        # birth.
        from .physical_input import RETIRE

        owner = self.process_source.process_owner
        if owner is None or not self.process_source.verified_live:
            raise RuntimeError("shortcut cleanup has no authenticated process birth")
        request = {"pid": owner.pid, "start_ticks": owner.start_ticks,
                   "seconds": deadline.remaining}
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh("python3 -c " + shlex.quote(RETIRE) + " "
                + shlex.quote(json.dumps(request)), check=False)
        value = json.loads(result.stdout) if len(result.stdout.encode()) <= 1024 else None
        if (type(result.returncode) is not int or result.returncode != 0 or type(value) is not dict
                or set(value) != {"retired"} or value["retired"] is not True):
            raise RuntimeError("the exact shortcut producer was not reaped")

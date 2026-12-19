"""Fault-build-only checkpoint used solely by `window-control-cancellation` (regular checks run on
the production build); only the fault host can claim the private allocation after baseline capture,
and Inspect/file reads supply no input.
"""
from __future__ import annotations

from . import account_locations as locations

import json
import shlex
import uuid

from fake_mcp import window_control_busy

from .causal_wait import await_condition
from .operation import operation_scope


ROOT = "/home/seedtest/.local/state/seeddesk-window-checkpoints"


def positive_integer(value):
    return type(value) is int and value > 0


def exact_identity(value, expected):
    """JSON numeric aliases must not authenticate a different schema."""
    return (type(value) is dict and value.keys() == expected.keys()
            and all(type(value[key]) is type(wanted) and value[key] == wanted
                    for key, wanted in expected.items()))


class ObservationCheckpoint:
    """Register with the fixture before arming; retirement can always cancel it."""

    def __init__(self, guest, state, info, processes):
        if (state.get("phase") != "active" or type(state.get("session")) is not str
                or len(state["session"]) != 32 or not positive_integer(state.get("epoch"))
                or any(character not in "0123456789abcdef" for character in state["session"])
                or not positive_integer(info.get("window"))
                or not positive_integer(info["geometry"].get("epoch"))
                or state["epoch"] != info["geometry"]["epoch"]
                or not any(window["window"] == info["window"]
                           and window["geometry"] == info["geometry"] for window in state["windows"])):
            raise RuntimeError("checkpoint requires the exact active window grant")
        self.guest = guest
        self.identity = {"schema": 1, "nonce": uuid.uuid4().hex, "session": state["session"],
                         "epoch": state["epoch"], "window": info["window"]}
        self.path = f"{ROOT}/{self.identity['nonce']}"
        self.processes = {(process.pid, process.start_ticks) for process in processes}
        self.armed = False
        self.admitted = False
        self.released = False
        self.retired = False

    @property
    def request(self):
        return {name: self.identity[name] for name in ("nonce", "session")}

    def _write(self, name, value):
        encoded = shlex.quote(json.dumps(value, sort_keys=True))
        path = shlex.quote(f"{self.path}/{name}")
        self.guest.ssh(f"printf '%s\\n' {encoded} > {path}.tmp && mv {path}.tmp {path}")

    def _observe_file(self, name, *, contents):
        script = """import json,os,stat,sys
try:
    descriptor = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    result = {"present": False}
else:
    with os.fdopen(descriptor, "rb") as source:
        metadata = os.fstat(source.fileno())
        assert stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid()
        result = {"present": True}
        if sys.argv[2] == "contents":
            data = source.read(4097)
            assert len(data) <= 4096
            result["value"] = json.loads(data)
print(json.dumps(result))
"""
        # Only the remote open's FileNotFoundError is absence. A failed SSH,
        # permission error, invalid type or malformed record remains failure.
        result = self.guest.ssh("python3 -c " + shlex.quote(script) + " "
            + shlex.quote(self.path + "/" + name) + " " + ("contents" if contents else "presence"))
        value = json.loads(result.stdout)
        if type(value) is not dict or type(value.get("present")) is not bool:
            raise RuntimeError("malformed checkpoint file observation")
        wanted = {"present", "value"} if contents and value["present"] else {"present"}
        if value.keys() != wanted or (contents and value["present"] and type(value["value"]) is not dict):
            raise RuntimeError("malformed checkpoint file observation")
        return value

    def _read(self, name):
        value = self._observe_file(name, contents=True)
        return value["value"] if value["present"] else None

    def _claimed(self):
        return self._observe_file("claimed", contents=False)["present"]

    def arm(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            # Record responsibility before any remote mutation: an uncertain
            # SSH reply still leaves an allocation for independent cleanup.
            self.armed = True
            self.guest.ssh(f"mkdir -p {ROOT} && mkdir -m 700 {self.path}")
            self._write("arm.json", self.identity)

    def inspect(self, *, deadline):
        # Use the installed controller's host layout and peer verifier. This
        # independent read changes neither the window grant nor input state.
        session = shlex.quote(self.identity["session"])
        with operation_scope(deadline, guest=self.guest):
            raw = self.guest.ssh(f"/opt/seeddesk/seeddeskctl inspect-window-session {session}")
        value = json.loads(raw.stdout)
        if (type(value) is not dict or type(value.get("version")) is not int
                or value["version"] != 7 or value.get("status") != "window_session"):
            raise RuntimeError("checkpoint could not inspect its original broker session")
        return value["reply"]["state"]

    def interrupt(self, peek_reply, physical_press, *, deadline):
        """Only an admitted baseline may make the one press."""
        with operation_scope(deadline, guest=self.guest) as bound:
            def arrival():
                receipt = self._read("admitted.json")
                if receipt is not None:
                    if self.admitted or not exact_identity(receipt.get("identity"), self.identity):
                        raise RuntimeError("foreign or repeated checkpoint admission")
                    birth = receipt.get("process", {})
                    if (not positive_integer(birth.get("pid"))
                            or not positive_integer(birth.get("start_ticks"))
                            or (birth["pid"], birth["start_ticks"]) not in self.processes):
                        raise RuntimeError("checkpoint admission is outside the owned host tree")
                    if self._read("terminal.json") is not None or peek_reply() is not None:
                        raise RuntimeError("the admitted window checkpoint has already ended")
                    return "admitted"
                reply = peek_reply()
                if reply is not None:
                    if window_control_busy(reply):
                        return "busy"
                    raise RuntimeError("the window sequence ended before checkpoint admission")
                return None

            stage = await_condition(arrival, lambda stage: stage is not None,
                boundary="the exact observation baseline admission", seconds=bound.remaining, interval=0.1)
            if stage == "busy":
                return
            self.admitted = True
            physical_press()

            def paused():
                state = self.inspect(deadline=bound)
                if state.get("session") != self.identity["session"]:
                    raise RuntimeError("physical handback changed checkpoint session")
                if (not positive_integer(state.get("epoch"))
                        or state["epoch"] not in (self.identity["epoch"], self.identity["epoch"] + 1)):
                    raise RuntimeError("physical handback crossed another grant incarnation")
                return state

            state = await_condition(paused, lambda state: state.get("phase") == "paused",
                boundary="the original grant consumes the physical handback", seconds=bound.remaining,
                interval=0.1)
            if (state["epoch"] != self.identity["epoch"] + 1
                    or state.get("held_keys") != [] or state.get("held_buttons") != []
                    or not any(positive_integer(window.get("window"))
                               and window["window"] == self.identity["window"] for window in state["windows"])):
                raise RuntimeError("the admitted grant did not release the original window's input")
            self._write("release.json", {"identity": self.identity, "action": "release"})
            self.released = True

    def retire(self, *, deadline):
        if self.retired or not self.armed:
            return
        with operation_scope(deadline, guest=self.guest) as bound:
            if not self.released:
                self._write("release.json", {"identity": self.identity, "action": "cancel"})
            # Remove `arm.json` before awaiting `terminal.json`: the host claims before reading
            # `arm.json`, so unlinking it blocks any later claimant (even one holding the directory
            # inode) from entering the hold.
            self.guest.ssh(f"rm -f -- {shlex.quote(self.path + '/arm.json')}")
            if self._claimed():
                terminal = await_condition(lambda: self._read("terminal.json"), lambda value: value is not None,
                    boundary="the held observation retires", seconds=bound.remaining, interval=0.1)
                if (not exact_identity(terminal.get("identity"), self.identity)
                        or terminal.get("outcome") not in ("released", "cancelled", "failed")):
                    raise RuntimeError("checkpoint terminal receipt belongs to another allocation")
            self.guest.ssh(f"rm -rf -- {shlex.quote(self.path)}")
            self.retired = True

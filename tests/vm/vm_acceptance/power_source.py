"""Host-side reader and parsers for `power_service_fixture.py` (`state.json` descriptor log and
full-replace `control.json`). Every operation uses an inherited host-dilated deadline, never a
literal wait span.
"""
from __future__ import annotations

import json
import shlex
from dataclasses import dataclass

from .operation import StaleObservation


BUS_SOURCE = r'''
import subprocess
import sys

root, allocation = sys.argv[1:]
with open(root + '/bus.log', 'ab', buffering=0) as log:
    # The oracle is root and the broker's inhibitors now come from seedtest.
    # A root-owned session bus admits only root; this private system-bus fixture
    # must admit both existing roles, without changing any scenario assertion.
    config = f"""<busconfig>
      <type>system</type>
      <listen>unix:path={root}/bus</listen>
      <auth>EXTERNAL</auth>
      <policy context="default">
        <allow user="root"/>
        <allow user="seedtest"/>
        <allow own="*"/>
        <allow send_destination="*"/>
        <allow receive_sender="*"/>
      </policy>
    </busconfig>"""
    # One new allocation, closed before the daemon reads it; no shared writer.
    with open(root + '/bus.conf', 'x') as config_file:
        config_file.write(config)
    bus = subprocess.Popen(['/usr/bin/dbus-daemon', '--config-file=' + root + '/bus.conf',
                            '--nofork', '--print-address=1',
                            '--address=unix:path=' + root + '/bus'],
                           stdout=subprocess.PIPE, stderr=log, text=True)
    address = bus.stdout.readline(4097).strip()
    if len(address) > 4096 or address.split(',guid=', 1)[0] != 'unix:path=' + root + '/bus':
        raise RuntimeError('the private power bus did not publish its owned address')
    publish({'ready': 'bus', 'allocation': allocation})
    bus.wait()
    raise RuntimeError('the private power bus ended before fixture retirement')
'''


ORACLE_SOURCE = r'''
from contextlib import redirect_stderr
from pathlib import Path
import runpy
import sys

root, allocation = sys.argv[1:]
with open(root + '/service.log', 'a', buffering=1) as log, redirect_stderr(log):
    oracle = runpy.run_path(root + '/service.py')
    fixture = oracle['Fixture'](Path(root), allocation)
    publish({'ready': 'oracle', 'allocation': allocation})
    oracle['GLib'].MainLoop().run()
raise RuntimeError('the private power oracle ended before fixture retirement')
'''


@dataclass(frozen=True)
class PowerSnapshot:
    command: int
    preparing: bool
    held: tuple[dict, ...]
    events: tuple[dict, ...]

    def sleep_delay(self) -> int | None:
        held = [entry["serial"] for entry in self.held
                if entry["what"] == "sleep" and entry["mode"] == "delay"]
        if len(held) > 1:
            raise RuntimeError("the broker holds more than one sleep-delay descriptor")
        return held[0] if held else None


def parse_snapshot(text: str, allocation: str) -> PowerSnapshot:
    state = json.loads(text)
    if type(state) is not dict or state.get("allocation") != allocation:
        raise StaleObservation("the power oracle snapshot belongs to another allocation")
    if (type(state.get("command")) is not int or state["command"] < 0
            or type(state.get("preparing")) is not bool
            or type(state.get("held")) is not list or type(state.get("events")) is not list):
        raise RuntimeError("the power oracle snapshot is malformed")
    held = state["held"]
    if any(type(entry) is not dict or type(entry.get("serial")) is not int
           or entry["serial"] <= 0 or type(entry.get("what")) is not str
           or type(entry.get("mode")) is not str for entry in held):
        raise RuntimeError("the power oracle descriptor identity is malformed")
    if len({entry["serial"] for entry in held}) != len(held):
        raise RuntimeError("the power oracle repeated a descriptor identity")
    if any(type(event) is not dict for event in state["events"]):
        raise RuntimeError("the power oracle event record is malformed")
    return PowerSnapshot(state["command"], state["preparing"], tuple(held), tuple(state["events"]))


def has_event(events, name: str, **fields) -> bool:
    return any(event.get("event") == name and all(type(event.get(key)) is type(value)
               and event.get(key) == value for key, value in fields.items())
               for event in events)


def power_boundaries(journal_tail: str, *, pid: int) -> list[dict]:
    """Typed boundary epochs from this broker, including an unsecured result."""
    found = []
    for line in journal_tail.splitlines():
        brace = line.find("{")
        if brace < 0:
            continue
        try:
            record = json.loads(line[brace:])
        except ValueError:
            continue
        if not isinstance(record, dict):
            continue
        fields = record.get("fields", record)
        parents = record.get("spans", [])
        spans = [record.get("span"), *(parents if type(parents) is list else [])]
        if (isinstance(fields, dict) and fields.get("event") == "power_sleep_boundary"
                and any(type(span) is dict and type(span.get("pid")) is int
                        and span["pid"] == pid for span in spans)
                and type(fields.get("epoch")) is int and fields["epoch"] > 0):
            found.append(fields)
    return found


class PowerService:
    """One-owner reader/driver of the private oracle: single-shot calls under the caller's deadline,
    with no physical input or literal sleeps.
    """

    def __init__(self, guest, session):
        self._guest = guest
        self._root = session.root
        self._allocation = session.allocation
        self._command = 0

    def control(self, deadline, /, **values) -> int:
        deadline.check("driving the power oracle")
        self._command += 1
        body = json.dumps({**values, "allocation": self._allocation, "ordinal": self._command})
        temporary, target = (shlex.quote(self._root + name) for name in ("/control.new", "/control.json"))
        self._guest.ssh(f"printf %s {shlex.quote(body)} > {temporary} && mv {temporary} {target}")  # atomic-write: exempt the sibling control.new is renamed over control.json by this mv
        return self._command

    def snapshot(self, deadline) -> PowerSnapshot:
        deadline.check("reading the power oracle state")
        snapshot = parse_snapshot(
            self._guest.ssh(f"cat {shlex.quote(self._root + '/state.json')}").stdout,
            self._allocation)
        if snapshot.command > self._command:
            raise StaleObservation("the power oracle acknowledged an unowned command")
        return snapshot

    def collect_diagnostics(self, deadline) -> tuple[str, str]:
        deadline.check("collecting power oracle diagnostics")
        state = self._guest.ssh("cat " + shlex.quote(self._root + "/state.json"), check=False).stdout
        log = self._guest.ssh("tail -c 32768 " + shlex.quote(self._root + "/service.log"), check=False).stdout
        return state, log

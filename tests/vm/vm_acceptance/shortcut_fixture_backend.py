"""
Private guest shortcut fixture backend owned by the runner.
UI launch and terminal submission always use the shared completed-operation executor with no legacy
raw-key or command fallback.
"""
from __future__ import annotations

from dataclasses import dataclass, replace
from enum import Enum
import json
from pathlib import PurePosixPath
import re
import shlex
from typing import Protocol
import uuid

from .application_operations import ApplicationInstance
from .core import require
from .fixture_backend import (
    await_value, capture_failure_notes, capture_ui_inventory_summary, raise_cleanup_failures
)
from .guest_publication import publish_copy, retire_copy
from .operation import Deadline, StaleObservation, operation_scope, suspend_operation
from .owned_process import OwnedProcessSource, launch_source
from .scheduling import DelayLane
from .shortcut_source import shortcut_binding
from .shortcut_fixtures import (EntryName, PortalRequest, ShortcutArtifact,
                               ShortcutClient, ShortcutEntry, ShortcutState, SettingsView,
                               shortcut_control_id)
from .ui_outcomes import (AllOf, ControlLabel, ControlPresent, ReceiverRef,
                          WindowRef, WindowState)
from .visual import settle_frame
import atomic_file

# How much of each owned client's published state and log a failure retains.
FAILURE_EVIDENCE_BYTES = 4096


class ShortcutBridge(Protocol):
    """Private reusable execution/observation adapter, never a scenario facet."""

    def new_terminal(self, *, deadline: Deadline) -> WindowRef: ...
    def submit_terminal(self, terminal: WindowRef, command: str, marker: str,
                        *, deadline: Deadline) -> None: ...
    def menu_entry(self, label: str, application: str, require_window: bool,
                   *, deadline: Deadline) -> ApplicationInstance: ...
    def register_portal(self, allocation_nonce: str, state_path: str, log_path: str,
                        owner: ApplicationInstance, *, process_source: OwnedProcessSource) -> ReceiverRef: ...
    def read_portal(self, receiver: ReceiverRef) -> dict: ...
    def native_launch(self, application: str, *, deadline: Deadline): ...
    def require_native(self, instance: ApplicationInstance, *, deadline: Deadline) -> None: ...
    def require_native_retired(self) -> None: ...
    def retire_portal(self, receiver: ReceiverRef) -> None: ...
    def terminate_portal(self, receiver: ReceiverRef, *, deadline: Deadline) -> None: ...


@dataclass(frozen=True)
class _PortalFiles:
    allocation: str
    state: str
    log: str
    launched: str
    script: str


class _ClientControl(Enum):
    OWNED = "owned"
    RETIRED = "retired"


@dataclass(frozen=True)
class _OwnedClient:
    public: ShortcutClient
    owner: ApplicationInstance
    files: _PortalFiles
    process: OwnedProcessSource
    control: _ClientControl = _ClientControl.OWNED
    pending_command: dict | None = None


@dataclass(frozen=True)
class _OwnedEntry:
    public: ShortcutEntry
    paths: tuple[str, ...]
    files: _PortalFiles
    entry_source: str | None = None


class GuestShortcutFixtures:
    """Runner-only owner of allocated files, source registrations and clients."""

    def __init__(self, guest, bridge: ShortcutBridge, observations):
        self._guest = guest
        self._bridge = bridge
        self._observations = observations
        uid = guest.ssh("id -u seedtest").stdout.strip()
        if not uid.isdecimal() or int(uid) <= 0:
            raise RuntimeError("the shortcut fixture has no ordinary desktop account")
        self._uid = uid
        self._clients: dict[ReceiverRef, _OwnedClient] = {}
        self._entries: dict[str, _OwnedEntry] = {}
        self._scripts: set[str] = set()
        self._inputs = []
        self._probes = []
        self._restore_vt = False

    def _files(self):
        allocation = uuid.uuid4().hex
        state = f"/run/user/{self._uid}/seeddesk-portal-vm-{allocation}.json"
        return _PortalFiles(allocation, state, state + ".log", state + ".launched",
                            f"/home/seedtest/seeddesk-portal-client-{allocation}.sh")

    @staticmethod
    def _arguments(request):
        if type(request) is not PortalRequest:
            raise TypeError("a portal fixture requires its typed request")
        arguments = ["global-shortcuts"]
        if request.trigger is not None:
            arguments.extend(("--trigger", request.trigger))
        return " ".join(shlex.quote(part) for part in arguments)

    def _write_script(self, files, request, *, retained_parent=False):
        invocation = (f"python3 {shlex.quote(files.script + '.startup.py')} "
                      f">{shlex.quote(files.log)} 2>&1")  # atomic-write: exempt captured child output, read only as a diagnostic
        # A direct desktop entry's canonical process stays as the child's
        # parent and reaper. A terminal launch instead execs in its submitted
        # background child, preserving the original interactive shell parent.
        body = invocation + ' &\nwait "$!"\n' if retained_parent else "exec " + invocation + "\n"
        contents = ("#!/bin/sh\nset -eu\n"
                    f"touch {shlex.quote(files.launched)}\n"
                    + body)
        self._arguments(request)
        self._scripts.add(files.script)
        self._guest.ssh(f"test ! -e {shlex.quote(files.script)} && "
                        f"printf %s {shlex.quote(contents)} > {shlex.quote(files.script)} && "  # atomic-write: exempt run only by a launch after this ssh returned
                        f"chown seedtest:seedtest {shlex.quote(files.script)} && "
                        f"chmod 700 {shlex.quote(files.script)}")

    def _startup(self, files, request, deadline):
        command = ('exec /opt/seeddesk/portal-client --address "$DBUS_SESSION_BUS_ADDRESS" '
                   f"--state {shlex.quote(files.state)} {self._arguments(request)} "
                   f"--allocation {files.allocation}")
        path = files.script + ".startup.py"
        contents = launch_source(("/bin/sh", "-c", command), files.allocation,
            files.state + ".owner", files.state + ".release", seconds=deadline.remaining)
        self._scripts.add(path)
        self._guest.ssh(f"test ! -e {shlex.quote(path)} && printf %s {shlex.quote(contents)} > "  # atomic-write: exempt run only by the launch script after this ssh returned
                        f"{shlex.quote(path)} && chown seedtest:seedtest {shlex.quote(path)} && "
                        f"chmod 700 {shlex.quote(path)}")

    def _register(self, files, owner, *, application_id, application_label, terminal):
        process = OwnedProcessSource(self._guest, owner, files.allocation,
                                      files.state + ".owner", files.state + ".release")
        receiver = self._bridge.register_portal(files.allocation, files.state, files.log, owner,
                                                 process_source=process)
        public = ShortcutClient(receiver, application_id, application_label, terminal)
        if receiver in self._clients:
            raise RuntimeError("a shortcut source registration was reused")
        self._clients[receiver] = _OwnedClient(public, owner, files, process)
        return public

    def launch_terminal(self, request, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            terminal = self._bridge.new_terminal(deadline=deadline)
            return self.start_in_terminal(terminal, request, deadline=deadline)

    def start_in_terminal(self, terminal, request, *, deadline):
        if type(terminal) is not WindowRef:
            raise TypeError("portal startup requires an owned terminal")
        with operation_scope(deadline, guest=self._guest):
            terminal.instance.check(self._guest)
            self._bridge.require_native(terminal.instance, deadline=deadline)
            if terminal.instance.application != "seedterm":
                raise ValueError("this fixture only submits its portal script through SeedTerm")
            files = self._files()
            self._write_script(files, request)
            self._startup(files, request, deadline)
            client = self._register(files, terminal.instance, application_id="seedterm",
                                    application_label="SeedTerm (seedterm)", terminal=terminal)
            # The bridge verifies the actual nonce-bearing terminal receiver;
            # typing a command or observing a host marker alone is insufficient.
            self._bridge.submit_terminal(terminal, f"sh {shlex.quote(files.script)} &", files.launched,
                                          deadline=deadline)
            self._owned(client).process.release(deadline)
            return client

    def _owned(self, client):
        if type(client) is not ShortcutClient:
            raise TypeError("the fixture requires an owned shortcut client")
        client.receiver.token.check()
        record = self._clients.get(client.receiver)
        if record is None or record.public != client:
            raise StaleObservation("the shortcut client was not allocated by this fixture")
        record.owner.check(self._guest)
        return record

    def resolve_client(self, client):
        """Private physical-experiment bridge; not forwarded by the public facade."""
        record = self._active(client)
        if self._bridge.read_portal(client.receiver).get("phase") != "bound":
            raise RuntimeError("physical shortcut input requires the live owned bound session")
        return {"state": record.files.state, "log": record.files.log,
                "read": lambda: self._raw_state(client),
                "binding": shortcut_binding(self._raw_state(client)), "inputs": self._inputs,
                "probes": self._probes, "arm_vt_restore": self._arm_vt_restore,
                "vt_restored": self._vt_restored, "broker_session": record.owner.session}

    def _arm_vt_restore(self):
        if self._guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() != "tty9":
            raise RuntimeError("shortcut VT experiment did not begin on its original console")
        self._restore_vt = True

    def _vt_restored(self):
        if self._guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() != "tty9":
            raise RuntimeError("shortcut VT experiment did not restore its original console")
        self._restore_vt = False

    def _active(self, client):
        record = self._owned(client)
        if record.control is not _ClientControl.OWNED:
            raise RuntimeError("the shortcut client's control lifetime was retired")
        return record

    def _retired(self, record):
        if self._clients.get(record.public.receiver) is not record:
            raise RuntimeError("the shortcut control ownership changed during retirement")
        self._clients[record.public.receiver] = replace(record, control=_ClientControl.RETIRED)

    def _raw_state(self, client):
        self._owned(client)
        state = self._bridge.read_portal(client.receiver)
        if not isinstance(state, dict):
            raise RuntimeError("the owned portal source did not publish an object")
        return state

    def state(self, client):
        state = self._raw_state(client)
        phase = state.get("phase")
        if not isinstance(phase, str):
            raise RuntimeError("the owned portal source has no observed phase")
        shortcuts = state.get("shortcuts")
        if shortcuts is not None:
            if (not isinstance(shortcuts, list) or any(not isinstance(item, list) or len(item) != 2
                    or any(not isinstance(part, str) for part in item) for item in shortcuts)):
                raise RuntimeError("the portal source has malformed bindings")
            shortcuts = tuple(tuple(item) for item in shortcuts)
        events = state.get("events")
        if events is not None:
            if (not isinstance(events, list) or any(not isinstance(event, dict)
                    or event.get("event") not in {"activated", "deactivated"} for event in events)):
                raise RuntimeError("the portal source has malformed transitions")
            events = tuple(event["event"] for event in events)

        def flag(name):
            value = state.get(name)
            if value is not None and type(value) is not bool:
                raise RuntimeError(f"the portal source has a malformed {name} flag")
            return value

        def pid(name):
            value = state.get(name)
            if value is not None and (type(value) is not int or value <= 0):
                raise RuntimeError(f"the portal source has a malformed {name}")
            return value

        foreign = state.get("foreign")
        if foreign is not None and not isinstance(foreign, list):
            raise RuntimeError("the portal source has malformed foreign deliveries")
        return ShortcutState(phase, shortcuts, events, None if foreign is None else bool(foreign),
                             flag("isolated"), flag("configured"), flag("changed"), pid("pid"), pid("parent_pid"),
                             shortcut_binding(state) if phase != "creating" else None,
                             state.get("sequence"), state.get("event_ordinal"))

    def _command(self, client, command):
        record = self._active(client)
        if record.pending_command is not None:
            raise RuntimeError("the shortcut command outcome is still unknown; it cannot be replayed")
        path = str(PurePosixPath(record.files.state).with_suffix(".control"))
        # The interface has no user-controlled command vocabulary or path.
        if command not in {"configure", "close", "list"}:
            raise ValueError("unsupported shortcut fixture command")
        state = self._raw_state(client)
        if state.get("phase") != "bound":
            raise RuntimeError("shortcut commands require the exact bound session")
        value = dict(shortcut_binding(state), schema=1, ordinal=len(state["commands"]) + 1,
                     nonce=uuid.uuid4().hex, operation=command)
        self._clients[client.receiver] = replace(record, pending_command=value)
        self._guest.ssh("python3 -c " + shlex.quote(PUBLISH_COMMAND) + " "
                        + shlex.quote(path) + " " + shlex.quote(json.dumps(value)))
        return {name: value[name] for name in ("ordinal", "nonce", "operation")}

    def _acknowledged(self, client, command, *, deadline, **fields):
        expected = {**command, "stage": "completed"}
        # The full receipt is validated by ShortcutSource. Its event cursor may
        # advance while the public API runs; require exact command identity here.
        def sample():
            value = self._raw_state(client)
            commands = value.get("commands", [])
            if len(commands) >= command["ordinal"]:
                receipt = commands[command["ordinal"] - 1]
                if all(receipt.get(name) == wanted for name, wanted in expected.items()):
                    if not all(value.get(name) == wanted for name, wanted in fields.items()):
                        raise RuntimeError("shortcut acknowledgement omitted its required result")
                    record = self._active(client)
                    self._clients[client.receiver] = replace(record, pending_command=None)
                    return value
            if value.get("phase") == "closed":
                raise RuntimeError("shortcut session closed without completing the exact command")
            return None
        return await_value(
            deadline, "waiting for the exact shortcut command receipt", sample,
            interval=0.02, lane=DelayLane.NAVIGATION, check_after=False,
            cap_interval=True, clock=deadline.clock,
        )

    def configure(self, client, view, *, deadline):
        if type(view) is not SettingsView:
            raise TypeError("shortcut settings require the expected binding presentation")
        with operation_scope(deadline, guest=self._guest):
            self._active(client)
            before = self._raw_state(client)
            if before.get("phase") != "bound" or before.get("configured") is not False:
                raise RuntimeError("ConfigureShortcuts needs an observed unconfigured client, not absent or prior completion")
            acquisition = self._bridge.native_launch("settings", deadline=deadline)
            acquisition.dispatching()
            command = self._command(client, "configure")
            self._acknowledged(client, command, deadline=deadline, configured=True)
            # Settings opened at an application's request gets the keyboard only
            # if its window arrives within FOREGROUND_LAUNCH_MICROS (foreground.rs).
            settings = WindowRef(self._bridge.give_keyboard(
                WindowRef(acquisition.await_instance(deadline=deadline)), deadline))
            row = (f"{client.application_label}: Push to talk — {view.trigger} — "
                   f"{'Enabled' if view.enabled else 'Disabled'} — Application registered")
            if len(row) > 96:
                row = row[:95] + "…"
            # The application asked for its own shortcuts, so Settings
            # shows its line chosen, with the chosen line's buttons under it.
            status = self._observations.resolve_control(replace(
                settings.instance.selector("button", row),
                control_id=shortcut_control_id(client.permission_application, "talk", "row")),
                deadline=deadline)
            change = self._observations.resolve_control(replace(
                settings.instance.selector("button", "Change…"),
                control_id=shortcut_control_id(client.permission_application, "talk", "change")),
                deadline=deadline)
            self._observations.wait(AllOf((WindowState(settings, mapped=True, focused=True),
                ControlLabel(status, row), ControlPresent(change))), deadline=deadline)
            return settings

    def close(self, client, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._active(client)
            if self._raw_state(client).get("phase") != "bound":
                raise RuntimeError("Session.Close requires the live owned bound session")
            command = self._command(client, "close")
            self._acknowledged(client, command, deadline=deadline, phase="closed")
            self._bridge.retire_portal(client.receiver)
            self._retired(self._active(client))

    def assert_terminal_owner(self, terminal, expected_parent, *, deadline):
        if type(expected_parent) is not int or expected_parent <= 0:
            raise RuntimeError("the shortcut client did not report its terminal parent")
        allocation = uuid.uuid4().hex
        marker = f"/run/user/{self._uid}/shortcut-typing-survived-{allocation}"
        with operation_scope(deadline, guest=self._guest):
            self._bridge.submit_terminal(terminal, f"printf %s $$ > {shlex.quote(marker)}", marker,  # atomic-write: exempt read after submit_terminal saw the command complete
                                          deadline=deadline)
            value = self._guest.ssh(f"cat {shlex.quote(marker)}").stdout.strip()
            require(value == str(expected_parent), "shortcut activation changed the focused application",
                    "deliver portal events without changing focus", f"cat {marker}")

    def prepare_entries(self):
        owned = []
        # Partial allocations remain owned by the runner's finite retire budget.
        for name in EntryName:
            allocation = uuid.uuid4().hex
            public = ShortcutEntry(name, allocation)
            path = f"/usr/share/applications/org.seeddesk.Shortcut{name.value}.desktop"
            # An unexpected preexisting fixture is not ours to overwrite.
            self._guest.ssh(f"test ! -e {shlex.quote(path)}")
            files = self._files()
            self._write_script(files, PortalRequest(trigger="CTRL+F10"), retained_parent=True)
            self._guest.observe_json_state(files.state)
            self._entries[allocation] = _OwnedEntry(public, (path, files.script), files)
            owned.append(public)
            self._publish_entry(public, ("/bin/sh", files.script))
        return tuple(owned)

    def _publish_entry(self, entry, argv):
        record = self._entries[entry.allocation]
        if record.public != entry or record.entry_source is not None:
            raise RuntimeError("the desktop entry was already published or replaced")
        if (type(argv) is not tuple or not argv
                or any(type(value) is not str or re.fullmatch(r"[-A-Za-z0-9_./]+", value) is None
                       for value in argv)):
            raise ValueError("the finite desktop fixture requires literal safe Exec arguments")
        contents = ("[Desktop Entry]\nType=Application\n"
                    f"Name=Shortcut {entry.name.value}\nExec={' '.join(argv)}\n"
                    "Terminal=false\nCategories=Utility;\n")
        source = f"/home/seedtest/shortcut-entry-{entry.allocation}.desktop"
        self._scripts.add(source)
        self._guest.ssh(f"test ! -e {shlex.quote(source)} && "
                        f"printf %s {shlex.quote(contents)} > {shlex.quote(source)} && "  # atomic-write: exempt published by the copy after this ssh returned
                        f"chmod 444 {shlex.quote(source)}")
        # Retain the complete source before publication: the copy may succeed
        # even if its reply is lost, and a collision must never be erased.
        self._entries[entry.allocation] = replace(record, entry_source=source)
        self._guest.ssh("sudo sh -c " + shlex.quote(publish_copy(source, record.paths[0])))

    def launch_entry(self, entry, *, deadline):
        record = self._entries.get(entry.allocation) if type(entry) is ShortcutEntry else None
        if record is None or record.public != entry:
            raise ValueError("the shortcut menu entry is not an owned allocation")
        with operation_scope(deadline, guest=self._guest):
            self._startup(record.files, PortalRequest(trigger="CTRL+F10"), deadline)
            owner = self._bridge.menu_entry(f"Shortcut {entry.name.value}",
                "desktop-entry", False, deadline=deadline)
            self._bridge.require_native(owner, deadline=deadline)
            client = self._register(record.files, owner, application_id=f"org.seeddesk.Shortcut{entry.name.value}",
                application_label=f"Shortcut {entry.name.value} (org.seeddesk.Shortcut{entry.name.value})", terminal=None)
            self._owned(client).process.release(deadline)
            return client

    def remove_entries(self, entries):
        records = []
        for entry in entries:
            record = self._entries.get(entry.allocation) if type(entry) is ShortcutEntry else None
            if record is None or record.public != entry:
                raise ValueError("cleanup requires the exact allocated shortcut entry")
            records.append(record)
        for record in records:
            if record.entry_source is not None:
                self._guest.ssh("sudo sh -c " + shlex.quote(retire_copy(record.entry_source, record.paths[0])))
            if len(record.paths) > 1:
                self._guest.ssh("rm -f -- " + " ".join(shlex.quote(path) for path in record.paths[1:]))
        for record in records:
            del self._entries[record.public.allocation]

    def capture(self, artifact):
        if type(artifact) is not ShortcutArtifact:
            raise TypeError("the fixture accepts only its declared screenshots")
        self._guest.hmp(f"screendump {self._guest.work / artifact.value}")

    def capture_failure(self, failure, *, deadline):
        """Called by the runner before retirement, without reviving expiry."""
        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(failure, (
                ("frame", lambda: settle_frame(self._guest, "shortcut-failure-before-cleanup",
                    lambda _: True, deadline_seconds=deadline.remaining)),
                ("clients", self._capture_clients),
                ("ui", lambda: self._capture_inventory(deadline)),
            ), format_note=lambda name, error: f"Shortcut failure {name} was unavailable: {error}")

    def _capture_inventory(self, deadline):
        # Which control holds the keyboard when a typed line went nowhere:
        # every provider's focused flags, with the shell's search field first.
        capture_ui_inventory_summary(
            self._guest, "shortcut-failure-ui.json", deadline,
            node_fields=("role", "label", "interaction"),
        )

    def _capture_clients(self):
        # Capture bounded launched, state, and log files per client for failure triage.
        # All three absent means the terminal shell never ran the line; a failed client leaves its
        # log.
        evidence = []
        for record in self._clients.values():
            files = record.files
            row = {"allocation": files.allocation, "control": record.control.value}
            for name, path in (("launched", files.launched), ("state", files.state), ("log", files.log)):
                present = self._guest.ssh(f"test -e {shlex.quote(path)}", check=False).returncode == 0
                row[name] = {"present": present}
                if present and name != "launched":
                    text = self._guest.ssh(f"tail -c {FAILURE_EVIDENCE_BYTES} -- {shlex.quote(path)}",
                                           check=False).stdout
                    row[name]["tail"] = text[-FAILURE_EVIDENCE_BYTES:]
            evidence.append(row)
        atomic_file.write_text(self._guest.work / "shortcut-failure-clients.json", json.dumps(evidence), encoding="utf-8")

    def retire_dependents(self, *, deadline: Deadline):
        """Retire owned portal children before the runner retires native parents."""
        failures = []
        with suspend_operation(), operation_scope(deadline, guest=self._guest):
            owners = [*reversed(self._probes), *reversed(self._inputs)]
            remaining = len(owners) + len(self._clients) + 1
            for owner in owners:
                try:
                    owner.retire(deadline=deadline.cap(deadline.remaining / remaining, dilate=False))
                except BaseException as error:
                    failures.append(error)
                remaining -= 1
            if self._restore_vt:
                try:
                    with operation_scope(deadline.cap(deadline.remaining / remaining, dilate=False), guest=self._guest):
                        self._guest.ssh("sudo chvt 9")
                        self._vt_restored()
                except BaseException as error:
                    failures.append(error)
            remaining -= 1
            for client in tuple(self._clients.values()):
                if client.control is not _ClientControl.OWNED:
                    remaining -= 1
                    continue
                try:
                    self._bridge.terminate_portal(client.public.receiver,
                        deadline=deadline.cap(deadline.remaining / remaining, dilate=False))
                    self._retired(client)
                except BaseException as error:
                    failures.append(error)
                remaining -= 1
        raise_cleanup_failures(failures, note_prefix="another shortcut fixture cleanup failed: ")

    def restore_resources(self, *, deadline: Deadline):
        """Remove owned scripts only after their native launch owners ended."""
        self._bridge.require_native_retired()
        if any(record.control is not _ClientControl.RETIRED for record in self._clients.values()):
            raise RuntimeError("shortcut files remain owned by a child without completed retirement")
        failures = []
        with suspend_operation(), operation_scope(deadline, guest=self._guest):
            try:
                self.remove_entries(tuple(record.public for record in self._entries.values()))
            except BaseException as error:
                failures.append(error)
            paths = self._scripts
            if paths:
                try:
                    self._guest.ssh("rm -f -- " + " ".join(shlex.quote(path) for path in sorted(paths)))
                except BaseException as error:
                    failures.append(error)
        raise_cleanup_failures(failures, note_prefix="another shortcut fixture cleanup failed: ")


PUBLISH_COMMAND = r'''
import os, sys
path, value = sys.argv[1:]
temporary = path + ".pending"
descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o600)
try:
    with os.fdopen(descriptor, "w") as stream:
        stream.write(value)
    os.link(temporary, path)
finally:
    os.unlink(temporary)
'''

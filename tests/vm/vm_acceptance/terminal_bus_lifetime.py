"""The focused desktop's private-bus lifetime probe: a detached descendant of the
focused terminal keeps calling the session bus after the terminal is gone.
"""

from __future__ import annotations

import contextlib
import re
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .guest_bus import registered_connection_program
from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .core import require
from .journal import wait_for_guest_path, wait_for_journal
from .visual_constants import ACTION_OUTCOME_TIMEOUT, SEEDTERM_APPLICATION_ID
from .terminal import submit_terminal_command, type_terminal_command
from host_pressure import dilated


BUS_LIFETIME_PROBE = "/home/seedtest/seeddesk-bus-lifetime-probe"
# Detached probe opens its own Hello connection (registered_connection) and calls the session bus
# with GLib.MAXINT (no timeout; -1 uses GDBus's 25s default) so slow guest replies do not look like
# an ended bus.
BUS_LIFETIME_PROBE_PROGRAM = "#!/usr/bin/python3\n" + registered_connection_program() + r'''
import os
from pathlib import Path
import time
from gi.repository import Gio, GLib
state = Path(__file__).resolve().parent
staged = state / 'pid.next'
staged.write_text(str(os.getpid()), encoding='ascii')
staged.replace(state / 'pid')
bus, _ = registered_connection(os.environ['DBUS_SESSION_BUS_ADDRESS'], GLib.MAXINT)
calls = 0
while True:
    try:
        bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames',
                      None, None, Gio.DBusCallFlags.NONE, GLib.MAXINT, None)
    except GLib.Error:
        (state / 'bus-ended').touch()
        break
    calls += 1
    staged = state / 'calls.next'
    staged.write_text(str(calls), encoding='ascii')
    staged.replace(state / 'calls')
    time.sleep(0.1)
'''


def bus_lifetime_probe_calls(guest: Guest) -> int:
    value = guest.ssh(
        f"cat {BUS_LIFETIME_PROBE}/calls", check=False
    ).stdout.strip()
    return int(value) if value.isdigit() else 0


def start_bus_lifetime_probe_from_the_focused_terminal(guest: Guest) -> tuple[str, int]:
    """Detach from the terminal's process tree and group while keeping the inherited D-Bus address,
    matching an xdg-open browser whose active private-bus use must keep the bus alive without
    ancestry.
    """
    state = BUS_LIFETIME_PROBE
    script = f"{state}/probe.sh"
    guest.ssh(
        f"rm -rf {state}; mkdir -m 0700 {state}; "
        f"cat > {script} <<'SCRIPT'\n"  # atomic-write: exempt run by a line typed only after this ssh returned
        f"{BUS_LIFETIME_PROBE_PROGRAM}"
        "SCRIPT\n"
        f"chmod 0700 {script}"
    )
    # Submit via staged source rather than typing the long command: at 6 fps a loaded guest repeats
    # keys before release (e.g. "seeddeskkk-bus-lifetime-probe"), and the pid file proves startup.
    submit_terminal_command(
        guest,
        f"nohup /usr/bin/setsid -f /usr/bin/python3 {script} "
        f"> {state}/output 2>&1 < /dev/null",  # atomic-write: exempt captured child output, read only as a diagnostic
        f"{state}/pid",
        seconds=dilated(ACTION_OUTCOME_TIMEOUT),
    )
    ready = wait_for_guest_path(
        guest, f"{state}/calls", present=True, seconds=ACTION_OUTCOME_TIMEOUT)
    # A miss may have spent what was left of the operation; the probe's pid and
    # calls are then its evidence, read outside it.
    with contextlib.nullcontext() if ready else suspend_operation():
        pid = guest.ssh(f"cat {state}/pid", check=False).stdout.strip()
        calls = bus_lifetime_probe_calls(guest)
    require(
        ready
        and pid.isdigit()
        and calls > 0
        and guest.ssh(f"test -e /proc/{pid}", check=False).returncode == 0,
        f"the detached private-bus probe never became ready (pid={pid!r}, calls={calls})",
        "start the probe from the focused terminal after its shell is ready",
        f"cat {state}/output; ps -ef --forest; journalctl -t seeddesk -o cat",
    )
    return pid, calls


def verify_a_descendant_keeps_the_focused_terminals_bus(
    guest: Guest, journal: str, *, shell_pid: str | None = None
) -> str:
    exited_pattern = (
        rf'"event":"application_process_exited"[^\n]*'
        rf'"application_id":"{SEEDTERM_APPLICATION_ID}"'
    )
    failed_pattern = (
        rf'"event":"application_process_failed"[^\n]*'
        rf'"application_id":"{SEEDTERM_APPLICATION_ID}"'
    )
    unmapped_pattern = (
        rf'"event":"application_unmapped"[^\n]*'
        rf'"application_id":"{SEEDTERM_APPLICATION_ID}"'
    )
    exited_before = len(re.findall(exited_pattern, journal))
    failed_before = len(re.findall(failed_pattern, journal))
    unmapped_before = len(re.findall(unmapped_pattern, journal))
    probe_pid, calls_before = start_bus_lifetime_probe_from_the_focused_terminal(guest)

    type_terminal_command(guest, "exit")
    calls_after = calls_before
    shell_gone = shell_pid is None
    with bounded_wait(MarginKind.PROCESS_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the terminal's shell ending")) as wait:
        while not wait.expired:
            journal = guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat"
            ).stdout
            calls_after = bus_lifetime_probe_calls(guest)
            shell_gone = shell_pid is None or guest.ssh(
                f"test ! -e /proc/{shell_pid}", check=False
            ).returncode == 0
            if (
                shell_gone
                and len(re.findall(unmapped_pattern, journal)) > unmapped_before
                and calls_after >= calls_before + 5
            ):
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        shell_gone
        and len(re.findall(unmapped_pattern, journal)) > unmapped_before
        and calls_after >= calls_before + 5
        and len(re.findall(exited_pattern, journal)) == exited_before
        and len(re.findall(failed_pattern, journal)) == failed_before
        and guest.ssh(f"test -e /proc/{probe_pid}", check=False).returncode == 0
        and guest.ssh(
            f"test ! -e {BUS_LIFETIME_PROBE}/bus-ended", check=False
        ).returncode
        == 0,
        "a detached program lost its private session bus when the terminal that opened it exited",
        "keep the launch's bus while an independently launched process carries its inherited address",
        f"cat {BUS_LIFETIME_PROBE}/output; ps -ef --forest; journalctl -t seeddesk -o cat",
    )

    guest.ssh(f"kill {probe_pid}")
    journal, _ = wait_for_journal(
        guest,
        journal,
        lambda log: len(re.findall(exited_pattern, log)) > exited_before,
        20,
    )
    require(
        len(re.findall(exited_pattern, journal)) > exited_before
        and len(re.findall(failed_pattern, journal)) == failed_before,
        "the terminal launch did not end normally after its last inherited bus client exited",
        "retire the private bus after only its own activated service group remains",
        f"cat {BUS_LIFETIME_PROBE}/output; ps -ef --forest; journalctl -t seeddesk -o cat",
    )
    guest.ssh(f"rm -rf {BUS_LIFETIME_PROBE}", check=False)
    return journal

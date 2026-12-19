"""Raw `Guest` session helpers for the fixture owner (also reused by the unmigrated shutdown case
via `_terminate_fixture_session`). All bounded waits sleep via `scheduling.sleep_for` for host
dilation and seeded jitter.
"""
from __future__ import annotations

import json
import re
import shlex

from .configuration import (
    GUEST_X_SERVER,
    HOST_DESKTOP_SERVICE,
    HOST_DESKTOP_TTY,
    HOST_DESKTOP_VT,
    HOST_SESSION_RECORD,
)
from .core import require
from .application_operations import ProcessIdentity
from .causal_trace import progress_sample
from .native_processes import native_process_status
from .operation import current_deadline, event_seconds
from .launch import generation_application_arguments
from .margins import MarginKind, bounded_wait
from .provisioning import host_desktop_session_probe
from .scheduling import DelayLane, sleep_for
from .visual_constants import ACTION_OUTCOME_TIMEOUT


def _fixture_session_id(guest, tty: str, session_type: str) -> str:
    vt = tty.removeprefix("tty")
    command = (
        "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
        'if test "$(loginctl show-session "$id" --property=User --value)" = 1000 && '
        'test "$(loginctl show-session "$id" --property=Seat --value)" = seat0 && '
        f'test "$(loginctl show-session "$id" --property=TTY --value)" = {tty} && '
        f'test "$(loginctl show-session "$id" --property=VTNr --value)" = {vt} && '
        'test "$(loginctl show-session "$id" --property=Remote --value)" = no && '
        f'test "$(loginctl show-session "$id" --property=Type --value)" = {session_type} && '
        'test "$(loginctl show-session "$id" --property=Class --value)" = user; then '
        'printf "%s\\n" "$id"; fi; done'
    )
    sessions = guest.ssh(command).stdout.splitlines()
    require(
        len(sessions) == 1
        and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", sessions[0]) is not None,
        f"the disposable {tty} fixture has no single exact logind session: {sessions!r}",
        "identify exactly one fixture-owned session before terminating it",
        f"loginctl list-sessions; loginctl show-session {sessions[0] if sessions else '<id>'}",
    )
    return sessions[0]


# Logind may retain an exact closing record after systemd has retired its scope.
# Read the existing manager objects and original cgroups; never equate that
# record's collection with process retirement.
_FIXTURE_SESSION_SNAPSHOT = r'''
import json, subprocess, sys, time
from pathlib import Path
request = json.loads(sys.argv[1])
end = time.monotonic() + request['seconds']
def run(arguments, check=True):
    remaining = end - time.monotonic()
    if remaining <= 0:
        raise TimeoutError('fixture session observation expired')
    return subprocess.run(arguments, check=check, text=True, capture_output=True, timeout=remaining)
def session():
    result = run(['loginctl', 'show-session', request['session'], '--no-pager'], check=False)
    if result.returncode:
        listed = run(['loginctl', 'list-sessions', '--no-legend', '--no-pager'])
        if request['session'] in [line.split()[0] for line in listed.stdout.splitlines() if line.split()]:
            result.check_returncode()
        return None
    values = dict(line.split('=', 1) for line in result.stdout.splitlines() if '=' in line)
    fields = ('Id', 'User', 'Seat', 'TTY', 'VTNr', 'Remote', 'Type', 'Class',
              'Leader', 'Scope', 'TimestampMonotonic', 'State')
    return {key: values[key] for key in fields}
def unit(name, creator):
    fields = ['Id', 'LoadState', 'ActiveState', 'SubState', 'InvocationID', 'ControlGroup']
    if creator:
        fields += ['MainPID', 'ControlPID']
    result = run(['systemctl', 'show', name, '--property=' + ','.join(fields)], check=False)
    values = dict(line.split('=', 1) for line in result.stdout.splitlines() if '=' in line)
    if result.returncode and values.get('LoadState') != 'not-found':
        result.check_returncode()
    values = {key: values[key] for key in fields}
    if values['Id'] != name or values['LoadState'] not in ('loaded', 'not-found'):
        raise RuntimeError('fixture unit identity is unavailable')
    return values
before = session()
scope = request.get('scope') or before['Scope']
units = [unit(request['service'], True), unit(scope, False)]
boot = Path('/proc/sys/kernel/random/boot_id').read_text().strip()
birth = None
if not request.get('scope'):
    birth = int(Path('/proc/' + before['Leader'] + '/stat').read_text().rsplit(')', 1)[1].split()[19])
groups = set(request['groups']) | {value['ControlGroup'] for value in units if value['ControlGroup']}
populated = {}
for group in groups:
    if not group.startswith('/') or '..' in group.split('/'):
        raise RuntimeError('fixture cgroup identity is malformed')
    path = Path('/sys/fs/cgroup' + group)
    try:
        fields = dict(line.split() for line in (path / 'cgroup.events').read_text().splitlines())
        if fields.get('populated') not in ('0', '1'):
            raise RuntimeError('fixture cgroup has no populated observation')
        populated[group] = fields['populated'] == '1'
    except FileNotFoundError:
        if path.exists():
            raise
        populated[group] = False
coherent = before == session() and units == [unit(request['service'], True), unit(scope, False)]
print(json.dumps(dict(boot=boot, session=before, units=units, birth=birth,
                     populated=populated, coherent=coherent)))
'''


def _fixture_session_snapshot(guest, service, session_id, *, deadline, retained=None):
    request = {"service": service, "session": session_id, "seconds": deadline.remaining,
               "groups": list(retained["populated"]) if retained else []}
    if retained:
        request["scope"] = retained["session"]["Scope"]
    deadline.check("observing fixture session retirement")
    result = guest.ssh("python3 -c " + shlex.quote(_FIXTURE_SESSION_SNAPSHOT) + " "
                       + shlex.quote(json.dumps(request)))
    return json.loads(result.stdout)


def _fixture_session_closure(guest, retained, sample, *, deadline):
    original, current = retained["session"], sample["session"]
    if sample["boot"] != retained["boot"] or current is not None and any(
        current[key] != value for key, value in original.items() if key != "State"
    ):
        raise RuntimeError("the disposable session identity changed during teardown")
    for before, after in zip(retained["units"], sample["units"]):
        if (after["Id"] != before["Id"]
                or after["InvocationID"] not in ("", before["InvocationID"])
                or after["ControlGroup"] not in ("", before["ControlGroup"])):
            raise RuntimeError("the disposable fixture unit changed during teardown")
    leader = ProcessIdentity(int(original["Leader"]), retained["birth"])
    status, = native_process_status(guest, (leader,), deadline=deadline, require_reaped=True)
    if status.state == "error":
        raise RuntimeError("the disposable session leader could not be observed: " + status.reason)
    creator, scope = sample["units"]
    return {
        "coherent": sample["coherent"] is True,
        "session_closing_or_absent": current is None or current["State"] == "closing",
        "creator_terminal": creator["ActiveState"] in {"inactive", "failed"}
                            and creator["SubState"] in {"dead", "failed"}
                            and creator["MainPID"] == "0" and creator["ControlPID"] == "0",
        "scope_terminal": scope["ActiveState"] in {"inactive", "failed"}
                          and scope["SubState"] in {"dead", "failed"},
        "leader_reaped": status.state in {"gone", "replaced"},
        "original_groups_empty": all(sample["populated"].get(group) is False
                                     for group in retained["populated"]),
    }


def _terminate_fixture_session(guest, service: str, session_id: str) -> None:
    """Stop exactly one fixture; collection of its logind record may follow later."""
    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("fixture session teardown requires its existing operation deadline")
    retained = _fixture_session_snapshot(guest, service, session_id, deadline=deadline)
    original = retained["session"]
    if (not retained["coherent"] or original is None or original["Id"] != session_id
            or int(original["Leader"]) <= 1 or retained["birth"] <= 0
            or not retained["populated"]
            or any(not unit["ControlGroup"] or not re.fullmatch(r"[0-9a-f]{32}", unit["InvocationID"])
                   for unit in retained["units"])):
        raise RuntimeError("the disposable session has no coherent original owner")
    last = {}
    def retired():
        nonlocal last
        sample = _fixture_session_snapshot(guest, service, session_id, deadline=deadline, retained=retained)
        last = _fixture_session_closure(guest, retained, sample, deadline=deadline)
        progress_sample("fixture_session_retirement", lambda: last)
        return all(last.values())

    guest.ssh(
        f"sudo systemctl stop {service}; "
        f"if loginctl show-session {session_id} >/dev/null 2>&1; then "
        f"sudo loginctl terminate-session {session_id}; fi"
    )
    # Preserve the existing grace and exact-session escalation. A closing
    # record alone cannot satisfy either wait: its creator, leader and original
    # scope must all have positively retired.
    with bounded_wait(MarginKind.SESSION_STATE, 2) as wait:
        while not wait.expired:
            if retired():
                wait.matched = True
                return
            sleep_for(0.25, lane=DelayLane.OBSERVATION)
    if guest.ssh(f"loginctl show-session {session_id} >/dev/null 2>&1", check=False).returncode == 0:
        guest.ssh(
            "sudo loginctl kill-session --kill-whom=all --signal=SIGKILL "
            f"{session_id}", check=False,
        )
    with bounded_wait(MarginKind.SESSION_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the killed fixture session retiring")) as wait:
        while not wait.expired:
            if retired():
                wait.matched = True
                return
            sleep_for(0.25, lane=DelayLane.OBSERVATION)
    require(
        retired(),
        f"the disposable session {session_id} survived its fixture teardown: {last}",
        "terminate the exact fixture session before creating its replacement",
        f"loginctl show-session {session_id}; systemctl status {service}",
    )

def _console_refusal_command(application_ids) -> str:
    """Reach the account controller without requiring a graphical fixture first."""
    applications = generation_application_arguments("/opt/seeddesk/seeddesk-desktop", application_ids)
    command = (
        "exec /opt/seeddesk/seeddeskctl launch --compositor /opt/seeddesk/seeddesk "
        "--controller /opt/seeddesk/seeddeskctl --desktop /opt/seeddesk/seeddesk-desktop "
        "--renderer /opt/seeddesk/seeddesk-renderer "
        f"--xwayland {shlex.quote(GUEST_X_SERVER)} {applications} "
        "--project-root /home/seedtest/SeedDesk "
        '--expected-build-id "$(/opt/seeddesk/seeddesk-app-catalog --seeddesk-build-id)"'
    )
    # The active getty is deliberately not graphical. The normal launch fixture
    # refuses it before exec, so drop credentials through the fixed host tool
    # and let the controller discover and reject the actual logind sessions.
    return (
        "cd / && sudo /usr/bin/env -i PATH=/usr/bin:/bin /usr/sbin/runuser -u seedtest -- "
        "/usr/bin/env -i PATH=/usr/bin:/bin HOME=/home/seedtest USER=seedtest LOGNAME=seedtest "
        "XDG_RUNTIME_DIR=/run/user/1000 /bin/sh -c " + shlex.quote(command)
    )


def verify_a_console_is_not_a_parallel_graphical_session(guest) -> None:
    host_session = _fixture_session_id(guest, HOST_DESKTOP_TTY, "wayland")
    _terminate_fixture_session(guest, HOST_DESKTOP_SERVICE, host_session)
    require(
        guest.ssh("pgrep -x weston", check=False).returncode != 0,
        "the old graphical fixture left Weston outside its terminated session",
        "keep the compositor inside the exact disposable logind session",
        f"loginctl show-session {host_session}; pgrep -a weston",
    )
    guest.ssh(
        f"sudo rm -f {HOST_SESSION_RECORD}; "
        "sudo systemctl start getty@tty7.service; sudo chvt 7"
    )
    console_probe = (
        "matches=0; "
        "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
        'test "$(loginctl show-session "$id" --property=User --value)" = 1000 && '
        'test "$(loginctl show-session "$id" --property=TTY --value)" = tty7 && '
        'test "$(loginctl show-session "$id" --property=Type --value)" = tty && '
        'test "$(loginctl show-session "$id" --property=Active --value)" = yes && '
        'matches=$((matches + 1)); done; test "$matches" = 1'
    )
    with bounded_wait(MarginKind.SESSION_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the console's getty login")) as wait:
        while not wait.expired:
            if guest.ssh(console_probe, check=False).returncode == 0:
                wait.matched = True
                break
            sleep_for(0.25, lane=DelayLane.OBSERVATION)
    require(
        guest.ssh(console_probe, check=False).returncode == 0,
        "the negative fixture did not create an active getty login",
        "inspect getty@tty7.service and its logind session",
        "loginctl list-sessions; systemctl status getty@tty7.service",
    )
    refused = guest.ssh(
        _console_refusal_command(guest.application_ids),
        check=False,
    )
    require(
        refused.returncode != 0
        and "no eligible parallel graphical session is active for UID 1000 on seat0." in refused.stderr
        and guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty7"
        and guest.ssh(
            "/opt/seeddesk/account-session active", check=False
        ).returncode
        != 0,
        f"an active console satisfied the graphical-session requirement: {refused.stdout} {refused.stderr}",
        "require a local x11 or wayland logind session before touching SeedDesk's target VT",
        "loginctl list-sessions; cat /sys/class/tty/tty0/active",
    )
    console_session = _fixture_session_id(guest, "tty7", "tty")
    _terminate_fixture_session(guest, "getty@tty7.service", console_session)
    guest.ssh(
        f"sudo chvt {HOST_DESKTOP_VT}; "
        f"sudo systemctl start {HOST_DESKTOP_SERVICE}"
    )
    with bounded_wait(MarginKind.SESSION_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the graphical fixture's session returning")) as wait:
        while not wait.expired:
            if guest.ssh(host_desktop_session_probe(), check=False).returncode == 0:
                wait.matched = True
                break
            sleep_for(0.25, lane=DelayLane.OBSERVATION)
    require(
        guest.ssh(host_desktop_session_probe(), check=False).returncode == 0,
        "the real graphical fixture did not recover after the console refusal",
        f"start {HOST_DESKTOP_SERVICE} and inspect its logind session",
        f"systemctl status {HOST_DESKTOP_SERVICE}; loginctl list-sessions",
    )

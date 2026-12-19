"""Read-only observer of the registered account broker (does not own or adopt it); reads service and
background units together and accepts only coherent pairs.
"""

from __future__ import annotations

from . import account_locations as locations

from dataclasses import dataclass
import inspect
import json
import re
import shlex

from .causal_wait import await_condition
from .operation import operation_scope


SERVICE = "account-broker"
BACKGROUND = "seeddesk-background-work.service"
EXECUTABLE = locations.resolve("BROKER_PATH")
TRUSTED_CONTROLLER_PATH = locations.resolve("TRUSTED_CONTROLLER_PATH")
_PROPERTIES = (
    "InvocationID", "Environment", "ActiveState", "SubState", "Result",
    "MainPID", "ExecMainPID", "ExecMainStartTimestampMonotonic",
    "ControlPID", "ControlGroup",
)


@dataclass(frozen=True)
class InstalledInvocation:
    boot: str
    invocation: str
    run: str
    pid: int
    started: int
    birth: int | None
    service_group: str
    background_group: str
    background_invocation: str

    @classmethod
    def capture(cls, sample, *, allow_exited=False):
        unit = sample["service"]
        invocation, run = unit["InvocationID"], unit["run_id"]
        if not re.fullmatch(r"[0-9a-f]{32}", invocation):
            raise RuntimeError("the installed service has no exact invocation")
        if not re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", run):
            raise RuntimeError("the installed invocation has no safe run identity")
        if not re.fullmatch(r"[0-9a-f]{32}", sample["boot"]):
            raise RuntimeError("the installed invocation has no guest boot identity")
        pid, started = int(unit["ExecMainPID"]), int(unit["ExecMainStartTimestampMonotonic"])
        birth = sample["births"][str(pid)]
        if pid <= 1 or started <= 0:
            raise RuntimeError("the installed invocation has no recorded main-process start")
        if not allow_exited and (
            unit["ActiveState"] != "active" or int(unit["MainPID"]) != pid or birth is None
        ):
            raise RuntimeError("the installed main process is not positively ready")
        return cls(sample["boot"], invocation, run, pid, started, birth,
                   unit["ControlGroup"],
                   sample["background"]["ControlGroup"] or "/seeddesk-background-work.service",
                   sample["background"]["InvocationID"])

def installed_snapshot(guest, retained=None, *, deadline):
    """Bracket the registered account broker and background group's proc reads."""
    groups = [retained.service_group, retained.background_group] if retained else []
    pids = [retained.pid] if retained else []
    deadline.check("sampling the installed account invocation")
    script = f"""
import errno, json, pathlib, shlex, subprocess, time
end = time.monotonic() + {deadline.remaining!r}
def remaining():
    value = end - time.monotonic()
    if value <= 0:
        raise TimeoutError('installed invocation sample expired')
    return value
properties = {','.join(_PROPERTIES)!r}
def unit(name):
    command = (['/opt/seeddesk/account-session', 'show'] if name == 'account-broker'
               else ['systemctl', 'show', name])
    text = subprocess.run(command + ['--property=' + properties], check=True,
        capture_output=True, text=True, cwd='/', env={{'PATH':'/usr/bin:/bin'}}, timeout=remaining()).stdout
    values = dict(line.split('=', 1) for line in text.splitlines() if '=' in line)
    runs = [entry.split('=',1)[1] for entry in shlex.split(values.pop('Environment', ''))
            if entry.startswith('SEEDDESK_RUN_ID=')]
    values['run_id'] = runs[0] if len(runs) == 1 else ''
    return values
before = [unit('account-broker'), unit({BACKGROUND!r})]
boot = pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip().replace('-', '')
pids = set({pids!r}) | {{int(before[0]['ExecMainPID'])}}
births = {{}}
for pid in pids:
    try:
        fields = pathlib.Path('/proc/%s/stat' % pid).read_text().rsplit(')',1)[1].split()
        births[str(pid)] = int(fields[19])
    except (FileNotFoundError, ProcessLookupError):
        births[str(pid)] = None
groups = set({groups!r}) | {{u['ControlGroup'] for u in before if u['ControlGroup']}}
populated = {{}}
for group in groups:
    if not group.startswith('/') or '..' in pathlib.PurePosixPath(group).parts:
        raise RuntimeError('unsafe installed cgroup path')
    path = pathlib.Path('/sys/fs/cgroup') / group.lstrip('/')
    try:
        events = dict(line.split() for line in (path/'cgroup.events').read_text().splitlines())
        populated[group] = bool(int(events['populated']))
    except OSError as error:
        if error.errno not in (errno.ENOENT, errno.ENODEV) or path.exists():
            raise
        populated[group] = False
after = [unit('account-broker'), unit({BACKGROUND!r})]
print(json.dumps(None if before != after else {{'boot':boot, 'service':before[0],
    'background':before[1], 'births':births, 'populated':populated}}))
"""
    return json.loads(guest.ssh("sudo /usr/bin/python3 -c " + shlex.quote(script)).stdout)


def coherent_installed_snapshot(guest, *, deadline):
    with operation_scope(deadline, guest=guest):
        deadline.check("reading the installed unit baseline")
        return await_condition(lambda: installed_snapshot(guest, deadline=deadline), lambda value: value is not None,
                               seconds=deadline.remaining, boundary="a coherent installed unit sample",
                               condition_id="installed_unit.coherent_snapshot")


def capture_installed_invocation(guest, *, deadline, allow_exited=False):
    return InstalledInvocation.capture(coherent_installed_snapshot(guest, deadline=deadline),
                                       allow_exited=allow_exited)

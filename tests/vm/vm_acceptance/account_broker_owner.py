"""
Finite owner of the disposable account fixture and fixed PAM login (not the product installer).
Signals target only the supervisor-observed broker; setup/restoration have independent bounds.
"""
from __future__ import annotations

import json
import shlex
import uuid
import private_directories

from .authentication_types import AuthenticationPhase
from .account_install_owner import (activate_parallel_login, parallel_account_command,
                                   await_account_login_retired, retire_account_console)
from .causal_wait import await_condition
from .core import require
from .held_clock import TestClock
from .launch import launch_command
from .operation import operation_scope
from .ui_outcomes import AuthenticationCondition, EvaluationStatus, evaluate

_INSTALL = private_directories.private_directory_program() + r"""
import json, os, pwd, shutil, tempfile
from pathlib import Path
account = pwd.getpwnam('seedtest')
home = Path(account.pw_dir)
root = home / '.local/share/seeddesk/runtime'
private_directory(root, exist_ok=True)
for ancestor in (home / '.local', home / '.local/share', home / '.local/share/seeddesk', root):
    os.chown(ancestor, account.pw_uid, account.pw_gid)
    ancestor.chmod(0o700)
legacy = Path('/run/user') / str(account.pw_uid) / 'seeddesk'
legacy.mkdir(mode=0o700, exist_ok=True)
os.chown(legacy, account.pw_uid, account.pw_gid)
# Earlier account setup may have published a valid current-boot receipt.
# This fixture is deliberately legacy storage, so that receipt must not vouch
# for the directory whose retirement the unchanged assertions exercise.
(root / 'socket-directory-v1.json').unlink(missing_ok=True)
marker = legacy / 'w8-legacy-private-bus'
staged_marker = marker.with_name(marker.name + '.new')
staged_marker.write_text('legacy socket directory witness')
staged_marker.replace(marker)
os.chown(legacy / 'w8-legacy-private-bus', account.pw_uid, account.pw_gid)
print(json.dumps({'uid':account.pw_uid, 'root':str(root), 'old_runtime_inode':legacy.stat().st_ino}))
"""

# Both observations bind to the same live PID, birth and systemd invocation.
# Their subprocesses share the caller's remaining operation budget.
_HOLDER_IDENTITY = r"""
import errno, json, os, subprocess, sys, time
from pathlib import Path
end = time.monotonic() + float(sys.argv[1])
def identity():
    result = subprocess.run(['systemctl', 'show', 'seeddesk-background-work.service',
        '-p', 'MainPID', '-p', 'InvocationID', '-p', 'ActiveState'],
        check=True, capture_output=True, text=True, timeout=end-time.monotonic())
    unit = dict(line.split('=', 1) for line in result.stdout.splitlines())
    pid = int(unit['MainPID'])
    invocation = unit['InvocationID']
    if (pid <= 1 or unit['ActiveState'] != 'active' or len(invocation) != 32
            or any(char not in '0123456789abcdef' for char in invocation)):
        raise RuntimeError('background holder has no active invocation')
    fields = (Path('/proc') / str(pid) / 'stat').read_text().rsplit(')', 1)[1].split()
    birth = int(fields[19])
    if fields[0] in ('Z', 'X', 'x') or int(fields[1]) != 1 or birth <= 0:
        raise RuntimeError('background holder is dead or no longer PID1-owned')
    return [pid, birth, invocation]
"""

_HOLDER_STATE = _HOLDER_IDENTITY + r"""
before = identity()
process = Path('/proc') / str(before[0])
status = dict(line.split(':', 1) for line in (process / 'status').read_text().splitlines())
for name in ('CapInh', 'CapPrm', 'CapEff', 'CapBnd', 'CapAmb'):
    if int(status[name].strip(), 16) != 0:
        raise RuntimeError('background holder retained ' + name)
for name, expected in (('NoNewPrivs', 1), ('Seccomp', 2), ('Threads', 1)):
    if int(status[name].strip()) != expected:
        raise RuntimeError('background holder has unexpected ' + name)
if [int(value) for value in status['Uid'].split()] != [0] * 4:
    raise RuntimeError('background holder lost its root signal protection')
# listdir must succeed: permission errors and vanished proc entries are failures.
fds = os.listdir(process / 'fd')
if identity() != before:
    raise RuntimeError('background holder changed during its kernel-state observation')
print(json.dumps({'identity': before, 'fds': fds}))
"""

_HOLDER_SIGNAL = _HOLDER_IDENTITY + r"""
expected = json.loads(sys.argv[2])
uid = int(sys.argv[3])
if uid == 0 or os.getresuid() != (uid, uid, uid):
    raise RuntimeError('holder signal probe is not running as the desktop account')
if identity() != expected:
    raise RuntimeError('background holder changed before its signal probe')
try:
    os.kill(expected[0], 0)
except OSError as error:
    if error.errno != errno.EPERM:
        raise
else:
    raise RuntimeError('desktop account can signal the root background holder')
if identity() != expected:
    raise RuntimeError('background holder changed during its signal probe')
"""


# Observe from inside each job, while its unit and ancestors necessarily
# exist. No concurrent sampling, disk traffic or elapsed-time assertion.
_IO_WEIGHTS = r"""
import os, subprocess, sys, time
from pathlib import Path

end = time.monotonic() + float(sys.argv[1])
scope = Path('/sys/fs/cgroup') / sys.argv[2].removeprefix('/sys/fs/cgroup').lstrip('/')
uid = os.getuid()
manager = scope.parent / f'user@{uid}.service'
os.environ['XDG_RUNTIME_DIR'] = f'/run/user/{uid}'
os.environ['DBUS_SESSION_BUS_ADDRESS'] = f'unix:path=/run/user/{uid}/bus'
name = sys.argv[3]
def run(*args):
    subprocess.run(args, check=True, timeout=end-time.monotonic())

probe = r'''
import sys
from pathlib import Path
job = Path('/sys/fs/cgroup') / next(line[3:].lstrip('/') for line in
    Path('/proc/self/cgroup').read_text().splitlines() if line.startswith('0::'))
scope, manager, group = map(Path, sys.argv[1:4])
if job.parent != group or group.parent != manager or manager.parent != scope.parent:
    raise RuntimeError(f'unexpected I/O hierarchy: {scope}, {manager}, {job}')
for path, wanted in ((scope, 1000), (manager, 100), (group, 10), (job, int(sys.argv[4]))):
    (path / 'io.stat').read_text()
    weights = (path / 'io.weight').read_text().splitlines()
    if not weights or weights[0].split() != ['default', str(wanted)]:
        raise RuntimeError(f'{path.name} expected I/O weight {wanted}, got {weights}')
'''
try:
    run('busctl', '--user', 'call', 'org.freedesktop.systemd1', '/org/freedesktop/systemd1',
        'org.freedesktop.systemd1.Manager', 'StartTransientUnit', 'ssa(sv)a(sa(sv))',
        name, 'fail', '1', 'CPUAccounting', 'b', 'true', '0')
    run('systemctl', '--user', 'start', name)
    run('systemctl', '--user', 'set-property', '--runtime', name, 'IOAccounting=yes', 'IOWeight=10')
    for weight in ('100', '1000'):
        run('systemd-run', '--user', '--slice=' + name, '--wait', '--pipe', '--collect', '--quiet',
            '--property=IOWeight=' + weight, '/usr/bin/python3', '-c', probe,
            str(scope), str(manager), str(manager / name), weight)
finally:
    run('systemctl', '--user', 'stop', name)
"""


#: The account supervisor's limits, by the name root's test clock holds them under.
SUPERVISION = 'account_broker.supervision'


class AccountBrokerOwner:
    def __init__(self, guest, bridge, executor):
        self.guest, self.bridge, self.executor = guest, bridge, executor
        self.token = guest.observation_authority.capture()
        self.installed = None
        self.original = None
        self.current = None
        self.io_slice = None
        self.ended = False

    def _call(self, command, *, check=True):
        self.token.check()
        return self.guest.ssh(command, check=check)

    def _state(self):
        # Supervision is answered by the fixed holder, including while this
        # case has deliberately stopped its broker for the watchdog check.
        result = self._call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture supervision')
        state = json.loads(result.stdout)
        if not isinstance(state, dict) or not {'uid','pid','ready','token','login','leader','leader_start','scope','vt'} <= state.keys():
            raise RuntimeError('fixed account broker observation was incomplete')
        return state

    def _replace(self, *, deadline):
        old = self.current
        self.current = await_condition(self._state,
            lambda state: state['ready'] and state['pid'] > 1 and state['token'] != old['token'],
            boundary='the fixed holder publishing replacement broker readiness', seconds=deadline.remaining)
        require(all(self.current[key] == self.original[key] for key in ('login','leader','leader_start','scope','uid','vt')),
            'broker recovery replaced its PAM login', 'keep the exact pinned opener and scope', 'loginctl list-sessions')
        self.bridge.session_restarted()
        self.integrity(deadline=deadline)

    def launch(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            # End any preceding fixture login before changing its installation
            # or withdrawing its socket-directory creation evidence.
            previous = self._call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture supervision', check=False)
            if previous.returncode == 0:
                self.current = json.loads(previous.stdout)
            self._call('sudo systemctl stop seeddesk-login@seedtest.service seeddesk-background-work.service')
            if previous.returncode == 0:
                # The fixed holder's cleanup can outlive the service stop.
                self.logout(deadline=deadline, orderly=False)
            if self.installed is None:
                self.installed = json.loads(self._call('python3 - <<\'PY_ACCOUNT_INSTALL\'\n' + _INSTALL + '\nPY_ACCOUNT_INSTALL').stdout)
            self.ended = False
            # The ordinary launch installs its own artifacts, selects its
            # session program and publishes activation, including on a fresh
            # guest. Do not require an earlier scenario's installed runtime.
            command = launch_command('/opt/seeddesk/seeddeskctl', '/opt/seeddesk/seeddesk',
                '/opt/seeddesk/seeddesk-desktop', self.guest.application_ids)
            # Maintenance of the existing selectable fixture: the production
            # account controller now installs as the account. Root retires
            # the preceding fixture overrides before the protected mode setup.
            self._call('sudo rm -f /run/systemd/system/seeddesk-background-work.service /run/systemd/system/seeddesk-login@seedtest.service.d/50-account-broker.conf')
            self._call('sudo systemctl daemon-reload')
            self._call('sudo /opt/seeddesk/seeddeskctl-fault --account-launch-mode-fixture account-v1')
            # The account launch uses the existing local-active PAM policy,
            # which correctly refuses our separate remote SSH transport.
            activate_parallel_login(self._call, deadline)
            result = self._call(command)
            require(result.returncode == 0,
                'the account console launch failed: ' + result.stdout + result.stderr,
                'inspect the fixed console and account controller journal', 'journalctl -t seeddesk -o cat')
            require("Account SeedDesk runs requested build" in result.stdout,
                'the fixed account console did not report readiness', 'inspect its PAM/supervisor journal', 'journalctl -t seeddesk -o cat')
            self.original = self.current = self._state()
            self.bridge.session_restarted()
            require(self.current['ready'], 'the holder did not register authenticated broker readiness',
                'retain pidfd readiness supervision', 'systemctl status seeddesk-login@seedtest.service')

    def integrity(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            state = self.current
            pid, uid = state['pid'], state['uid']
            root = self.installed['root']
            script = f"""
import json, os
from pathlib import Path
pid, uid = {pid}, {uid}
process = Path('/proc') / str(pid)
supervisor = int(Path('/run/seeddesk/running-v1').read_text().splitlines()[2])
environment = dict(line.split(b'=',1) for line in (process/'environ').read_bytes().split(bytes([0])) if b'=' in line)
print(json.dumps({{
 'uid':(process/'status').read_text().split('Uid:')[1].splitlines()[0].split(),
 'exe':os.readlink(process/'exe'), 'cgroup':(process/'cgroup').read_text(),
 'namespace':os.stat(process/'ns/mnt').st_ino,
 'supervisor_namespace':os.stat(f'/proc/{{supervisor}}/ns/mnt').st_ino,
 'machine_namespace':os.stat('/proc/1/ns/mnt').st_ino,
 'xdg':environment.get(b'XDG_RUNTIME_DIR',b'').decode(),
 'layout':environment.get(b'SEEDDESK_RUNTIME_LAYOUT',b'').decode(),
 'runtime_inode':os.stat('/run/user/{uid}/seeddesk').st_ino,
 'retired_marker':any(p.joinpath('w8-legacy-private-bus').exists() for p in Path('/run/user/{uid}').glob('seeddesk.legacy-*')),
}}))
"""
            evidence = json.loads(self._call('sudo python3 - <<\'PY_ACCOUNT_IDENTITY\'\n' + script + '\nPY_ACCOUNT_IDENTITY').stdout)
            require(evidence['uid'] == [str(uid)] * 4 and evidence['exe'] == root + '/artifact/seeddesk',
                'the broker has root credentials or the wrong installed executable', 'drop before the NSS account path is opened', 'cat /proc/BROKER/status')
            # The supervisor enters the login's session view before it drops
            # to the account; the broker is born there, not in the machine's.
            require(state['scope'].removeprefix('/sys/fs/cgroup') in evidence['cgroup']
                    and evidence['namespace'] == evidence['supervisor_namespace']
                    and evidence['namespace'] != evidence['machine_namespace'],
                'the broker did not start in the adopted scope and the supervisor\'s session view', 'use the fixed recipe and startup placement check', 'cat /proc/BROKER/cgroup; sudo ls -l /proc/SUPERVISOR/ns')
            require(evidence['xdg'] == f'/run/user/{uid}' and evidence['layout'] == 'account-v1',
                'the account session did not carry the account runtime environment', 'preserve the layout declaration across generations', 'cat /proc/BROKER/environ')
            require(evidence['runtime_inode'] != self.installed['old_runtime_inode'] and evidence['retired_marker'],
                'the legacy private-bus directory was not renamed before fresh adoption', 'keep the old tree and publish a fresh creation receipt', 'ls -li /run/user/UID/seeddesk*')
            journal = self._call(f'sudo journalctl _PID={pid} _UID={uid} _TRANSPORT=journal --no-pager -o json', check=False)
            records = [json.loads(line) for line in journal.stdout.splitlines() if line.startswith('{')]
            require(any(r.get('SYSLOG_IDENTIFIER') == 'seeddesk' and r.get('_SYSTEMD_UNIT') == state['scope'].rsplit('/', 1)[-1] for r in records),
                'the account broker journal lacks its own PID/UID/login identity', 'use its direct journal transport and pinned login', 'journalctl _PID=BROKER -o json')
            if self.original is not None and 'runtime_inode' not in self.original:
                self.original['runtime_inode'] = evidence['runtime_inode']
            require(evidence['runtime_inode'] == self.original['runtime_inode'],
                'kept-login restart replaced the adopted runtime directory', 'retain its receipt and inode while the login stays', 'ls -li /run/user/UID/seeddesk')

    def background_reload(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            command = 'cat /sys/fs/cgroup/seeddesk-background-work.service/cpuset.cpus.effective /sys/fs/cgroup/seeddesk-background-work.service/memory.high'
            before = self._call(command).stdout.splitlines()
            require(len(before) == 2 and before[0] and before[1].isdigit(),
                'the package background holder did not reserve CPUs and memory', 'start its fixed native provisioner with the login', command)
            fragment = self._call('systemctl show seeddesk-background-work.service -p FragmentPath -p ActiveState --value').stdout
            require('/usr/lib/systemd/system/seeddesk-background-work.service' in fragment and 'active' in fragment,
                'background work still uses the controller definition', 'retire its /run definition at the launch boundary', 'systemctl cat seeddesk-background-work.service')
            self._background_holder_confinement(deadline=deadline)
            self._call('sudo systemctl daemon-reload')
            require(self._call(command).stdout.splitlines() == before,
                'daemon-reload reset the package holder CPU mask or MemoryHigh', 'retain systemd runtime properties on the same cgroup', command)

            self.io_slice = 'sdio' + uuid.uuid4().hex + '.slice'
            command = shlex.join(['python3', '-', str(deadline.remaining), self.current['scope'], self.io_slice])
            self._call(command + " <<'PY_IO_WEIGHTS'\n" + _IO_WEIGHTS + '\nPY_IO_WEIGHTS')
            self.io_slice = None

    def _background_holder_confinement(self, *, deadline):
        pinned = None
        def observe():
            nonlocal pinned
            result = self._call("sudo python3 - " + shlex.quote(str(deadline.remaining))
                + " <<'PY_HOLDER_STATE'\n" + _HOLDER_STATE + '\nPY_HOLDER_STATE')
            state = json.loads(result.stdout)
            if pinned is None:
                pinned = state['identity']
            elif state['identity'] != pinned:
                raise RuntimeError('background holder was replaced while awaiting closed descriptors')
            return state
        # READY precedes the final notify close. No FD can be created after
        # sealing, so empty is monotonic; only that harmless tail may be retried.
        state = await_condition(observe, lambda state: state['fds'] == [],
            boundary='background-holder-confinement', seconds=deadline.remaining)
        self._call('python3 - ' + ' '.join(shlex.quote(value) for value in (
            str(deadline.remaining), json.dumps(state['identity']), str(self.current['uid'])))
            + " <<'PY_HOLDER_SIGNAL'\n" + _HOLDER_SIGNAL + '\nPY_HOLDER_SIGNAL')

    def second_broker_refused(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            result = self._call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture duplicate')
            require('duplicate refused' in result.stdout and self._state()['token'] == self.current['token'],
                'a second supervisor started inside the login was not refused', 'refuse any supervisor root did not place in the login\'s supervisor group', 'journalctl -t seeddesk -o cat')

    def private_bus(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            # Executable basenames change when the generation is snapshotted.
            # Read the exact native peer of the canonical terminal window,
            # rather than discovering a process by an artifact-name substring.
            observation = self.guest.observe_desktop()
            terminals = [window['client_process'] for window in observation['windows']
                         if window.get('application_id') == 'seedterm'
                         and window.get('mapped') is True and window.get('client_process')]
            if len(terminals) != 1:
                raise RuntimeError('the current terminal has no unique native process identity')
            process = terminals[0]
            script = f"""
import json, os
from pathlib import Path
process = Path('/proc/{process['pid']}')
def identity():
    ticks = int((process/'stat').read_text().rsplit(')',1)[1].split()[19])
    return process.stat().st_uid, ticks
expected = ({self.current['uid']}, {process['start_ticks']})
if identity() != expected: raise RuntimeError('the canonical terminal process changed before its bus was read')
env = dict(line.split(b'=',1) for line in (process/'environ').read_bytes().split(bytes([0])) if b'=' in line)
if identity() != expected: raise RuntimeError('the canonical terminal process changed while its bus was read')
print(json.dumps({{'bus':env[b'DBUS_SESSION_BUS_ADDRESS'].decode(),'xdg':env[b'XDG_RUNTIME_DIR'].decode(),'layout':env[b'SEEDDESK_RUNTIME_LAYOUT'].decode()}}))
"""
            bus = json.loads(self._call('python3 - <<\'PY_ACCOUNT_BUS\'\n' + script + '\nPY_ACCOUNT_BUS').stdout)
            require(bus['layout'] == 'account-v1' and bus['bus'].startswith(f"unix:path=/run/user/{self.current['uid']}/seeddesk"),
                'the replacement terminal reused a legacy bus or layout', 'reconnect private buses in the fresh adopted directory', 'cat /proc/TERMINAL/environ')
            result = self._call('gdbus call --address ' + shlex.quote(bus['bus']) + ' --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListNames')
            require('org.freedesktop.DBus' in result.stdout, 'the private bus did not answer after adoption or recovery',
                'start/reconnect the actual private bus holder', 'gdbus call --address ACCOUNT_BUS --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListNames')

    def require_locked(self, locked, *, deadline):
        with operation_scope(deadline, guest=self.guest), self.executor._composite(deadline) as chain:
            phase = AuthenticationPhase.IDLE if locked else AuthenticationPhase.INACTIVE
            while True:
                snapshot, observed = self.executor._authentication(deadline, chain)
                checked = self.executor._evaluation(evaluate(AuthenticationCondition(snapshot.target, phase), observed))
                if checked.status is EvaluationStatus.SATISFIED:
                    chain.evidence = checked.evidence
                    return
                self.executor._pause(deadline)

    def kept_restart(self, locked, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self.require_locked(locked, deadline=deadline)
            # The production account operation validates the installed build,
            # signals only its registered broker, and verifies the replacement.
            broker = self.installed['root'] + '/artifact/seeddesk'
            build = self._call(shlex.quote(broker) + ' --seeddesk-build-id').stdout.strip()
            self._call('/opt/seeddesk/seeddeskctl restart-account-broker --expected-build-id ' + shlex.quote(build))
            self._replace(deadline=deadline)
            self.require_locked(locked, deadline=deadline)

    def failure(self, watchdog, *, deadline, sigterm=False):
        with operation_scope(deadline, guest=self.guest):
            # This owner obtained the registered PID before the one signal.
            # SIGSTOP proves the holder's actual watchdog; SIGKILL proves exit.
            failed_pid = self.current['pid']
            signal = 'TERM' if sigterm else 'STOP' if watchdog else 'KILL'
            # The stopped broker's watchdog runs on root's held test clock rather than wall time:
            # advances past the 30 s watchdog, waits for the supervisor line, then past the 2 s
            # grace for kill.
            clock = TestClock(self.guest) if watchdog and not sigterm else None
            if clock is not None:
                self.token.check()
                clock.enable()
                cursor = clock.journal_cursor()
            try:
                self._call(f'kill -{signal} {self.current["pid"]}')
                if clock is not None:
                    clock.advance(SUPERVISION, 31)
                    clock.await_journal(rf'account broker {failed_pid} watchdog timed out', after=cursor)
                    clock.advance(SUPERVISION, 3)
                self._replace(deadline=deadline)
            finally:
                if clock is not None:
                    # The login's limits stay held, without the moves.
                    clock.enable()
            self.require_locked(True, deadline=deadline)
            root = shlex.quote(self.installed['root'] + '/data/reports')
            paths = self._call(f'find {root} -name privileged-device-holders.json -type f -print').stdout.splitlines()
            evidence = [json.loads(self._call('cat ' + shlex.quote(path)).stdout) for path in paths]
            require(any(record.get('pid') == failed_pid and record.get('uid') == self.current['uid'] and record.get('watchdog') is watchdog for record in evidence), 'account recovery kept no fixed privileged exit evidence',
                'copy the bounded root descriptor before launching the replacement', 'journalctl -t seeddesk -o cat')

    def logout(self, *, deadline, orderly=True):
        with operation_scope(deadline, guest=self.guest):
            # The declared UI experiment already requested logout. Only
            # observe its fixed cleanup here; a signal is deliberately no logout.
            evidence = await_account_login_retired(self._call, self.current['scope'], deadline=deadline)
            require(not orderly or all(s == 'inactive' for s in evidence['units'].values()),
                f"fixed account logout cleanup failed: {evidence['units']}",
                'finish the registered login cleanup before the console opener exits',
                'journalctl -u seeddesk-login@seedtest.service')
            self.ended = True
            require(self._call('cat /sys/class/tty/tty0/active').stdout.strip() != 'tty9',
                'account logout did not restore the pinned parallel graphical login', 'activate only the fixed opener original login', 'loginctl seat-status seat0')

    def _broker_starts(self):
        lines = self._call('sudo journalctl -t seeddesk --no-pager -o cat').stdout.splitlines()
        return tuple(line for line in lines if 'account_broker_started pid=' in line
                     and f"login={self.current['login']} " in line)

    def _starts_before_end(self, deadline):
        return await_condition(self._broker_starts, bool,
            boundary='the current account holder publishing its broker start', seconds=deadline.remaining)

    def _no_replacement_after_end(self, before):
        self._call('sudo journalctl --sync')
        require(self._broker_starts() == before,
            'ending the login started a replacement broker',
            'treat holder death or a closing logind login as full cleanup, never recovery',
            'journalctl -t seeddesk -o cat')

    def holder_death(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            before = self._starts_before_end(deadline)
            root, scope, uid = self.installed['root'], self.current['scope'], self.current['uid']
            # Find only this adopted login's fixed account session executable.
            # A pidfd pins it before the identity recheck and the single signal.
            script = f"""
import os, signal
from pathlib import Path
matches = []
for process in list(Path('/proc').iterdir())[:4096]:
    if not process.name.isdecimal(): continue
    try:
        if process.stat().st_uid != {uid}: continue
        if os.readlink(process/'exe') != {root + '/artifact/session/seeddesk-session'!r}: continue
        if {scope.removeprefix('/sys/fs/cgroup')!r} not in (process/'cgroup').read_text(): continue
        ticks = (process/'stat').read_text().rsplit(')',1)[1].split()[19]
        matches.append((int(process.name), ticks))
    except (FileNotFoundError, ProcessLookupError, PermissionError): continue
if len(matches) != 1: raise RuntimeError('the adopted login has no unique account holder')
pid, ticks = matches[0]
fd = os.pidfd_open(pid)
try:
    if Path(f'/proc/{{pid}}/stat').read_text().rsplit(')',1)[1].split()[19] != ticks:
        raise RuntimeError('the account holder changed before its one signal')
    signal.pidfd_send_signal(fd, signal.SIGKILL)
finally: os.close(fd)
"""
            self._call("python3 - <<'PY_ACCOUNT_HOLDER'\n" + script + '\nPY_ACCOUNT_HOLDER')
            self.logout(deadline=deadline, orderly=False)
            self._no_replacement_after_end(before)

    def closing_login(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            before = self._starts_before_end(deadline)
            # logind ends this exact proven login. A populated-free scope and
            # retired holders are positive proof that no replacement survived.
            self._call('sudo loginctl terminate-session ' + shlex.quote(self.current['login']))
            self.logout(deadline=deadline, orderly=False)
            self._no_replacement_after_end(before)

    def retire(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if self.io_slice is not None:
                # The original command may have lost its reply or its bound.
                self._call('systemctl --user stop ' + shlex.quote(self.io_slice), check=False)
            if not self.ended:
                retire_account_console(self._call, deadline=deadline)
            self._call('sudo systemctl stop seeddesk-background-work.service')
            self.ended = True

    def restore(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self._call('/opt/seeddesk/seeddeskctl-fault --withdraw-account-layout-fixture')

            self._call('sudo rm -f /run/systemd/system/seeddesk-login@seedtest.service.d/50-account-broker.conf')
            self._call('sudo systemctl daemon-reload')

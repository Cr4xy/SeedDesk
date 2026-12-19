"""
Root guest probes under a transient service: payload runs in a child so namespace/credential changes
cannot weaken supervisor cancellation.
Retirement checks empty cgroup and gone captured births (normal stop misses zombies); force freezes
and captures live births before killing.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
import json
import shlex
import subprocess
import uuid

from physical_input_service import JsonPipe
from vm_transport import GuestCommandExpired
from .operation import OperationExpired, StaleObservation, operation_scope
from .scenario_transport import check_transport
from .scheduling import DelayLane, sleep_for


class ProbeFailure(RuntimeError):
    pass


MAX_PUBLICATION_LIMIT = (1 << 64) - 1


@dataclass(frozen=True)
class ProbeKillReceipt:
    """Acknowledged kill of this frozen live set, separate from retirement."""

    allocation: str
    invocation: str
    group: tuple[int, int]
    members: tuple[tuple[int, int], ...]


class _Budget:
    def __init__(self, deadline):
        self.deadline = deadline

    def remaining(self):
        self.deadline.check("guest probe channel")
        return self.deadline.remaining


WRAPPER = r'''
import json
import os
import select
import signal
import sys
import threading

request = json.loads(sys.argv[1])
publication_limit = request.get('publication_limit', 128)
if type(publication_limit) is not int or not 0 < publication_limit < 1 << 64:
    raise ValueError('invalid probe publication limit')
def birth(pid):
    with open(f'/proc/{pid}/stat') as stream:
        return int(stream.read().rsplit(')', 1)[1].split()[19])

def interrupted(_signal, _frame):
    raise RuntimeError('probe interrupted')

signal.signal(signal.SIGTERM, interrupted)
signal.signal(signal.SIGALRM, interrupted)
if request['seconds'] is not None:
    signal.setitimer(signal.ITIMER_REAL, request['seconds'])
scope = os.open(request['cgroup'], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
scope_kill = os.open('cgroup.kill', os.O_WRONLY | os.O_NOFOLLOW, dir_fd=scope)
os.close(scope)
def cancel_scope():
    try:
        # Monotonic cancellation survives delayed registration/starts. The
        # already-open cgroup control targets this lifetime, including every
        # descendant, independently of payload handlers and parent death.
        try:
            cancelled = os.open(request['directory'] + '/cancelled',
                                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
            os.close(cancelled)
        except FileExistsError:
            pass
        try:
            os.unlink(request['directory'] + '/permit')
        except FileNotFoundError:
            pass
    finally:
        try:
            os.write(scope_kill, b'1')
        finally:
            os._exit(1)

def peer_lifetime():
    watcher = select.poll()
    watcher.register(sys.stdin.fileno(), select.POLLHUP | select.POLLERR | select.POLLNVAL)
    watcher.poll()
    cancel_scope()
allocation = request['allocation']
if os.environ.get('SEEDDESK_VM_PROBE_ALLOCATION') != allocation:
    raise RuntimeError('probe allocation mismatch')
identity = {'allocation': allocation, 'session': request['session'],
            'invocation': os.environ['INVOCATION_ID'],
            'pid': os.getpid(), 'start_ticks': birth(os.getpid()),
            'parent_pid': os.getppid(), 'parent_start_ticks': birth(os.getppid())}
sequence = 0

def send(state, **fields):
    global sequence
    sequence += 1
    value = {'schema': 1, 'sequence': sequence, 'state': state, **identity, **fields}
    encoded = json.dumps(value, separators=(',', ':'))
    if len(encoded.encode()) > 32768 or sequence > publication_limit:
        raise RuntimeError('probe publication bound')
    print(encoded, flush=True)
    if state != 'held':
        acknowledgement = sys.stdin.buffer.readline(32769)
        if (len(acknowledgement) > 32768 or not acknowledgement.endswith(b'\n')
                or json.loads(acknowledgement) != {'ack': sequence, 'allocation': allocation}):
            raise RuntimeError('probe acknowledgement mismatch')

send('held')
try:
    release = sys.stdin.buffer.readline(32769)
    if len(release) > 32768 or not release.endswith(b'\n') or json.loads(release) != {
            'release': allocation, 'invocation': identity['invocation']}:
        raise RuntimeError('probe release mismatch')
except BaseException:
    cancel_scope()

# Fork before starting the guardian thread. Only the child executes fixture
# code; the admitted main retains its root credentials and reaps that child.
payload = os.fork()
if payload:
    threading.Thread(target=peer_lifetime, daemon=True).start()
    _pid, status = os.waitpid(payload, 0)
    code = os.waitstatus_to_exitcode(status)
    if code != 0:
        # The payload's own reads end at the same end of input the guardian
        # thread watches, so a payload can fail because the peer went away
        # before that thread cancels. It is still the peer's cancellation:
        # this lifetime's scope is killed whichever noticed first. A payload that succeeded is never turned into one.
        gone = select.poll()
        gone.register(sys.stdin.fileno(), select.POLLHUP | select.POLLERR | select.POLLNVAL)
        if gone.poll(0):
            cancel_scope()
    raise SystemExit(code if code >= 0 else 128 - code)
os.close(scope_kill)

def publish(value):
    if type(value) is not dict:
        raise RuntimeError('probe payload shape')
    send('record', payload=value)

try:
    sys.argv = ['guest-probe', *request['argv']]
    exec(compile(request['source'], '<owned-guest-probe>', 'exec'),
         {'__name__': '__main__', 'publish': publish})
except BaseException as error:
    send('terminal', success=False, failure=type(error).__name__)
    raise SystemExit(1)
send('terminal', success=True, failure=None)
'''


REGISTRATION = r'''
import json
import os
from pathlib import Path
import stat
import sys

request = json.loads(sys.argv[1])
directory = Path(request['directory'])
try:
    directory.mkdir(mode=0o700)
except FileExistsError:
    if request['operation'] == 'register':
        raise RuntimeError('probe allocation already registered')
identity = directory.lstat()
if not stat.S_ISDIR(identity.st_mode) or identity.st_uid != os.geteuid() or identity.st_mode & 0o077:
    raise RuntimeError('foreign probe registration')
cancelled = directory / 'cancelled'
permit = directory / 'permit'
def create(path):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    os.close(descriptor)
if request['operation'] == 'register':
    if cancelled.exists():
        raise RuntimeError('probe registration cancelled')
    create(permit)
    if cancelled.exists():
        permit.unlink(missing_ok=True)
        raise RuntimeError('probe registration cancelled')
    print(json.dumps({'registered': True}))
elif request['operation'] == 'revoke':
    try:
        create(cancelled)
    except FileExistsError:
        current = cancelled.lstat()
        if not stat.S_ISREG(current.st_mode) or current.st_uid != os.geteuid() or current.st_mode & 0o077:
            raise RuntimeError('foreign probe cancellation')
    permit.unlink(missing_ok=True)
    # This tombstone outlives delayed registration and StartTransientUnit.
    # It stays in the disposable guest until guest teardown.
    print(json.dumps({'revoked': True}))
else:
    raise RuntimeError('unknown probe registration operation')
'''


SNAPSHOT = r'''
import errno
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time

request = json.loads(sys.argv[1])
deadline = time.monotonic() + request['seconds']
def remaining():
    value = deadline - time.monotonic()
    if value <= 0:
        raise TimeoutError('probe unit observation expired')
    return value
properties = ('Id', 'LoadState', 'Description', 'Transient', 'Type', 'KillMode', 'Restart',
              'Environment', 'InvocationID', 'MainPID', 'ExecMainPID', 'ExecMainCode',
              'ExecMainStatus', 'Result', 'ActiveState', 'SubState', 'ControlGroup')
command = ['systemctl', 'show', request['unit']]
for key in properties:
    command += ['-p', key]
result = subprocess.run(command, text=True, capture_output=True, timeout=remaining())
value = dict(line.split('=', 1) for line in result.stdout.splitlines() if '=' in line)
if value.get('LoadState') == 'not-found':
    value = {'LoadState': 'not-found'}
elif result.returncode or set(value) != set(properties):
    raise RuntimeError('probe unit observation failed')
else:
    destination = 'org.freedesktop.systemd1'
    unit = shlex.split(subprocess.check_output(
        ['busctl', 'call', destination, '/org/freedesktop/systemd1',
         'org.freedesktop.systemd1.Manager', 'GetUnit', 's', request['unit']],
        text=True, timeout=remaining()))
    if len(unit) != 2 or unit[0] != 'o':
        raise RuntimeError('probe unit object unavailable')
    conditions = shlex.split(subprocess.check_output(
        ['busctl', 'get-property', destination, unit[1], 'org.freedesktop.systemd1.Unit', 'Conditions'],
        text=True, timeout=remaining()))
    if len(conditions) < 2 or conditions[0] != 'a(sbbsi)' or len(conditions) != 2 + 5 * int(conditions[1]):
        raise RuntimeError('probe unit conditions malformed')
    value['conditions'] = [conditions[index:index+5] for index in range(2, len(conditions), 5)]

def birth(pid):
    if not pid:
        return None
    try:
        return int(Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[19])
    except OSError as error:
        if error.errno in (errno.ENOENT, errno.ESRCH):
            return None
        raise

value['main_birth'] = birth(int(value.get('MainPID', '0')))
value['retained_birth'] = birth(request.get('pid', 0))
path = '/sys/fs/cgroup/system.slice/' + request['unit']
value['members'] = []
try:
    events = dict(line.split() for line in Path(path, 'cgroup.events').read_text().splitlines())
except FileNotFoundError:
    value['populated'] = False
else:
    if events.get('populated') not in ('0', '1'):
        raise RuntimeError('probe cgroup omitted population')
    value['populated'] = events['populated'] == '1'
    for directory, _children, _files in os.walk(path):
        try:
            processes = Path(directory, 'cgroup.procs').read_text().splitlines()
        except FileNotFoundError:
            # A descendant scope can retire during a walk. Its disappearance
            # does not turn the independently read root population into zero.
            continue
        for line in processes:
            pid = int(line)
            ticks = birth(pid)
            if ticks is not None:
                value['members'].append([pid, ticks])
                if len(value['members']) > 256:
                    raise RuntimeError('probe cgroup membership bound')
value['remaining'] = [pair for pair in request.get('members', []) if birth(pair[0]) == pair[1]]
print(json.dumps(value))
'''


CGROUP_CONTROL = r'''
import json
import os
import select
import subprocess
import sys
import time

request = json.loads(sys.argv[1])
deadline = time.monotonic() + request['seconds']
def remaining():
    value = deadline - time.monotonic()
    if value <= 0:
        raise TimeoutError('probe cgroup retirement expired')
    return value
def invocation():
    return subprocess.check_output(['systemctl', 'show', request['unit'], '-p', 'InvocationID', '--value'],
                                   text=True, timeout=remaining()).strip()
if invocation() != request['invocation']:
    raise RuntimeError('probe cgroup invocation changed')
path = '/sys/fs/cgroup/system.slice/' + request['unit']
directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    identity = [os.fstat(directory).st_dev, os.fstat(directory).st_ino]
    if invocation() != request['invocation'] or (request.get('group') is not None and identity != request['group']):
        raise RuntimeError('probe cgroup lifetime changed')
    def write(name, value):
        descriptor = os.open(name, os.O_WRONLY | os.O_NOFOLLOW, dir_fd=directory)
        try:
            os.write(descriptor, value)
        finally:
            os.close(descriptor)
    operation = request['operation']
    if operation == 'kill':
        write('cgroup.kill', b'1')
    elif operation in ('freeze', 'thaw'):
        write('cgroup.freeze', b'1' if operation == 'freeze' else b'0')
        if operation == 'freeze':
            while True:
                descriptor = os.open('cgroup.events', os.O_RDONLY | os.O_NOFOLLOW, dir_fd=directory)
                with os.fdopen(descriptor) as stream:
                    events = dict(line.split() for line in stream.read().splitlines())
                if events.get('frozen') == '1':
                    break
                select.select([], [], [], min(.05, remaining()))
    else:
        raise RuntimeError('unknown probe cgroup operation')
    print(json.dumps({'operation': operation, 'group': identity, 'completed': True}))
finally:
    os.close(directory)
'''


class GuestProbeProcess:
    """One allocation and dispatch; uncertain startup never authorizes replay."""

    def __init__(self, guest, session, source, argv, *, lifetime=None, allocation=None,
                 isolated_login=False, publication_limit=128):
        if type(publication_limit) is not int or not 0 < publication_limit <= MAX_PUBLICATION_LIMIT:
            raise ValueError('invalid probe publication limit')
        self.guest, self.session, self.source, self.argv = guest, session, source, tuple(argv)
        self.publication_limit = publication_limit
        self.allocation = allocation or uuid.uuid4().hex
        if (type(isolated_login) is not bool
                or type(self.allocation) is not str or len(self.allocation) != 32
                or any(character not in '0123456789abcdef' for character in self.allocation)
                or session is not None and (type(session) is not str or not session or len(session) > 128)
                or type(source) is not str or len(source.encode()) > 65536
                or any(type(value) is not str or '\0' in value for value in self.argv)):
            raise ValueError('guest probe requires finite source and exact allocation')
        self.unit = 'seeddesk-vm-probe-' + self.allocation + '.service'
        self.description = 'SeedDesk owned guest probe ' + self.allocation
        self.directory = '/run/seeddesk-vm-probe-' + self.allocation
        self.lifetime = lifetime
        self.isolated_login = isolated_login
        self.token = None
        self.process = None
        self.diagnostic = None
        self.pipe = None
        self.identity = None
        self.custody = None
        self.sequence = 0
        self.started = self.dispatched = self.released = self.retired = False
        self.terminal = None
        self.main_result = None
        self.retirement = None
        self.forced_retirement = None
        self.failure = None
        self._registration_attempted = False
        self._pending = None
        self.members = set()

    def _business(self, deadline):
        deadline.check('guest probe observation')
        check_transport(self.guest)
        if self.failure is not None or self.retired:
            raise ProbeFailure('guest probe business authority ended')
        self.token.check()
        if self.session is not None and self.guest.observe_desktop().get('session_id') != self.session:
            raise StaleObservation('guest probe belongs to another broker session')

    def _snapshot(self, deadline):
        deadline.check('guest probe unit observation')
        request = {'unit': self.unit, 'seconds': deadline.remaining,
                   'pid': self.custody['pid'] if self.custody else 0,
                   'members': sorted(self.members)}
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh('sudo -n python3 -c ' + shlex.quote(SNAPSHOT)
                                   + ' ' + shlex.quote(json.dumps(request)))
        value = json.loads(result.stdout)
        if (type(value) is not dict or type(value.get('populated')) is not bool
                or any(value.get(key) is not None and (type(value[key]) is not int or value[key] < 0)
                       for key in ('main_birth', 'retained_birth'))):
            raise ProbeFailure('guest probe unit returned malformed evidence')
        for name in ('members', 'remaining'):
            pairs = value.get(name)
            if (type(pairs) is not list or len(pairs) > 256
                    or any(type(pair) is not list or len(pair) != 2
                           or any(type(item) is not int for item in pair)
                           or pair[0] <= 0 or pair[1] < 0 for pair in pairs)):
                raise ProbeFailure('guest probe returned malformed process births')
        self.members.update(tuple(pair) for pair in value['members'])
        if len(self.members) > 256:
            raise ProbeFailure('guest probe process history exceeded its bound')
        return value

    def _admit_unit(self, value, *, absent=False):
        if value.get('LoadState') == 'not-found':
            if absent:
                return False
            raise ProbeFailure('guest probe unit disappeared before admission')
        expected = {'Id': self.unit, 'LoadState': 'loaded', 'Description': self.description,
                    'Transient': 'yes', 'Type': 'exec', 'KillMode': 'control-group', 'Restart': 'no',
                    'Environment': 'SEEDDESK_VM_PROBE_ALLOCATION=' + self.allocation}
        if any(value.get(key) != wanted for key, wanted in expected.items()):
            raise StaleObservation('refusing a foreign guest probe unit')
        conditions = value.get('conditions')
        if (type(conditions) is not list or len(conditions) != 2
                or any(type(row) is not list or len(row) != 5 or row[4] not in ('-1', '0', '1')
                       for row in conditions)
                or {tuple(row[:4]) for row in conditions} != {
                    ('ConditionPathExists', 'false', 'false', self.directory + '/permit'),
                    ('ConditionPathExists', 'false', 'true', self.directory + '/cancelled')}):
            raise StaleObservation('guest probe unit lost its allocation cancellation condition')
        invocation = value.get('InvocationID')
        ended = (absent and invocation == '' and value.get('MainPID') == '0'
                 and value.get('ActiveState') in {'inactive', 'failed'} and not value['populated'])
        if not ended and (type(invocation) is not str or len(invocation) != 32
                or any(character not in '0123456789abcdef' for character in invocation)
                or self.custody is not None and invocation != self.custody['invocation']):
            raise StaleObservation('guest probe unit invocation was replaced')
        if value.get('ControlGroup') not in ('', '/system.slice/' + self.unit):
            raise StaleObservation('guest probe unit moved to another process scope')
        if self.custody is None and not ended:
            pid = value.get('MainPID')
            if type(pid) is not str or not pid.isascii() or not pid.isdecimal():
                raise ProbeFailure('guest probe omitted the unit main identity')
            self.custody = {'pid': int(pid), 'start_ticks': value.get('main_birth'), 'invocation': invocation}
        return True

    def _registration(self, operation, deadline):
        request = {'directory': self.directory, 'operation': operation}
        with operation_scope(deadline, guest=self.guest):
            reply = self.guest.ssh('sudo -n python3 -c ' + shlex.quote(REGISTRATION)
                                   + ' ' + shlex.quote(json.dumps(request)))
        if json.loads(reply.stdout) != {('registered' if operation == 'register' else 'revoked'): True}:
            raise ProbeFailure('guest probe registration did not complete')

    def _read(self, deadline):
        value = self.pipe.read(_Budget(deadline))
        fields = {'allocation', 'session', 'invocation', 'pid', 'start_ticks',
                  'parent_pid', 'parent_start_ticks'}
        if (type(value) is not dict or type(value.get('schema')) is not int or value['schema'] != 1
                or type(value.get('sequence')) is not int or value['sequence'] != self.sequence + 1
                or value['sequence'] > self.publication_limit
                or value.get('allocation') != self.allocation or value.get('session') != self.session
                or type(value.get('invocation')) is not str or len(value['invocation']) != 32
                or any(character not in '0123456789abcdef' for character in value['invocation'])
                or any(type(value.get(key)) is not int or value[key] <= 0
                       for key in ('pid', 'parent_pid'))
                or any(type(value.get(key)) is not int or value[key] < 0
                       for key in ('start_ticks', 'parent_start_ticks'))):
            raise ProbeFailure('guest probe publication has a foreign or malformed identity')
        identity = {key: value[key] for key in fields}
        if self.identity is not None and identity != self.identity:
            raise StaleObservation('guest probe publication changed process birth')
        self.identity = identity
        self.sequence = value['sequence']
        return value

    def _open_channel(self, command):
        """Keep creator transport in one seam for the delayed-start control."""
        return self.guest.ssh_transport.open_channel(
            'exec ' + shlex.join(command), stdin=subprocess.PIPE, stderr=self.diagnostic,
            **({'isolated_login': True} if self.isolated_login else {}))

    def start(self, *, deadline):
        if self.started:
            raise ProbeFailure('guest probe startup cannot be replayed')
        self.started = True
        self.token = self.guest.observation_authority.capture()
        try:
            with operation_scope(deadline, guest=self.guest):
                self._business(deadline)
                if self._snapshot(deadline).get('LoadState') != 'not-found':
                    raise StaleObservation('guest probe allocation already exists')
                self._registration_attempted = True
                self._registration('register', deadline)
                lifetime = self.lifetime
                if lifetime is not None:
                    lifetime.check('guest probe lifetime admission')
                request = {'allocation': self.allocation, 'session': self.session,
                           'source': self.source, 'argv': self.argv,
                           'publication_limit': self.publication_limit,
                           'seconds': lifetime.remaining if lifetime is not None else None,
                           'directory': self.directory,
                           'cgroup': '/sys/fs/cgroup/system.slice/' + self.unit}
                command = ['sudo', '-n', 'systemd-run', '--quiet', '--unit=' + self.unit,
                           '--description=' + self.description, '--service-type=exec', '--pipe', '--wait',
                           '--property=RemainAfterExit=yes', '--property=KillMode=control-group',
                           '--property=Restart=no', '--property=Slice=system.slice',
                           '--property=Environment=SEEDDESK_VM_PROBE_ALLOCATION=' + self.allocation,
                           '--property=ConditionPathExists=' + self.directory + '/permit',
                           '--property=ConditionPathExists=!' + self.directory + '/cancelled']
                if lifetime is not None:
                    command += ['--property=RuntimeMaxSec=' + str(lifetime.remaining)]
                command += ['/usr/bin/python3', '-u', '-c', WRAPPER, json.dumps(request)]
                self.diagnostic = (self.guest.work / ('guest-probe-' + self.allocation + '.stderr')).open('x+b')
                self.dispatched = True
                self.process = self._open_channel(command)
                self.pipe = JsonPipe(self.process.stdout.fileno(), self.process.stdin.fileno())
                held = self._read(deadline)
                if held.get('state') != 'held' or set(held) != set(self.identity) | {'schema', 'sequence', 'state'}:
                    raise ProbeFailure('guest probe did not hold before startup')
                state = self._snapshot(deadline)
                self._admit_unit(state)
                if (state.get('MainPID') != str(self.identity['pid'])
                        or state.get('main_birth') != self.identity['start_ticks']
                        or self.custody['invocation'] != self.identity['invocation']
                        or state.get('ActiveState') != 'active' or state.get('SubState') != 'running'):
                    raise ProbeFailure('guest probe main birth was not admitted while held')
                self._business(deadline)
                self.released = True
                self.pipe.write({'release': self.allocation, 'invocation': self.identity['invocation']},
                                _Budget(deadline))
        except BaseException as error:
            self.failure = error
            raise

    def read(self, *, deadline):
        try:
            with operation_scope(deadline, guest=self.guest):
                self._business(deadline)
                if not self.released or self.terminal is not None or self._pending is not None:
                    raise ProbeFailure('guest probe has no unfinished released result')
                value = self._read(deadline)
                self._business(deadline)
                base = set(self.identity) | {'schema', 'sequence', 'state'}
                if value['state'] == 'record' and set(value) == base | {'payload'} and type(value['payload']) is dict:
                    self._pending = value
                    return value['payload']
                if (value['state'] != 'terminal' or set(value) != base | {'success', 'failure'}
                        or type(value['success']) is not bool
                        or value['success'] and value['failure'] is not None
                        or not value['success'] and type(value['failure']) is not str):
                    raise ProbeFailure('guest probe omitted its typed terminal result')
                self.terminal = value
                self._pending = value
                if not value['success']:
                    raise ProbeFailure('the owned guest probe failed')
                return None
        except BaseException as error:
            self.failure = error
            raise

    def acknowledge(self, *, deadline):
        """Release the next publication only after its consumer checked this one."""
        try:
            with operation_scope(deadline, guest=self.guest):
                self._business(deadline)
                if self._pending is None:
                    raise ProbeFailure('guest probe has no pending publication')
                sequence = self._pending['sequence']
                self._pending = None
                self.pipe.write({'ack': sequence, 'allocation': self.allocation}, _Budget(deadline))
        except BaseException as error:
            self.failure = error
            raise

    def finish(self, *, deadline):
        try:
            with operation_scope(deadline, guest=self.guest):
                self._business(deadline)
                if self.terminal is None or not self.terminal['success'] or self._pending is not None:
                    raise ProbeFailure('guest probe has no successful terminal publication')
                while True:
                    deadline.check('guest probe main exit')
                    state = self._snapshot(deadline)
                    self._admit_unit(state)
                    if state.get('MainPID') == '0':
                        self.main_result = {key: state[key] for key in (
                            'ExecMainPID', 'ExecMainCode', 'ExecMainStatus', 'Result')}
                        if (state.get('ExecMainPID') != str(self.identity['pid'])
                                or state.get('ExecMainCode') != '1' or state.get('ExecMainStatus') != '0'
                                or state.get('Result') != 'success'):
                            raise ProbeFailure('guest probe main exited without a successful service result')
                        if state.get('retained_birth') != self.identity['start_ticks'] and not state['populated']:
                            return
                    sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                              clock=deadline.clock, deadline=deadline)
        except BaseException as error:
            self.failure = error
            raise

    def _control(self, operation, deadline, group=None):
        request = {'unit': self.unit, 'invocation': self.custody['invocation'],
                   'operation': operation, 'seconds': deadline.remaining, 'group': group}
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh('sudo -n python3 -c ' + shlex.quote(CGROUP_CONTROL)
                                   + ' ' + shlex.quote(json.dumps(request)))
        value = json.loads(result.stdout)
        if (type(value) is not dict or set(value) != {'operation', 'group', 'completed'}
                or value['operation'] != operation or value['completed'] is not True
                or type(value['group']) is not list or len(value['group']) != 2
                or any(type(item) is not int or item < 0 for item in value['group'])
                or group is not None and value['group'] != group):
            raise ProbeFailure('guest probe cgroup control lost its exact receipt')
        return value['group']

    def _force(self, deadline):
        # Freeze acknowledgement closes the birth set before the host retains
        # it. A lost kill reply cannot erase that already observed set.
        group = None
        try:
            group = self._control('freeze', deadline)
            state = self._snapshot(deadline)
            self._admit_unit(state)
            if not state['populated']:
                self._control('thaw', deadline, group)
                return
            if not state['members']:
                raise ProbeFailure('the frozen live cgroup omitted its process births')
            self._control('kill', deadline, group)
            self.forced_retirement = ProbeKillReceipt(
                self.allocation, self.custody['invocation'], tuple(group),
                tuple(sorted(tuple(pair) for pair in state['members'])))
        except BaseException as error:
            try:
                self._control('thaw', deadline, group)
            except BaseException as cleanup:
                error.add_note('guest probe thaw also failed: ' + type(cleanup).__name__)
            raise

    def _is_retired(self, state):
        present = self._admit_unit(state, absent=True)
        return (not state['populated'] and not state['remaining']
                and (self.custody is None or self.custody['start_ticks'] is None
                     or state.get('retained_birth') != self.custody['start_ticks'])
                and (not present or state.get('MainPID') == '0'
                     and state.get('ActiveState') in {'inactive', 'failed'}
                     and state.get('SubState') in {'dead', 'failed'}))

    def _wait_retired(self, deadline):
        while True:
            deadline.check('guest probe whole-scope retirement')
            state = self._snapshot(deadline)
            if self._is_retired(state):
                return state
            sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                      clock=deadline.clock, deadline=deadline)

    def retire(self, *, deadline, force=False):
        """
        Revokes startup, finishes scope, reaps SSH, then re-observes; resuming uncertain
        cancellation never replays release, payload, or business records.
        Leaves the tombstone in the disposable guest so delayed registration/start cannot reopen the
        unit.
        """
        if self.retired:
            return
        failures = []
        final_state = None
        ssh_status = None
        try:
            remote = deadline.cap(deadline.remaining / 2, dilate=False)
            if self._registration_attempted:
                self._registration('revoke', remote)
            if self.dispatched:
                with operation_scope(remote, guest=self.guest):
                    state = self._snapshot(remote)
                    present = self._admit_unit(state, absent=True)
                    if present:
                        if force and state['populated']:
                            self._force(remote)
                        # Stop is deliberately resumable cleanup even if its
                        # earlier reply was lost. It cannot restart the unit.
                        result = self.guest.ssh('sudo -n systemctl stop --no-block '
                                               + shlex.quote(self.unit), check=False)
                        if result.returncode:
                            raise ProbeFailure('guest probe service stop failed')
                        grace = remote.cap(remote.remaining / 2, dilate=False)
                        try:
                            self._wait_retired(grace)
                        except (OperationExpired, GuestCommandExpired) as error:
                            # Only timeout-caused GuestCommandExpired (subprocess.TimeoutExpired
                            # __cause__) or OperationExpired means grace elapsed and may escalate;
                            # other errors re-raise.
                            if (isinstance(error, GuestCommandExpired)
                                    and not isinstance(error.__cause__, subprocess.TimeoutExpired)):
                                raise
                            current = self._snapshot(remote)
                            self._admit_unit(current, absent=True)
                            if current['populated']:
                                self._force(remote)
                            self._wait_retired(remote)
        except BaseException as error:
            failures.append(error)
        finally:
            if self.process is not None:
                for stream in (self.process.stdin, self.process.stdout):
                    if stream is not None:
                        try:
                            stream.close()
                        except BaseException as error:
                            failures.append(error)
                local = deadline.cap(deadline.remaining / 2, dilate=False)
                for action, fraction in ((None, .5), ('terminate', .5), ('kill', 1)):
                    if action is not None:
                        try:
                            getattr(self.process, action)()
                        except ProcessLookupError:
                            pass
                        except BaseException as error:
                            failures.append(error)
                    try:
                        ssh_status = self.process.wait(timeout=local.remaining * fraction)
                        break
                    except subprocess.TimeoutExpired as error:
                        if action == 'kill':
                            failures.append(error)
                    except BaseException as error:
                        failures.append(error)
            # This observation follows creator/SSH retirement. The negative
            # condition prevents a queued late start from creating new work.
            if self._registration_attempted:
                try:
                    final_state = self._wait_retired(deadline)
                except BaseException as error:
                    failures.append(error)
            if self.diagnostic is not None:
                try:
                    self.diagnostic.close()
                except BaseException as error:
                    failures.append(error)
        if failures:
            for error in failures[1:]:
                failures[0].add_note('another guest probe cleanup failed: ' + type(error).__name__)
            if self.failure is not None:
                self.failure.add_note('guest probe cleanup also failed: ' + str(failures[0]))
            raise failures[0]
        self.retirement = {'allocation': self.allocation, 'custody': self.custody,
                           'main_result': self.main_result, 'ssh_status': ssh_status,
                           'unit_state': final_state,
                           'force': asdict(self.forced_retirement) if self.forced_retirement else None}
        self.retired = True

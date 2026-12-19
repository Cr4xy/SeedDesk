"""Disposable-guest qualification controls for the LED fixture's process owner, exercising systemd
and cgroup boundaries that native pipe/state-machine tests cannot cover, under the existing LED
budget.
"""
from __future__ import annotations

import json
import shlex

from .guest_probe_process import GuestProbeProcess, ProbeFailure
from .operation import operation_scope
from .scheduling import DelayLane, sleep_for


CONTROL_NAMES = ('lost_registration', 'delayed_creation', 'persistent_eof',
                 'abrupt_payload', 'false_success')


DELAYED_CREATOR = r'''
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import time

request = json.loads(sys.argv[1])
end = time.monotonic() + request['seconds']
def remaining():
    value = end - time.monotonic()
    if value <= 0:
        raise TimeoutError('delayed creator guard expired')
    return value
print(json.dumps({'creation_held': True}), flush=True)
while True:
    readable, _, _ = select.select([0], [], [], remaining())
    if readable and not os.read(0, 1):
        break
directory = Path(request['directory'])
if not (directory / 'cancelled').is_file() or (directory / 'permit').exists():
    raise RuntimeError('the creator was released before cancellation')
result = subprocess.run(request['command'], stdout=subprocess.DEVNULL,
                        timeout=remaining())
staged = directory / 'creator-result.partial'
staged.write_text(json.dumps({'completed': True, 'status': result.returncode}))
staged.replace(directory / 'creator-result')
raise SystemExit(result.returncode)
'''


FORKED_PAYLOAD = r'''
import json
import os
import select
import signal
import sys

def identity(pid):
    with open(f'/proc/{pid}/stat') as stream:
        ticks = int(stream.read().rsplit(')', 1)[1].split()[19])
    return [pid, ticks]
reader, writer = os.pipe()
child = os.fork()
if child == 0:
    os.close(reader)
    os.setsid()
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.write(writer, json.dumps(identity(os.getpid())).encode())
    os.close(writer)
    select.select([], [], [])
    raise AssertionError('a held child resumed without a fault')
os.close(writer)
try:
    detached = json.loads(os.read(reader, 4096))
finally:
    os.close(reader)
publish({'kind': 'held_descendants', 'payload': identity(os.getpid()), 'detached': detached})
if sys.argv[1] == 'abrupt':
    os._exit(19)
select.select([], [], [])
raise AssertionError('a persistent payload resumed without a fault')
'''


ALLOCATION_STATE = r'''
import json
from pathlib import Path
import sys

directory = Path(sys.argv[1])
result = directory / 'creator-result'
print(json.dumps({'cancelled': (directory / 'cancelled').is_file(),
                  'permit': (directory / 'permit').exists(),
                  'unit_entered': (directory / 'unit-entered').exists(),
                  'creator': json.loads(result.read_text()) if result.exists() else None}))
'''


class LostRegistration(ProbeFailure):
    pass


class LostRegistrationProbe(GuestProbeProcess):
    def _registration(self, operation, deadline):
        super()._registration(operation, deadline)
        if operation == 'register':
            raise LostRegistration('controlled loss of the registration reply')


class DelayedCreationProbe(GuestProbeProcess):
    def __init__(self, *args, creator_guard, **kwargs):
        super().__init__(*args, **kwargs)
        self.creator_guard = creator_guard

    def _open_channel(self, command):
        command = list(command)
        # A durable entry witness distinguishes a skipped start from a wrapper
        # which ran and then noticed EOF. The fixture owns this private path.
        command[-2] = ('from pathlib import Path\nPath(' + repr(self.directory + '/unit-entered')
                       + ').touch()\n' + command[-2])
        request = {'command': command, 'directory': self.directory,
                   'seconds': self.creator_guard.remaining}
        return super()._open_channel(['sudo', '-n', 'python3', '-u', '-c',
                                     DELAYED_CREATOR, json.dumps(request)])


def allocation_state(owner, deadline):
    with operation_scope(deadline, guest=owner.guest):
        result = owner.guest.ssh('sudo -n python3 -c ' + shlex.quote(ALLOCATION_STATE)
                                + ' ' + shlex.quote(owner.directory))
    value = json.loads(result.stdout)
    if (type(value) is not dict or set(value) != {'cancelled', 'permit', 'unit_entered', 'creator'}
            or any(type(value[key]) is not bool for key in ('cancelled', 'permit', 'unit_entered'))):
        raise AssertionError('probe qualification lost its allocation state')
    return value


def require_cancelled(owner, deadline):
    state = allocation_state(owner, deadline)
    if not state['cancelled'] or state['permit']:
        raise AssertionError('the cancelled probe allocation can start again')
    return state


def admit_descendants(owner, deadline):
    value = owner.read(deadline=deadline)
    if (type(value) is not dict or set(value) != {'kind', 'payload', 'detached'}
            or value['kind'] != 'held_descendants'
            or any(type(value[key]) is not list or len(value[key]) != 2
                   or any(type(item) is not int or item <= 0 for item in value[key])
                   for key in ('payload', 'detached'))):
        raise AssertionError('the fault did not retain its exact descendant births')
    births = [value['payload'], value['detached']]
    state = owner._snapshot(deadline)
    owner._admit_unit(state)
    if (births[0] == births[1] or any(pair[0] == owner.custody['pid'] for pair in births)
            or not all(pair in state['members'] for pair in births)):
        raise AssertionError('the held descendants do not belong to the admitted cgroup')
    owner.acknowledge(deadline=deadline)
    return births


def await_main_status(owner, expected, deadline):
    while True:
        deadline.check('observing the original probe main outcome')
        state = owner._snapshot(deadline)
        owner._admit_unit(state)
        if state['MainPID'] == '0':
            result = {key: state[key] for key in ('ExecMainPID', 'ExecMainCode', 'ExecMainStatus', 'Result')}
            if (result['ExecMainPID'] != str(owner.custody['pid']) or result['ExecMainCode'] != '1'
                    or result['ExecMainStatus'] != str(expected) or result['Result'] != 'exit-code'):
                raise AssertionError('the original probe main outcome was not retained')
            owner.main_result = result
            return result
        sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                  clock=deadline.clock, deadline=deadline)


def qualify_probe_processes(guest, owners, *, deadline):
    """Keep faults explicit and cleanup independent of each shorter action."""
    witnesses = []
    for index, name in enumerate(CONTROL_NAMES):
        case = deadline.cap(deadline.remaining / (len(CONTROL_NAMES) - index), dilate=False)
        action = case.cap(case.remaining / 2, dilate=False)
        options = dict(guest=guest, session=None, source='pass', argv=(), lifetime=None)
        if name == 'lost_registration':
            owner = LostRegistrationProbe(**options)
        elif name == 'delayed_creation':
            owner = DelayedCreationProbe(**options, creator_guard=case)
        else:
            if name in ('persistent_eof', 'abrupt_payload'):
                options.update(source=FORKED_PAYLOAD, argv=('abrupt' if name == 'abrupt_payload' else 'hold',))
            elif name == 'false_success':
                options.update(source='import atexit, os; atexit.register(lambda: os._exit(23))')
            owner = GuestProbeProcess(**options)
        # Custody precedes every attempted registration/creation, including the
        # deliberate missing first reply. Runner cleanup keeps this same owner.
        owners.append(owner)
        witness = {'name': name, 'allocation': owner.allocation}
        original = None
        try:
            if name == 'lost_registration':
                try:
                    owner.start(deadline=action)
                except LostRegistration:
                    pass
                else:
                    raise AssertionError('the registration-reply fault was not reached')
                if owner.dispatched:
                    raise AssertionError('a lost registration reply dispatched the probe')
            elif name == 'delayed_creation':
                try:
                    owner.start(deadline=action)
                except ProbeFailure:
                    if not owner.dispatched or owner.released or owner.identity is not None:
                        raise AssertionError('the delayed creator did not lose its first held reply')
                else:
                    raise AssertionError('the delayed creator unexpectedly admitted its payload')
            else:
                owner.start(deadline=action)
                witness['main'] = dict(owner.custody)
                if name in ('persistent_eof', 'abrupt_payload'):
                    witness['descendants'] = admit_descendants(owner, action)
                    if name == 'persistent_eof':
                        owner.process.stdin.close()
                        # Prove EOF retirement BEFORE any explicit stop/kill.
                        state = owner._wait_retired(action)
                        require_cancelled(owner, action)
                        witness['eof_retired'] = not state['populated'] and not state['remaining']
                    else:
                        witness['main_result'] = await_main_status(owner, 19, action)
                else:
                    if owner.read(deadline=action) is not None:
                        raise AssertionError('the false-success control did not publish its terminal result')
                    owner.acknowledge(deadline=action)
                    try:
                        owner.finish(deadline=action)
                    except ProbeFailure:
                        expected = {'ExecMainPID': str(owner.custody['pid']), 'ExecMainCode': '1',
                                    'ExecMainStatus': '23', 'Result': 'exit-code'}
                        if owner.main_result != expected:
                            raise AssertionError('a false terminal result hid the original main failure')
                    else:
                        raise AssertionError('a successful publication hid the nonzero main result')
                    witness['main_result'] = owner.main_result
        except BaseException as error:
            original = error
            raise
        finally:
            try:
                owner.retire(deadline=case, force=name == 'abrupt_payload')
            except BaseException as cleanup:
                if original is None:
                    raise
                original.add_note('probe qualification cleanup also failed: ' + str(cleanup))
        state = require_cancelled(owner, case)
        if name == 'abrupt_payload':
            receipt = owner.forced_retirement
            if (receipt is None or not owner.retired or receipt.allocation != owner.allocation
                    or receipt.invocation != owner.custody['invocation']
                    or tuple(witness['descendants'][1]) not in receipt.members):
                raise AssertionError('the live detached child was not in the acknowledged frozen kill')
        if name == 'delayed_creation' and (state['unit_entered']
                or state['creator'] != {'completed': True, 'status': 0}
                or owner.retirement['ssh_status'] != 0):
            raise AssertionError('a cancelled delayed creation was not positively skipped and reaped')
        witness['retirement'] = owner.retirement
        witnesses.append(witness)
        print('guest_probe_qualification ' + json.dumps(witness), flush=True)
    return witnesses

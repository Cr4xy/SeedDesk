"""Owns the disposable session, uinput setup, guest EVIOCGLED probe, artifact, and bounded stop.
Covers only kernel quirks beyond headless keyboards.rs: EV_LED arrival race drops and real
chvt/libseat VT return cleanup.
"""
from __future__ import annotations

import json
import shlex
import uuid

from .configuration import HOST_DESKTOP_TTY, HOST_DESKTOP_VT
from .experiment_binding import ExperimentBinding
from .fixture_backend import await_value, raise_cleanup_failures
from .guest_probe_process import GuestProbeProcess
from .keyboard_leds_probe_qualification import qualify_probe_processes
from .launch import launch_command
from .operation import StaleObservation, operation_scope
from .scheduling import DelayLane, sleep_for
from .visual_constants import TRUSTED_CONTROLLER_PATH


# Runs in-guest using EVIOCGLED (independent of compositor state); takes away VT and remaining
# budget on argv since harness constants are absent in-guest. All waits and commands share that
# budget rather than fixed timeouts so disk-starved journal reads do not false-fail.
KEYBOARD_LED_PROBE = r'''
import json
import os
import select
import subprocess
import sys
import time
from contextlib import ExitStack

from evdev import UInput, ecodes

DEADLINE = time.monotonic() + float(sys.argv[2])
SESSION = json.loads(sys.argv[3])
ALLOCATION = sys.argv[4]


def remaining():
    return max(0.0, DEADLINE - time.monotonic())


def wait_for(description, predicate):
    while True:
        if remaining() <= 0.0:
            raise AssertionError(description)
        try:
            matched = predicate()
            if matched and remaining() > 0.0:
                return matched
        except subprocess.TimeoutExpired:
            pass
        if remaining() <= 0.0:
            raise AssertionError(description)
        select.select([], [], [], min(0.05, remaining()))


def birth(pid):
    with open(f'/proc/{pid}/stat') as stream:
        return int(stream.read().rsplit(')', 1)[1].split()[19])


def check_session():
    if birth(SESSION['pid']) != SESSION['start_ticks']:
        raise AssertionError('the LED probe broker birth changed')


class Journal:
    """A synchronized cursor, one guest boot and one checked broker birth."""
    def __init__(self):
        self.cursor = None
        self.serial = 0
        self.records = []
        self.seat = None
        self.seat_serial = 0
        self.arrivals = {}

    def command(self):
        return ['journalctl', '-t', 'seeddesk', '-b', '-o', 'json', '--no-pager',
                '_BOOT_ID=' + SESSION['boot'], '_PID=' + str(SESSION['pid'])]

    def decode(self, text):
        records = []
        for line in text.splitlines():
            envelope = json.loads(line)
            if (type(envelope) is not dict or type(envelope.get('__CURSOR')) is not str
                    or not envelope['__CURSOR']
                    or envelope.get('_PID') != str(SESSION['pid'])
                    or envelope.get('_BOOT_ID') != SESSION['boot']):
                raise AssertionError('foreign or malformed LED journal record')
            payload = envelope.get('MESSAGE')
            if type(payload) is not str:
                raise AssertionError('malformed LED journal message')
            # Libraries such as libinput also write plain stderr under this
            # exact broker identity. Consume their cursor, but only a decoded
            # structured event can supply readiness or lock-state evidence.
            if payload.lstrip().startswith(('{', '[')):
                message = json.loads(payload)
                if type(message) is not dict:
                    raise AssertionError('malformed LED journal event')
                fields = message.get('fields', message)
            else:
                fields = {}
            if type(fields) is not dict:
                raise AssertionError('malformed LED journal event')
            records.append((envelope['__CURSOR'], fields))
        return records

    def arm(self):
        check_session()
        subprocess.check_output(['journalctl', '--sync'], timeout=max(remaining(), 0.001))
        records = self.decode(subprocess.check_output(
            self.command() + ['-n', '1'], text=True, timeout=max(remaining(), 0.001)))
        check_session()
        if len(records) != 1:
            raise AssertionError('the LED probe has no broker journal baseline')
        self.cursor = records[0][0]

    def read(self):
        if self.cursor is None:
            raise AssertionError('the LED journal was not armed')
        check_session()
        records = self.decode(subprocess.check_output(
            self.command() + ['--after-cursor=' + self.cursor],
            text=True, timeout=max(remaining(), 0.001)))
        check_session()
        cursors = [cursor for cursor, _fields in records]
        if self.cursor in cursors or len(cursors) != len(set(cursors)):
            raise AssertionError('the LED journal repeated its cursor')
        current = []
        for cursor, fields in records:
            self.cursor = cursor
            self.serial += 1
            if fields.get('event') == 'keyboard_leds_changed':
                if any(type(fields.get(name)) is not bool for name in LED_NAMES.values()):
                    raise AssertionError('the seat omitted its lock state')
                self.seat = {name for name in LED_NAMES.values() if fields[name]}
                self.seat_serial = self.serial
            if fields.get('event') == 'input_device_added':
                self.arrivals[fields.get('name')] = self.serial
            current.append((self.serial, fields))
        self.records = current
        return current


LED_NAMES = {ecodes.LED_CAPSL: 'caps', ecodes.LED_NUML: 'num', ecodes.LED_SCROLLL: 'scroll'}
JOURNAL = Journal()
DEVICES = {}
STAGES = []


def journal():
    return JOURNAL.read()


def fence():
    # Synchronize prior committed records before the one dispatch. Read-only
    # observation may repeat; a missing outcome never repeats the mutation.
    subprocess.check_output(['journalctl', '--sync'], timeout=max(remaining(), 0.001))
    journal()
    return JOURNAL.serial


def add_keyboard(stack, number):
    fence()
    name = f'SeedDesk VM LED {ALLOCATION} {number}'
    keyboard = stack.enter_context(UInput(
        {ecodes.EV_KEY: list(range(1, 128)),
         ecodes.EV_LED: [ecodes.LED_CAPSL, ecodes.LED_NUML, ecodes.LED_SCROLLL]},
        name=name,
    ))
    DEVICES[id(keyboard)] = {'slot': number, **kernel_binding(keyboard)}
    wait_for('libinput did not discover the allocated LED keyboard', lambda: any(
        fields.get('event') == 'input_device_added' and fields.get('name') == name
        for _serial, fields in journal()))
    publish({'kind': 'device_ready', **DEVICES[id(keyboard)]})
    return keyboard


def kernel_binding(keyboard):
    device = os.fstat(keyboard.device.fd).st_rdev
    parent = os.path.basename(os.path.dirname(os.path.realpath(
        f'/sys/dev/char/{os.major(device)}:{os.minor(device)}')))
    suffix = parent.removeprefix('input')
    if not parent.startswith('input') or not suffix.isascii() or not suffix.isdecimal():
        raise AssertionError('the LED keyboard has no kernel allocation')
    return {'kernel_device': device, 'kernel_input_id': int(suffix)}


def resumed_keyboards(keyboards, after):
    journal()
    for keyboard in keyboards:
        device = DEVICES[id(keyboard)]
        if kernel_binding(keyboard) != {key: device[key] for key in ('kernel_device', 'kernel_input_id')}:
            raise AssertionError('the LED keyboard kernel allocation changed')
        name = f'SeedDesk VM LED {ALLOCATION} ' + str(device['slot'])
        if JOURNAL.arrivals.get(name, 0) <= after:
            return False
    return True


def seat_leds():
    journal()
    return JOURNAL.seat


def expect(keyboards, leds, stage, seat=True, after=None):
    observed_seat = None
    def seat_matches():
        nonlocal observed_seat
        observed_seat = seat_leds()
        return observed_seat == wanted and (after is None or JOURNAL.seat_serial > after)
    if seat:
        wanted = {LED_NAMES[led] for led in leds}
        wait_for(f'{stage}: the seat never recorded lock state {sorted(wanted)}', seat_matches)
    observed = []
    timeline = []
    def matches():
        # Each observation is a new EVIOCGLED, never an attempted-write log.
        observed[:] = [sorted(keyboard.device.leds()) for keyboard in keyboards]
        if not timeline or timeline[-1]['actual'] != observed:
            if len(timeline) == 64:
                raise AssertionError('LED readback changed too often for the bounded evidence')
            timeline.append({'actual': [list(value) for value in observed],
                             'monotonic_ns': time.monotonic_ns()})
        return all(set(state) == leds for state in observed)
    passed = False
    try:
        wait_for(f'{stage}: keyboard LEDs did not become {sorted(leds)}', matches)
        passed = True
        STAGES.append(stage)
    finally:
        publish({'kind': 'readback', 'stage': stage,
                 'expected': sorted(leds), 'actual': observed, 'passed': passed,
                 'seat': sorted(observed_seat) if observed_seat is not None else None,
                 'timeline': timeline})


def press(keyboard, key):
    keyboard.write(ecodes.EV_KEY, key, 1)
    keyboard.syn()
    keyboard.write(ecodes.EV_KEY, key, 0)
    keyboard.syn()


with ExitStack() as stack:
    JOURNAL.arm()
    first = add_keyboard(stack, 1)
    expect([first], set(), 'initial state', seat=False)
    before = fence()
    press(first, ecodes.KEY_CAPSLOCK)
    expect([first], {ecodes.LED_CAPSL}, 'Caps Lock on', after=before)

    second = add_keyboard(stack, 2)
    expect([first, second], {ecodes.LED_CAPSL}, 'keyboard connected while locked')

    before = fence()
    subprocess.run(['chvt', sys.argv[1]], check=True, timeout=max(remaining(), 0.001))
    wait_for('SeedDesk did not suspend its input devices', lambda: any(
        serial > before and fields.get('event') == 'session_paused'
        for serial, fields in journal()))
    for keyboard in [first, second]:
        keyboard.device.set_led(ecodes.LED_CAPSL, 0)
        keyboard.device.set_led(ecodes.LED_NUML, 1)
        keyboard.device.set_led(ecodes.LED_SCROLLL, 1)
    expect([first, second], {ecodes.LED_NUML, ecodes.LED_SCROLLL}, 'other VT indicators', seat=False)
    before = fence()
    # The business return must finish on its action budget. If any stage
    # fails, the fixture restores the VT on the runner's independent cleanup
    # deadline, preserving this failure even when the action has expired.
    subprocess.run(['chvt', '9'], check=True, timeout=max(remaining(), 0.001))
    wait_for('SeedDesk did not reactivate its session', lambda: any(
        serial > before and fields.get('event') == 'session_activated'
        for serial, fields in journal()))
    wait_for('libinput did not reopen both retained LED keyboards',
             lambda: resumed_keyboards([first, second], before))
    publish({'kind': 'devices_reopened', 'devices': list(DEVICES.values())})
    expect([first, second], {ecodes.LED_CAPSL}, 'indicators restored on VT return')
    before = fence()
    press(second, ecodes.KEY_CAPSLOCK)
    expect([first, second], set(), 'all indicators cleared', after=before)

wait_for('the LED keyboards did not disappear after close', lambda: all(
    not os.path.exists('/sys/class/input/input' + str(device['kernel_input_id']))
    for device in DEVICES.values()))
check_session()
publish({'kind': 'devices_retired', 'devices': list(DEVICES.values())})
publish({'kind': 'complete', 'session': SESSION, 'stages': STAGES})
'''


def probe_budget(kill_after: float) -> str:
    """Returns 90% of kill_after so the guest probe times out and reports its stalled stage before
    the owned unit's lifetime guard kills it.
    """
    return f"{kill_after * 0.9:.3f}"


LED_STAGES = (
    ("initial state", [], None, 1),
    ("Caps Lock on", [1], ["caps"], 1),
    ("keyboard connected while locked", [1], ["caps"], 2),
    ("other VT indicators", [0, 2], None, 2),
    ("indicators restored on VT return", [1], ["caps"], 2),
    ("all indicators cleared", [], [], 2),
)


class KeyboardLedEvidence:
    """Validate the whole probe result; a zero exit or partial stream cannot pass."""

    def __init__(self, session):
        self.session = session
        self.devices = []
        self.stages = []
        self.reopened = False
        self.retired = False
        self.complete = False

    def accept(self, value):
        if self.complete or type(value) is not dict:
            raise ValueError("unexpected evidence after LED probe completion")
        kind = value.get("kind")
        if kind == "device_ready":
            slot = len(self.devices) + 1
            if (set(value) != {"kind", "slot", "kernel_device", "kernel_input_id"}
                    or type(value["slot"]) is not int or value["slot"] != slot or slot > 2
                    or len(self.stages) != (0 if slot == 1 else 2)
                    or type(value["kernel_device"]) is not int or value["kernel_device"] <= 0
                    or type(value["kernel_input_id"]) is not int or value["kernel_input_id"] < 0
                    or any(device["kernel_device"] == value["kernel_device"]
                           or device["kernel_input_id"] == value["kernel_input_id"] for device in self.devices)):
                raise ValueError("the LED probe did not identify two fresh kernel keyboards")
            self.devices.append({key: value[key] for key in ("slot", "kernel_device", "kernel_input_id")})
        elif kind == "readback":
            if len(self.stages) >= len(LED_STAGES):
                raise ValueError("the LED probe repeated a readback stage")
            stage, expected, seat, keyboards = LED_STAGES[len(self.stages)]
            if (set(value) != {"kind", "stage", "expected", "actual", "passed", "seat", "timeline"}
                    or value["stage"] != stage or value["expected"] != expected or value["seat"] != seat
                    or len(self.devices) != keyboards or value["passed"] is not True
                    or value["actual"] != [expected] * keyboards
                    or len(self.stages) >= 4 and not self.reopened):
                raise ValueError("the LED probe omitted or failed its exact kernel readback")
            timeline = value["timeline"]
            if (type(timeline) is not list or not 1 <= len(timeline) <= 64
                    or any(type(row) is not dict or set(row) != {"actual", "monotonic_ns"}
                           or type(row["monotonic_ns"]) is not int or row["monotonic_ns"] < 0
                           or type(row["actual"]) is not list or len(row["actual"]) != keyboards
                           or any(type(lights) is not list
                                  or any(type(light) is not int or light not in (0, 1, 2) for light in lights)
                                  or lights != sorted(set(lights))
                                  for lights in row["actual"]) for row in timeline)
                    or any(earlier["monotonic_ns"] > later["monotonic_ns"]
                           for earlier, later in zip(timeline, timeline[1:]))
                    or timeline[-1]["actual"] != value["actual"]):
                raise ValueError("the LED probe has no fresh kernel readback timeline")
            self.stages.append(stage)
        elif kind in {"devices_reopened", "devices_retired"}:
            flag = "reopened" if kind == "devices_reopened" else "retired"
            expected_count = 4 if flag == "reopened" else len(LED_STAGES)
            if (set(value) != {"kind", "devices"} or value["devices"] != self.devices
                    or len(self.devices) != 2 or len(self.stages) != expected_count or getattr(self, flag)):
                raise ValueError("the LED probe changed or omitted its device lifecycle")
            setattr(self, flag, True)
        elif kind == "complete":
            if (set(value) != {"kind", "session", "stages"} or value["session"] != self.session
                    or value["stages"] != self.stages or len(self.stages) != len(LED_STAGES)
                    or not self.reopened or not self.retired):
                raise ValueError("the LED probe completed without its full retained witness")
            self.complete = True
        else:
            raise ValueError("the LED probe published an unknown result")


SESSION_STATE = r'''
import errno
import json
from pathlib import Path
import subprocess
import sys

value = dict(line.split('=', 1) for line in subprocess.check_output(
    ['/opt/seeddesk/account-session', 'show', '-p', 'MainPID', '-p', 'InvocationID',
     '-p', 'ActiveState', '-p', 'SubState'], text=True, timeout=float(sys.argv[1])).splitlines())
def birth(pid):
    if not pid:
        return None
    try:
        with open(f'/proc/{pid}/stat') as stream:
            return int(stream.read().rsplit(')', 1)[1].split()[19])
    except OSError as error:
        if error.errno not in (errno.ENOENT, errno.ESRCH):
            raise
        return None
pid = int(value['MainPID'])
print(json.dumps({'pid': pid, 'start_ticks': birth(pid), 'invocation': value['InvocationID'],
                  'boot': Path('/proc/sys/kernel/random/boot_id').read_text().strip().replace('-', ''),
                  'active': value['ActiveState'], 'state': value['SubState'],
                  'retained_birth': birth(int(sys.argv[2])),
                  'active_vt': Path('/sys/class/tty/tty0/active').read_text().strip()}))
'''


LED_DEVICES = r'''
import json
from pathlib import Path
import sys

prefix = 'SeedDesk VM LED ' + sys.argv[1] + ' '
remaining = []
for entry in Path('/sys/class/input').glob('input*'):
    try:
        name = (entry / 'name').read_text().strip()
    except FileNotFoundError:
        continue
    if name.startswith(prefix):
        remaining.append(entry.name)
        if len(remaining) > 2:
            raise RuntimeError('the LED allocation has unexpected devices')
print(json.dumps(remaining))
'''


def await_led_devices_retired(guest, allocation, deadline):
    """Observe after scope retirement, including a lost first device receipt."""
    def retired():
        with operation_scope(deadline, guest=guest):
            result = guest.ssh('python3 -c ' + shlex.quote(LED_DEVICES) + ' ' + shlex.quote(allocation))
        remaining = json.loads(result.stdout)
        if (type(remaining) is not list or len(remaining) > 2
                or any(type(value) is not str or not value.startswith('input')
                       or not value[5:].isascii() or not value[5:].isdecimal() for value in remaining)):
            raise ValueError('the LED allocation returned malformed device retirement')
        return True if not remaining else None
    await_value(
        deadline, 'the allocated LED keyboards did not retire', retired,
        interval=0.05, lane=DelayLane.NAVIGATION, check_after=False,
        cap_interval=True, clock=deadline.clock, sleep=sleep_for,
    )


def session_state(guest, deadline, retained=None):
    """Read the unit and real process birth; a reusable PID is never enough."""
    with operation_scope(deadline, guest=guest):
        result = guest.ssh("python3 -c " + shlex.quote(SESSION_STATE)
                           + " " + shlex.quote(str(deadline.remaining))
                           + " " + str(retained['pid'] if retained else 0))
    value = json.loads(result.stdout)
    if (type(value) is not dict or set(value) != {
            "pid", "start_ticks", "invocation", "boot", "active", "state", "retained_birth", "active_vt"}
            or type(value["pid"]) is not int or value["pid"] < 0
            or value["start_ticks"] is not None and (type(value["start_ticks"]) is not int
                                                     or value["start_ticks"] < 0)
            or value["retained_birth"] is not None and (type(value["retained_birth"]) is not int
                                                         or value["retained_birth"] < 0)
            or any(type(value[key]) is not str for key in ("invocation", "boot", "active", "state", "active_vt"))):
        raise ValueError("the LED session omitted its exact unit/process state")
    return value


def session_birth(state):
    if (state["pid"] <= 1 or state["start_ticks"] is None or state["active"] != "active"
            or state["state"] != "running" or len(state["invocation"]) != 32
            or any(character not in "0123456789abcdef" for character in state["invocation"])
            or len(state["boot"]) != 32
            or any(character not in "0123456789abcdef" for character in state["boot"])):
        raise StaleObservation("the LED fixture has no running broker invocation")
    return {key: state[key] for key in ("pid", "start_ticks", "invocation", "boot")}


class GuestKeyboardLedsFixtures:

    def __init__(self, guest, bridge):
        self._guest = guest
        self._bridge = bridge
        self._physical_input_owners = []
        self._session = None
        self._session_launched = False
        self._probe_allocation = None
        self._probe_owners = []
        self._probe_qualification_owners = []

    def qualify_owned_input(self, _parameters, *, deadline):
        from .physical_input import qualify_owned_input

        qualify_owned_input(self._guest, self._physical_input_owners, deadline=deadline)

    def start_desktop(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            initial = session_state(self._guest, deadline)
            if initial["pid"] != 0 or initial["active"] not in {"inactive", "failed"}:
                raise StaleObservation("the LED fixture cannot borrow an existing session")
            self._session_launched = True
            self._guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids))
            self._session = session_birth(session_state(self._guest, deadline))
            self._guest.ssh("sudo modprobe uinput")
            self._bridge.session_restarted()
            self._session["session"] = self._guest.observe_desktop()["session_id"]

    def verify_indicators(self, *, deadline):
        """Probe waits for held-start admission before opening devices; each stage publication is
        validated and retained before ack advances the next stage, with process exit as a separate
        terminal witness.
        """
        with operation_scope(deadline, guest=self._guest) as bound:
            self._check_session(deadline)
            qualify_probe_processes(self._guest, self._probe_qualification_owners,
                deadline=deadline.cap(deadline.remaining / 2, dilate=False))
            self._probe_allocation = uuid.uuid4().hex
            owner = GuestProbeProcess(self._guest, self._session["session"], KEYBOARD_LED_PROBE,
                (str(HOST_DESKTOP_VT), probe_budget(bound.remaining), json.dumps(self._session),
                 self._probe_allocation), allocation=self._probe_allocation, lifetime=deadline)
            self._probe_owners.append(owner)
            evidence = KeyboardLedEvidence(self._session)
            with (self._guest.work / "keyboard-leds.txt").open("w") as artifact:  # atomic-write: exempt evidence streamed as it arrives, kept if the case dies
                owner.start(deadline=deadline)
                while True:
                    value = owner.read(deadline=deadline)
                    if value is None:
                        if not evidence.complete:
                            raise ValueError("the LED probe exited without its full kernel witness")
                        owner.acknowledge(deadline=deadline)
                        break
                    artifact.write(json.dumps({"probe": owner.identity, "evidence": value}) + "\n")
                    artifact.flush()
                    evidence.accept(value)
                    owner.acknowledge(deadline=deadline)
                owner.finish(deadline=deadline)
            self._check_session(deadline)
            print("keyboard_led_witness " + json.dumps({"probe": owner.identity,
                "session": self._session, "stages": evidence.stages,
                "devices": evidence.devices, "reopened": evidence.reopened,
                "devices_retired": evidence.retired}), flush=True)

    def _check_session(self, deadline):
        if self._session is None:
            raise StaleObservation("the LED fixture has no retained broker invocation")
        birth = session_birth(session_state(self._guest, deadline))
        if (any(self._session[key] != value for key, value in birth.items())
                or self._guest.observe_desktop().get("session_id") != self._session["session"]):
            raise StaleObservation("the LED fixture broker session was replaced")

    def retire_dependents(self, *, deadline):
        """Retire every helper even when business input or another cleanup failed."""
        failures = []
        owners = [owner for owner in reversed([
            *self._physical_input_owners, *self._probe_qualification_owners, *self._probe_owners])
            if not isinstance(owner, GuestProbeProcess) or not owner.retired]
        pending = len(owners) + len(self._probe_owners)
        for owner in owners:
            try:
                owner.retire(deadline=deadline.cap(deadline.remaining / pending, dilate=False))
                if isinstance(owner, GuestProbeProcess):
                    print('guest_probe_retirement ' + json.dumps(owner.retirement), flush=True)
            except BaseException as error:
                failures.append(error)
            pending -= 1
        for owner in self._probe_owners:
            try:
                await_led_devices_retired(self._guest, owner.allocation,
                    deadline.cap(deadline.remaining / pending, dilate=False))
                print('keyboard_led_devices_retired ' + json.dumps({'allocation': owner.allocation}), flush=True)
            except BaseException as error:
                failures.append(error)
            pending -= 1
        raise_cleanup_failures(
            failures,
            note_prefix="another input owner failed retirement: ",
            note_format=lambda error: type(error).__name__,
        )

    def restore_resources(self, *, deadline):
        if not self._session_launched:
            return
        with operation_scope(deadline, guest=self._guest):
            state = session_state(self._guest, deadline, self._session)
            if self._session is not None and state["pid"]:
                if any(state[key] != self._session[key] for key in ("pid", "start_ticks", "invocation")):
                    raise StaleObservation("refusing cleanup of a replacement LED session")
            failures = []
            # Neither a failed VT return nor an expired probe budget prevents
            # the separately bounded synchronous controller stop from running.
            if state["pid"]:
                try:
                    with operation_scope(deadline.cap(deadline.remaining / 3, dilate=False),
                                         guest=self._guest):
                        self._guest.ssh("sudo chvt 9")
                except BaseException as error:
                    failures.append(error)
            try:
                result = self._guest.ssh("sudo " + TRUSTED_CONTROLLER_PATH + " stop", check=False)
                if result.returncode != 0:
                    raise RuntimeError("the LED fixture controller stop failed")
                def service_stopped():
                    current = session_state(self._guest, deadline, self._session)
                    if self._session is not None and current["pid"] and any(
                            current[key] != self._session[key] for key in ("pid", "start_ticks", "invocation")):
                        raise StaleObservation("the LED fixture session was replaced during retirement")
                    if (current["pid"] == 0 and current["active"] == "inactive" and current["state"] == "dead"
                            and (self._session is None or current["retained_birth"] != self._session["start_ticks"])
                            and current["active_vt"] == HOST_DESKTOP_TTY):
                        return current
                    return None
                stopped = await_value(
                    deadline, "the LED fixture stop did not finish the service and VT restoration",
                    service_stopped, interval=0.05, lane=DelayLane.NAVIGATION,
                    check_after=False, cap_interval=True, clock=deadline.clock, sleep=sleep_for,
                )
            except BaseException as error:
                failures.append(error)
            raise_cleanup_failures(failures, note_prefix="LED resource restoration also failed: ")
            self._session_launched = False
            print('keyboard_led_session_retired ' + json.dumps({
                'session': self._session, 'terminal': stopped}), flush=True)


def bind_keyboard_leds_experiments(backend):
    from .keyboard_leds_fixtures import KeyboardLedsExperiment, QualifyOwnedInput

    return {KeyboardLedsExperiment.OWNED_INPUT:
            ExperimentBinding(QualifyOwnedInput, backend.qualify_owned_input)}

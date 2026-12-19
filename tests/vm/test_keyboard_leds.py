"""LED-owned regressions for the guest probe using a scripted clock; restores three contracts lost
when clipboard-conversion left the VM layer. Exercises the embedded prelude without evdev,
subprocesses, or wall-clock waits (only the VM reads kernel LED state).
"""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
from process_scope import descendant_scope, subreaper

from vm_acceptance.keyboard_leds_fixture_backend import KEYBOARD_LED_PROBE, probe_budget
from vm_acceptance import keyboard_leds_fixture_backend as leds
from vm_acceptance import keyboard_leds_probe_qualification as qualification
from vm_acceptance.guest_probe_process import GuestProbeProcess, ProbeFailure, REGISTRATION, SNAPSHOT, WRAPPER
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
from physical_input_service import Budget, JsonPipe

SESSION = {"pid": 7, "start_ticks": 17, "invocation": "b" * 32, "boot": "d" * 32, "session": "broker"}
ALLOCATION = "a" * 32


def journal_record(cursor="next", **fields):
    return json.dumps({"__CURSOR": cursor, "_PID": "7",
                       "_BOOT_ID": SESSION["boot"],
                       "MESSAGE": json.dumps({"fields": fields})})


class ManualClock:
    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def advance(self, seconds):
        self.now += seconds

    def select(self, _read, _write, _errors, seconds):
        self.advance(seconds)
        return [], [], []


def probe_helpers(check_output, *, seconds=600):
    clock = ManualClock()
    prelude, _sequence = KEYBOARD_LED_PROBE.split("\nwith ExitStack() as stack:", 1)
    evdev = SimpleNamespace(UInput=object, ecodes=SimpleNamespace(
        LED_CAPSL=1, LED_NUML=0, LED_SCROLLL=2))
    namespace = {"__name__": "keyboard_led_probe",
                 "publish": lambda value: print(json.dumps(value))}
    with mock.patch.dict(sys.modules, {"evdev": evdev}), \
            mock.patch.object(sys, "argv", ["probe", "7", str(seconds), json.dumps(SESSION), ALLOCATION]), \
            mock.patch("time.monotonic", clock.monotonic):
        exec(compile(prelude, "keyboard_led_probe", "exec"), namespace)
    namespace["time"] = SimpleNamespace(monotonic=clock.monotonic,
                                       monotonic_ns=lambda: int(clock.now * 10**9))
    namespace["select"] = SimpleNamespace(select=clock.select)
    namespace["subprocess"] = SimpleNamespace(
        check_output=check_output, TimeoutExpired=subprocess.TimeoutExpired)
    namespace["check_session"] = lambda: None
    namespace["JOURNAL"].cursor = "baseline"
    return namespace, clock


class KeyboardLedProbeBudgetContracts(unittest.TestCase):
    def test_a_journal_read_that_outruns_its_time_is_a_pass_that_saw_nothing_yet(self):
        answers = [subprocess.TimeoutExpired(["journalctl"], 10),
                   journal_record(event="input_device_added", name="allocated")]
        seen = []

        def check_output(command, **kwargs):
            seen.append(kwargs["timeout"])
            answer = answers.pop(0)
            if isinstance(answer, BaseException):
                raise answer
            return answer

        probe, clock = probe_helpers(check_output)
        probe["wait_for"]("libinput did not discover the keyboard", lambda: any(
            fields.get("event") == "input_device_added" for _serial, fields in probe["journal"]()))
        self.assertEqual(answers, [])
        self.assertEqual(seen, [600, 600 - clock.now])
        self.assertGreater(clock.now, 0)

    def test_the_budget_still_ends_a_wait_that_never_sees_its_outcome(self):
        def check_output(command, **kwargs):
            raise subprocess.TimeoutExpired(command, kwargs["timeout"])

        probe, clock = probe_helpers(check_output, seconds=0.2)
        with self.assertRaisesRegex(AssertionError, "the seat never recorded"):
            probe["wait_for"]("the seat never recorded lock state", lambda: probe["journal"]() == "x")
        self.assertEqual(clock.now, 0.2)

    def test_the_guest_program_states_no_budget_of_its_own(self):
        self.assertNotRegex(KEYBOARD_LED_PROBE, r"timeout=\d")
        self.assertNotRegex(KEYBOARD_LED_PROBE, r"time\.monotonic\(\) \+ \d")
        self.assertLess(float(probe_budget(100)), 100)

    def test_a_late_success_is_not_accepted_after_the_operation_expired(self):
        probe, clock = probe_helpers(lambda *_args, **_kwargs: "", seconds=1)

        def late():
            clock.advance(2)
            return True

        with self.assertRaisesRegex(AssertionError, "late lock state"):
            probe["wait_for"]("late lock state", late)

    def test_an_expired_action_does_not_start_another_observation(self):
        probe, clock = probe_helpers(lambda *_args, **_kwargs: "", seconds=1)
        clock.advance(1)
        observe = mock.Mock(return_value=True)
        with self.assertRaisesRegex(AssertionError, "expired"):
            probe["wait_for"]("expired", observe)
        observe.assert_not_called()

    def test_failure_reporting_uses_the_last_observation_without_a_second_read(self):
        probe, clock = probe_helpers(lambda *_args, **_kwargs: "", seconds=1)
        reads = []

        def seat_leds():
            reads.append(clock.now)
            if len(reads) > 1:
                raise RuntimeError("diagnostic read masked the LED failure")
            return {"caps"}

        probe["seat_leds"] = seat_leds

        def leds():
            clock.advance(2)
            return []

        keyboard = SimpleNamespace(device=SimpleNamespace(leds=leds))
        output = io.StringIO()
        with contextlib.redirect_stdout(output), \
                self.assertRaisesRegex(AssertionError, "keyboard LEDs did not become"):
            probe["expect"]([keyboard], {1}, "lost write")
        self.assertEqual(len(reads), 1)
        record = json.loads(output.getvalue())
        self.assertEqual(record["seat"], ["caps"])
        self.assertEqual(record["actual"], [[]])


class KeyboardLedObservationContracts(unittest.TestCase):
    # Retained full-08da4d85 journal.txt:208, immediately before the fresh
    # keyboard arrivals and session_activated event on VT return.
    LIBINPUT_RESUME_MESSAGE = (
        'libinput error: event9  - SeedDesk VM Touchpad: kernel bug: '
        'missing right button, assuming it is a clickpad.')

    def plain_record(self, cursor, message=None):
        value = json.loads(journal_record(cursor))
        value['MESSAGE'] = self.LIBINPUT_RESUME_MESSAGE if message is None else message
        return json.dumps(value)

    def test_libinput_resume_diagnostic_advances_cursor_without_supplying_an_event(self):
        probe, _clock = probe_helpers(lambda *_args, **_kwargs: self.plain_record('libinput'))
        self.assertEqual(probe['journal'](), [(1, {})])
        journal = probe['JOURNAL']
        self.assertEqual(journal.cursor, 'libinput')
        self.assertIsNone(journal.seat)
        self.assertEqual(journal.arrivals, {})
        self.assertEqual(journal.seat_serial, 0)

    def test_resume_batch_keeps_fresh_arrivals_and_activation_after_library_text(self):
        names = [f'SeedDesk VM LED {ALLOCATION} {slot}' for slot in (1, 2)]
        batch = '\n'.join([self.plain_record('libinput'),
            journal_record('first', event='input_device_added', name=names[0]),
            journal_record('second', event='input_device_added', name=names[1]),
            journal_record('activated', event='session_activated')])
        probe, _clock = probe_helpers(lambda *_args, **_kwargs: batch)
        records = probe['journal']()
        self.assertEqual(records[-1], (4, {'event': 'session_activated'}))
        self.assertEqual(probe['JOURNAL'].arrivals, dict(zip(names, (2, 3))))
        self.assertEqual(probe['JOURNAL'].cursor, 'activated')

    def test_plain_baseline_or_event_words_cannot_supply_readiness(self):
        fake = 'library text: {"event":"session_activated","caps":true}'
        records = [b'', self.plain_record('old'), self.plain_record('text', fake)]
        probe, _clock = probe_helpers(lambda *_args, **_kwargs: records.pop(0))
        journal = probe['JOURNAL']
        journal.arm()
        self.assertEqual(journal.cursor, 'old')
        self.assertEqual(journal.serial, 0)
        self.assertEqual(journal.read(), [(1, {})])
        self.assertIsNone(journal.seat)

    def test_library_text_keeps_envelope_cursor_and_structured_payload_checks_strict(self):
        original = json.loads(self.plain_record('next'))
        variants = [{**original, '_PID': '99'},
                    {**original, '_BOOT_ID': 'c' * 32},
                    {**original, '__CURSOR': ''}, {**original, '__CURSOR': 'baseline'}]
        variants.extend({**original, 'MESSAGE': payload}
                        for payload in (None, [], 42, '{', '{"fields":',
                                        '{"fields":[]}', '[]'))
        for record in variants:
            with self.subTest(record=record):
                probe, _clock = probe_helpers(lambda *_args, **_kwargs: json.dumps(record))
                with self.assertRaises((AssertionError, json.JSONDecodeError)):
                    probe['journal']()
                self.assertEqual(probe['JOURNAL'].cursor, 'baseline')
                self.assertEqual(probe['JOURNAL'].serial, 0)

    def test_arming_discards_old_caps_pause_and_same_name_arrival(self):
        records = [b'', journal_record('old', event='input_device_added', name='same'), '']
        probe, _clock = probe_helpers(lambda *_args, **_kwargs: records.pop(0))
        journal = probe['JOURNAL']
        journal.arm()
        self.assertEqual(journal.read(), [])
        self.assertEqual(journal.arrivals, {})
        self.assertIsNone(journal.seat)
        self.assertEqual(journal.serial, 0)

    def test_foreign_pid_and_boot_never_supply_led_evidence(self):
        for field, wrong in (('_PID', '99'), ('_BOOT_ID', 'c' * 32)):
            with self.subTest(field=field):
                record = json.loads(journal_record(event='session_paused'))
                record[field] = wrong
                probe, _clock = probe_helpers(lambda *_args, **_kwargs: json.dumps(record))
                with self.assertRaisesRegex(AssertionError, 'foreign'):
                    probe['journal']()

    def test_timeout_keeps_original_cursor_until_exact_late_result(self):
        commands = []
        def observe(command, **_kwargs):
            commands.append(command)
            if len(commands) == 1:
                raise subprocess.TimeoutExpired(command, 1)
            return journal_record(event='keyboard_leds_changed', caps=True, num=False, scroll=False)
        probe, _clock = probe_helpers(observe)
        probe['wait_for']('late lock', lambda: probe['seat_leds']() == {'caps'})
        self.assertEqual(commands[0], commands[1])
        self.assertIn('--after-cursor=baseline', commands[0])
        self.assertEqual(probe['JOURNAL'].seat_serial, 1)

    def test_duplicate_cursor_and_malformed_lock_values_are_terminal(self):
        for value in (journal_record('baseline', event='session_paused'),
                      journal_record(event='keyboard_leds_changed', caps='true', num=False, scroll=False)):
            with self.subTest(value=value):
                probe, _clock = probe_helpers(lambda *_args, **_kwargs: value)
                with self.assertRaises(AssertionError):
                    probe['journal']()

    def test_vt_reopen_requires_both_fresh_arrivals_and_same_kernel_allocations(self):
        first, second = object(), object()
        rows = {id(first): {'slot': 1, 'kernel_device': 100, 'kernel_input_id': 5},
                id(second): {'slot': 2, 'kernel_device': 101, 'kernel_input_id': 6}}
        records = [journal_record('one', event='input_device_added', name=f'SeedDesk VM LED {ALLOCATION} 1'),
                   journal_record('two', event='input_device_added', name=f'SeedDesk VM LED {ALLOCATION} 2')]
        probe, _clock = probe_helpers(lambda *_args, **_kwargs: records.pop(0))
        probe['DEVICES'] = rows
        probe['kernel_binding'] = lambda keyboard: {key: rows[id(keyboard)][key]
                                                   for key in ('kernel_device', 'kernel_input_id')}
        probe['JOURNAL'].serial = 10
        probe['JOURNAL'].arrivals = {f'SeedDesk VM LED {ALLOCATION} {slot}': 1 for slot in (1, 2)}
        self.assertFalse(probe['resumed_keyboards']([first, second], 10))
        self.assertTrue(probe['resumed_keyboards']([first, second], 10))
        probe['journal'] = lambda: []
        probe['kernel_binding'] = lambda _keyboard: {'kernel_device': 100, 'kernel_input_id': 99}
        with self.assertRaisesRegex(AssertionError, 'allocation changed'):
            probe['resumed_keyboards']([first, second], 10)

    def test_attempted_output_cannot_pass_a_missing_kernel_readback(self):
        probe, clock = probe_helpers(lambda *_args, **_kwargs: '', seconds=.2)
        probe['seat_leds'] = lambda: {'caps'}
        keyboard = SimpleNamespace(device=SimpleNamespace(leds=lambda: []))
        records = []
        probe['publish'] = records.append
        with self.assertRaisesRegex(AssertionError, 'keyboard LEDs did not become'):
            probe['expect']([keyboard], {1}, 'attempted write')
        self.assertFalse(records[0]['passed'])
        self.assertEqual(records[0]['actual'], [[]])
        self.assertEqual(clock.now, .2)


def evidence_records():
    devices = [{'slot': 1, 'kernel_device': 100, 'kernel_input_id': 5},
               {'slot': 2, 'kernel_device': 101, 'kernel_input_id': 6}]
    for index, (stage, expected, seat, keyboards) in enumerate(leds.LED_STAGES):
        if index in (0, 2):
            yield {'kind': 'device_ready', **devices[0 if index == 0 else 1]}
        if index == 4:
            yield {'kind': 'devices_reopened', 'devices': devices}
        yield {'kind': 'readback', 'stage': stage, 'expected': expected,
               'actual': [expected] * keyboards, 'passed': True, 'seat': seat,
               'timeline': [{'actual': [expected] * keyboards, 'monotonic_ns': index}]}
    yield {'kind': 'devices_retired', 'devices': devices}
    yield {'kind': 'complete', 'session': SESSION, 'stages': [row[0] for row in leds.LED_STAGES]}


class KeyboardLedTerminalContracts(unittest.TestCase):
    def test_complete_matrix_requires_kernel_samples_reopen_and_retirement(self):
        evidence = leds.KeyboardLedEvidence(SESSION)
        records = list(evidence_records())
        for record in records[:-1]:
            evidence.accept(record)
            self.assertFalse(evidence.complete)
        evidence.accept(records[-1])
        self.assertTrue(evidence.complete)
        with self.assertRaises(ValueError):
            evidence.accept(records[-1])

    def test_missing_failed_foreign_or_reordered_stage_cannot_complete(self):
        records = list(evidence_records())
        variants = [records[1:], records[:-2] + records[-1:], records[:6] + records[7:],
                    [records[1], records[0], *records[2:]],
                    [*records[:-1], {**records[-1], 'session': {**SESSION, 'start_ticks': 18}}]]
        for field, value in (('passed', False), ('actual', [[]]), ('timeline', [])):
            variant = [dict(row) for row in records]
            variant[2][field] = value
            variants.append(variant)
        for variant in variants:
            with self.subTest(variant=variant):
                evidence = leds.KeyboardLedEvidence(SESSION)
                with self.assertRaises(ValueError):
                    for record in variant:
                        evidence.accept(record)

    def fixture(self):
        commands = []
        guest = SimpleNamespace(ssh=lambda command, **_kwargs: (
            commands.append(command) or SimpleNamespace(returncode=0)),
            observe_desktop=lambda: {'session_id': 'broker'})
        fixture = leds.GuestKeyboardLedsFixtures(guest, None)
        fixture._session = dict(SESSION)
        fixture._session_launched = True
        return fixture, commands

    def patch_sleep(self, clock):
        return mock.patch.object(leds, 'sleep_for',
                                 side_effect=lambda seconds, **_kwargs: clock.advance(seconds))

    def test_failed_vt_recovery_still_stops_and_verifies_the_exact_service(self):
        fixture, commands = self.fixture()
        normal = fixture._guest.ssh
        def ssh(command, **kwargs):
            if command == 'sudo chvt 9':
                commands.append(command)
                raise RuntimeError('VT recovery failed')
            return normal(command, **kwargs)
        fixture._guest.ssh = ssh
        states = [{**SESSION, 'active': 'active', 'state': 'running'},
                  {'pid': 0, 'active': 'inactive', 'state': 'dead',
                   'retained_birth': None, 'active_vt': leds.HOST_DESKTOP_TTY}]
        with mock.patch.object(leds, 'session_state', side_effect=states), \
                self.assertRaisesRegex(RuntimeError, 'VT recovery failed'):
            fixture.restore_resources(deadline=Deadline.after(30))
        self.assertEqual(len(commands), 2)
        self.assertTrue(commands[-1].endswith(' stop'))

    def test_stop_nonzero_or_unfinished_service_cannot_be_cleanup_success(self):
        for status, stopped in ((1, {'pid': 0, 'active': 'inactive', 'state': 'dead'}),
                                (0, {**SESSION, 'active': 'deactivating', 'state': 'stop'})):
            with self.subTest(status=status):
                fixture, _commands = self.fixture()
                fixture._guest.ssh = lambda *_args, **_kwargs: SimpleNamespace(returncode=status)
                clock = ManualClock()
                states = iter([{**SESSION, 'active': 'active', 'state': 'running'}])
                def observe(*_args):
                    clock.advance(.25)
                    return next(states, stopped)
                with mock.patch.object(leds, 'session_state', side_effect=observe), \
                        self.patch_sleep(clock), \
                        self.assertRaises((RuntimeError, OperationExpired)):
                    fixture.restore_resources(deadline=Deadline.after(1, clock=clock, dilate=False))

    def test_delayed_original_birth_reap_and_host_vt_are_both_required(self):
        fixture, commands = self.fixture()
        stopped = {'pid': 0, 'active': 'inactive', 'state': 'dead',
                   'retained_birth': None, 'active_vt': leds.HOST_DESKTOP_TTY}
        states = [{**SESSION, 'active': 'active', 'state': 'running'},
                  {**stopped, 'retained_birth': SESSION['start_ticks']},
                  {**stopped, 'active_vt': 'tty9'}, stopped]
        clock = ManualClock()
        with mock.patch.object(leds, 'session_state', side_effect=states) as read, \
                self.patch_sleep(clock):
            fixture.restore_resources(deadline=Deadline.after(30, clock=clock, dilate=False))
        self.assertEqual(read.call_count, 4)
        self.assertEqual(len(commands), 2)
        self.assertFalse(fixture._session_launched)

    def test_replacement_session_is_not_touched_by_cleanup(self):
        fixture, commands = self.fixture()
        state = {**SESSION, 'start_ticks': 999, 'active': 'active', 'state': 'running'}
        with mock.patch.object(leds, 'session_state', return_value=state), self.assertRaises(StaleObservation):
            fixture.restore_resources(deadline=Deadline.after(30))
        self.assertEqual(commands, [])

    def test_device_cleanup_waits_for_fresh_absence_even_without_a_ready_receipt(self):
        clock = ManualClock()
        guest = SimpleNamespace(ssh=mock.Mock(side_effect=[
            SimpleNamespace(stdout=json.dumps(value)) for value in (['input4'], ['input4'], [])]))
        with self.patch_sleep(clock):
            leds.await_led_devices_retired(guest, ALLOCATION, Deadline.after(30, clock=clock, dilate=False))
        self.assertEqual(guest.ssh.call_count, 3)
        commands = [call.args[0] for call in guest.ssh.call_args_list]
        self.assertTrue(all(command == commands[0] and ALLOCATION in command for command in commands))

    def test_failed_probe_retirement_still_retires_siblings_and_audits_devices(self):
        fixture, _commands = self.fixture()
        first = mock.Mock(allocation='a' * 32)
        second = mock.Mock(allocation='b' * 32)
        second.retire.side_effect = RuntimeError('second probe did not retire')
        physical = mock.Mock()
        retired_control = GuestProbeProcess(fixture._guest, None, 'pass', ())
        retired_control.retired = True
        retired_control.retire = mock.Mock()
        fixture._physical_input_owners = [physical]
        fixture._probe_qualification_owners = [retired_control]
        fixture._probe_owners = [first, second]
        with mock.patch.object(leds, 'await_led_devices_retired') as devices, \
                self.assertRaisesRegex(RuntimeError, 'second probe did not retire'):
            fixture.retire_dependents(deadline=Deadline.after(30))
        first.retire.assert_called_once()
        physical.retire.assert_called_once()
        retired_control.retire.assert_not_called()
        self.assertEqual([call.args[1] for call in devices.call_args_list], [first.allocation, second.allocation])


class GuestProbeWireContracts(unittest.TestCase):
    def setUp(self):
        self.enterContext(subreaper())
        self.enterContext(descendant_scope())

    @staticmethod
    def _cleanup_child(child):
        if child.poll() is None:
            child.kill()
        child.wait(timeout=Deadline.after(30).remaining)
        for stream in (child.stdin, child.stdout, child.stderr):
            stream.close()

    def spawn(self, source, argv=(), *, publication_limit=...):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / 'cgroup.kill').touch()
        (root / 'permit').touch()
        request = {'allocation': ALLOCATION, 'session': None, 'source': source, 'argv': argv,
                   'seconds': None, 'directory': str(root), 'cgroup': str(root)}
        if publication_limit is not ...:
            request['publication_limit'] = publication_limit
        child = subprocess.Popen([sys.executable, '-u', '-c', WRAPPER, json.dumps(request)],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 env={**os.environ, 'SEEDDESK_VM_PROBE_ALLOCATION': ALLOCATION,
                                      'INVOCATION_ID': SESSION['invocation']})
        self.addCleanup(GuestProbeWireContracts._cleanup_child, child)
        return child, JsonPipe(child.stdout.fileno(), child.stdin.fileno()), Budget(30), root

    @staticmethod
    def release(pipe, held, budget):
        pipe.write({'release': ALLOCATION, 'invocation': held['invocation']}, budget)

    @staticmethod
    def ack(pipe, sequence, budget):
        pipe.write({'ack': sequence, 'allocation': ALLOCATION}, budget)

    def spawn_released(self, source, argv=()):
        child, pipe, budget, root = self.spawn(source, argv)
        held = pipe.read(budget)
        self.release(pipe, held, budget)
        return child, pipe, budget, root, held

    def test_real_pipe_waits_each_ack_before_next_publication(self):
        child, pipe, budget, _root = self.spawn("publish({'stage': 1}); publish({'stage': 2})")
        held = pipe.read(budget)
        self.assertEqual(held['state'], 'held')
        self.release(pipe, held, budget)
        for sequence, stage in ((2, 1), (3, 2)):
            value = pipe.read(budget)
            self.assertEqual(value['sequence'], sequence)
            self.assertEqual(value['payload'], {'stage': stage})
            self.ack(pipe, sequence, budget)
        terminal = pipe.read(budget)
        self.assertEqual(terminal['state'], 'terminal')
        self.assertTrue(terminal['success'])
        self.ack(pipe, 4, budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 0)

    def test_wrong_ack_prevents_the_next_payload(self):
        child, pipe, budget, _root, _held = self.spawn_released("publish({'stage': 1}); publish({'stage': 2})")
        first = pipe.read(budget)
        self.ack(pipe, first['sequence'] + 1, budget)
        failed = pipe.read(budget)
        self.assertEqual(failed['state'], 'terminal')
        self.assertFalse(failed['success'])
        self.ack(pipe, failed['sequence'], budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 1)

    def test_root_supervisor_reaps_the_separate_payload_and_preserves_failure(self):
        child, pipe, budget, _root = self.spawn(
            "import os; publish({'payload_pid': os.getpid()}); raise RuntimeError('failed payload')")
        held = pipe.read(budget)
        self.assertEqual(held['pid'], child.pid)
        self.release(pipe, held, budget)
        record = pipe.read(budget)
        payload_pid = record['payload']['payload_pid']
        self.assertNotEqual(payload_pid, child.pid)
        self.ack(pipe, record['sequence'], budget)
        terminal = pipe.read(budget)
        self.assertFalse(terminal['success'])
        self.ack(pipe, terminal['sequence'], budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 1)
        self.assertFalse(Path(f'/proc/{payload_pid}').exists())

    def test_success_publication_does_not_replace_real_exit_status(self):
        child, pipe, budget, _root, _held = self.spawn_released(
            'import atexit, os; atexit.register(lambda: os._exit(23))')
        terminal = pipe.read(budget)
        self.assertTrue(terminal['success'])
        self.ack(pipe, terminal['sequence'], budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 23)

    def test_fault_payload_holds_exact_detached_child_before_abrupt_parent_exit(self):
        child, pipe, budget, _root, _held = self.spawn_released(qualification.FORKED_PAYLOAD, ('abrupt',))
        ready = pipe.read(budget)
        value = ready['payload']
        detached_pid, detached_birth = value['detached']
        def fields(pid):
            return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
        self.assertEqual(int(fields(detached_pid)[19]), detached_birth)
        self.assertEqual(int(fields(detached_pid)[3]), detached_pid)
        self.assertIsNone(child.poll())
        self.ack(pipe, ready['sequence'], budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 19)
        self.assertEqual(int(fields(detached_pid)[19]), detached_birth)

    def test_delayed_creator_waits_for_cancellation_then_publishes_real_child_status(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / 'permit').touch()
        marker = root / 'child-entered'
        request = {'command': [sys.executable, '-c',
            'from pathlib import Path; Path(' + repr(str(marker)) + ').touch()'],
            'directory': str(root), 'seconds': Deadline.after(30).remaining}
        child = subprocess.Popen([sys.executable, '-u', '-c', qualification.DELAYED_CREATOR,
                                  json.dumps(request)], stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(self._cleanup_child, child)
        pipe = JsonPipe(child.stdout.fileno(), child.stdin.fileno())
        budget = Budget(30)
        self.assertEqual(pipe.read(budget), {'creation_held': True})
        self.assertFalse(marker.exists())
        (root / 'cancelled').touch()
        (root / 'permit').unlink()
        child.stdin.close()
        self.assertEqual(child.wait(timeout=budget.remaining()), 0)
        self.assertTrue(marker.exists())
        self.assertEqual(json.loads((root / 'creator-result').read_text()),
                         {'completed': True, 'status': 0})

    def test_eof_revokes_even_a_persistent_payload_and_targets_owned_scope(self):
        child, pipe, budget, root, _held = self.spawn_released(
            "import select; publish({'ready': True}); select.select([], [], [])")
        ready = pipe.read(budget)
        self.ack(pipe, ready['sequence'], budget)
        child.stdin.close()
        self.assertEqual(child.wait(timeout=budget.remaining()), 1)
        self.assertTrue((root / 'cancelled').is_file())
        self.assertFalse((root / 'permit').exists())
        self.assertEqual((root / 'cgroup.kill').read_text(), '1')

    def test_payload_never_runs_before_release_and_bad_release_is_terminal(self):
        child, pipe, budget, root = self.spawn("publish({'ran': True})")
        pipe.read(budget)
        pipe.write({'release': 'foreign', 'invocation': SESSION['invocation']}, budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 1)
        self.assertEqual(child.stdout.read(), b'')

    def test_cancel_before_registration_is_monotonic_and_cannot_reopen(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'allocation'
        for operation, status in (('revoke', 0), ('register', 1), ('revoke', 0)):
            result = subprocess.run([sys.executable, '-c', REGISTRATION,
                json.dumps({'directory': str(directory), 'operation': operation})],
                capture_output=True, timeout=Deadline.after(30).remaining)
            self.assertEqual(result.returncode, status)
        self.assertTrue((directory / 'cancelled').is_file())
        self.assertFalse((directory / 'permit').exists())

    def test_cancellation_between_registration_checks_cannot_reopen(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()), 'allocation')
        original = os.open
        def opening(path, *args, **kwargs):
            if Path(path) == directory / 'permit':
                (directory / 'cancelled').touch(mode=0o600)
            return original(path, *args, **kwargs)
        request = {'directory': str(directory), 'operation': 'register'}
        with mock.patch.object(sys, 'argv', ['probe', json.dumps(request)]), \
                mock.patch('os.open', side_effect=opening), \
                self.assertRaisesRegex(RuntimeError, 'registration cancelled'):
            exec(compile(REGISTRATION, 'probe-registration', 'exec'), {})
        self.assertTrue((directory / 'cancelled').is_file())
        self.assertFalse((directory / 'permit').exists())

    def test_disappearing_descendant_cgroup_does_not_erase_root_population(self):
        path = '/sys/fs/cgroup/system.slice/allocated.service'
        def reading(current, *_args, **_kwargs):
            if str(current) == path + '/cgroup.events':
                return 'populated 1\nfrozen 0\n'
            if str(current) == path + '/cgroup.procs':
                return '7\n'
            if str(current) == '/proc/7/stat':
                return '7 (probe) ' + ' '.join(['S', *(['0'] * 18), '17'])
            raise FileNotFoundError(str(current))
        request = {'unit': 'allocated.service', 'seconds': 30, 'pid': 7, 'members': []}
        output = io.StringIO()
        with mock.patch.object(sys, 'argv', ['probe', json.dumps(request)]), \
                mock.patch('subprocess.run', return_value=SimpleNamespace(stdout='LoadState=not-found\n')), \
                mock.patch.object(Path, 'read_text', reading), \
                mock.patch('os.walk', return_value=[(path, ['child'], []), (path + '/child', [], [])]), \
                contextlib.redirect_stdout(output):
            exec(compile(SNAPSHOT, 'probe-snapshot', 'exec'), {})
        state = json.loads(output.getvalue())
        self.assertTrue(state['populated'])
        self.assertEqual(state['members'], [[7, 17]])


def unit_state(owner, **changes):
    result = {'Id': owner.unit, 'LoadState': 'loaded', 'Description': owner.description,
              'Transient': 'yes', 'Type': 'exec', 'KillMode': 'control-group', 'Restart': 'no',
              'Environment': 'SEEDDESK_VM_PROBE_ALLOCATION=' + owner.allocation,
              'InvocationID': SESSION['invocation'], 'MainPID': '7', 'ExecMainPID': '7',
              'ExecMainCode': '0', 'ExecMainStatus': '0', 'Result': 'success',
              'ActiveState': 'active', 'SubState': 'running',
              'ControlGroup': '/system.slice/' + owner.unit,
              'conditions': [['ConditionPathExists', 'false', 'false', owner.directory + '/permit', '1'],
                             ['ConditionPathExists', 'false', 'true', owner.directory + '/cancelled', '1']],
              'main_birth': 17, 'retained_birth': 17, 'populated': True,
              'members': [[7, 17]], 'remaining': [[7, 17]]}
    result.update(changes)
    return result


def absent_unit():
    return {'LoadState': 'not-found', 'main_birth': None, 'retained_birth': None,
            'populated': False, 'members': [], 'remaining': []}


class GuestProbeOwnershipContracts(unittest.TestCase):
    def owner(self, *, with_process=False):
        guest = SimpleNamespace(observation_authority=ObservationAuthority(),
            observe_desktop=lambda: {'session_id': 'broker'},
            ssh=mock.Mock(return_value=SimpleNamespace(returncode=0)))
        owner = GuestProbeProcess(guest, 'broker', 'pass', (), allocation=ALLOCATION)
        owner.token = guest.observation_authority.capture()
        owner.identity = {'allocation': ALLOCATION, 'session': 'broker',
                          'invocation': SESSION['invocation'], 'pid': 7, 'start_ticks': 17,
                          'parent_pid': 1, 'parent_start_ticks': 1}
        owner.custody = {'invocation': SESSION['invocation'], 'pid': 7, 'start_ticks': 17}
        owner.dispatched = owner.started = owner.released = owner._registration_attempted = True
        if with_process:
            owner.process = mock.Mock(stdin=mock.Mock(), stdout=mock.Mock())
        return owner

    def test_failed_creator_keeps_its_diagnostics_after_independent_retirement(self):
        guest = SimpleNamespace(work=Path(self.enterContext(tempfile.TemporaryDirectory())),
                                observation_authority=ObservationAuthority())
        owner = GuestProbeProcess(guest, None, 'pass', (), allocation=ALLOCATION)
        path = guest.work / ('guest-probe-' + ALLOCATION + '.stderr')
        def failed_creator(_command):
            self.assertTrue(path.is_file())
            owner.diagnostic.write(b'controlled startup failure\n')
            owner.diagnostic.flush()
            raise RuntimeError('creator failed')
        with mock.patch.object(owner, '_snapshot', return_value=absent_unit()), \
                mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_open_channel', side_effect=failed_creator):
            with self.assertRaisesRegex(RuntimeError, 'creator failed'):
                owner.start(deadline=Deadline.after(30))
            owner.retire(deadline=Deadline.after(30))
        self.assertTrue(owner.retired)
        self.assertTrue(owner.diagnostic.closed)
        self.assertEqual(path.read_text(), 'controlled startup failure\n')

    def test_terminal_publication_cannot_hide_nonzero_main_result(self):
        owner = self.owner()
        owner.terminal = {'success': True}
        state = unit_state(owner, MainPID='0', ExecMainCode='1', ExecMainStatus='13',
                           Result='exit-code', main_birth=None, retained_birth=None, populated=False)
        with mock.patch.object(owner, '_snapshot', return_value=state), \
                self.assertRaisesRegex(ProbeFailure, 'service result'):
            owner.finish(deadline=Deadline.after(30))
        self.assertIsNotNone(owner.failure)

    def test_empty_cgroup_is_not_the_retirement_of_an_unreaped_original_birth(self):
        owner = self.owner()
        state = unit_state(owner, MainPID='0', ActiveState='inactive', SubState='dead', populated=False,
                           main_birth=None, retained_birth=17)
        self.assertFalse(owner._is_retired(state))
        state.update(retained_birth=None, remaining=[])
        self.assertTrue(owner._is_retired(state))

    def test_detached_child_or_retained_zombie_prevents_scope_retirement(self):
        owner = self.owner()
        state = unit_state(owner, MainPID='0', ActiveState='inactive', SubState='dead',
                           main_birth=None, retained_birth=None, remaining=[[9, 19]])
        self.assertFalse(owner._is_retired(state))
        state.update(populated=False)
        self.assertFalse(owner._is_retired(state))
        state.update(remaining=[])
        self.assertTrue(owner._is_retired(state))

    def test_force_captures_frozen_births_before_kill(self):
        owner = self.owner()
        calls = []
        def control(action, _deadline, group=None):
            calls.append(action)
            return [1, 2]
        def snapshot(_deadline):
            calls.append('births')
            return unit_state(owner)
        with mock.patch.object(owner, '_control', side_effect=control), \
                mock.patch.object(owner, '_snapshot', side_effect=snapshot):
            owner._force(Deadline.after(30))
        self.assertEqual(calls, ['freeze', 'births', 'kill'])
        receipt = owner.forced_retirement
        self.assertEqual((receipt.allocation, receipt.invocation, receipt.group, receipt.members),
                         (owner.allocation, owner.custody['invocation'], (1, 2), ((7, 17),)))
        self.assertFalse(owner.retired)

    def wrapped_snapshot_timeout(self, clock, deadline):
        # Exercise the real SSH transport's deadline wrapper with an actual
        # blocked child. Its pipe is held explicitly, so timeout is not a race
        # with startup or a guessed amount of wall-clock sleep.
        from vm_transport import MultiplexedSsh, TransportMetrics
        read_fd, write_fd = os.pipe()
        process = None
        try:
            process = subprocess.Popen([sys.executable, "-c",
                "import os, sys; print('ready', flush=True); os.read(int(sys.argv[1]), 1)",
                str(read_fd)], pass_fds=(read_fd,), stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            self.assertEqual(process.stdout.readline(), 'ready\n')
            def runner(_command, **_kwargs):
                self.assertIsNone(process.poll())
                try:
                    return process.communicate(timeout=0)
                except subprocess.TimeoutExpired:
                    clock.advance(deadline.remaining)
                    raise
            transport = MultiplexedSsh(Path('/key'), 1, Path('/hosts'), Path('/control'),
                                       Path('/log'), TransportMetrics(), runner=runner)
            with mock.patch.object(transport, '_ensure_started'):
                transport.command('owned scope snapshot', timeout=deadline.remaining)
            self.fail('the held child unexpectedly completed')
        finally:
            if process is not None:
                if process.poll() is None:
                    process.kill()
                process.communicate(timeout=5)
                self.assertIsNotNone(process.returncode)
                self.assertFalse(Path(f'/proc/{process.pid}').exists())
            os.close(read_fd)
            os.close(write_fd)

    def test_wrapped_ssh_grace_timeout_keeps_reserved_force_and_post_creator_observation(self):
        # A stop grace that runs out in the transport's own expiry, which the
        # transport raises as GuestCommandExpired, goes on to the owned force.
        owner = self.owner(with_process=True)
        clock = ManualClock()
        deadline = Deadline.after(30, dilate=False, clock=clock)
        primary = owner.failure = RuntimeError('original delivery failed')
        events, wrapped = [], []
        owner.process.wait.side_effect = lambda **_kwargs: events.append('creator_reaped') or 0
        observations = 0
        def snapshot(current):
            nonlocal observations
            observations += 1
            events.append('snapshot')
            if observations == 2:
                try:
                    self.wrapped_snapshot_timeout(clock, current)
                except RuntimeError as error:
                    wrapped.append(error)
                    raise
            return unit_state(owner) if observations <= 4 else absent_unit()
        def control(action, current, group=None):
            self.assertGreater(current.remaining, 0)
            self.assertLessEqual(current.expires, deadline.expires)
            events.append(action)
            return [1, 2]
        with mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_snapshot', side_effect=snapshot), \
                mock.patch.object(owner, '_control', side_effect=control):
            owner.retire(deadline=deadline)
        self.assertEqual(len(wrapped), 1)
        from vm_transport import GuestCommandExpired
        self.assertIsInstance(wrapped[0], GuestCommandExpired)
        self.assertIsInstance(wrapped[0].__cause__, subprocess.TimeoutExpired)
        self.assertEqual(clock.now, 7.5)
        self.assertEqual(events, ['snapshot', 'snapshot', 'snapshot', 'freeze', 'snapshot',
                                  'kill', 'snapshot', 'creator_reaped', 'snapshot'])
        self.assertEqual(owner.forced_retirement.members, ((7, 17),))
        self.assertTrue(owner.retired)
        self.assertIs(owner.failure, primary)
        self.assertEqual(owner.retirement['unit_state'], absent_unit())
        self.assertEqual(owner.guest.ssh.call_count, 1)

    def test_non_deadline_transport_errors_do_not_authorize_force_but_still_reap_creator(self):
        for cause in (None, OSError('connection failed')):
            with self.subTest(cause=cause):
                owner = self.owner(with_process=True)
                primary = owner.failure = RuntimeError('original delivery failed')
                error = RuntimeError('scope read failed')
                error.__cause__ = cause
                with mock.patch.object(owner, '_registration'), \
                        mock.patch.object(owner, '_snapshot', side_effect=[unit_state(owner), error, absent_unit()]), \
                        mock.patch.object(owner, '_control') as control, \
                        self.assertRaises(RuntimeError) as raised:
                    owner.retire(deadline=Deadline.after(30))
                self.assertIs(raised.exception, error)
                control.assert_not_called()
                owner.process.wait.assert_called_once()
                self.assertFalse(owner.retired)
                self.assertIs(owner.failure, primary)
                self.assertIn('scope read failed', primary.__notes__[0])

    def test_wrapped_grace_timeout_cannot_force_a_replaced_unit(self):
        owner = self.owner(with_process=True)
        clock = ManualClock()
        observations = 0
        def snapshot(current):
            nonlocal observations
            observations += 1
            if observations == 2:
                self.wrapped_snapshot_timeout(clock, current)
            if observations == 3:
                return unit_state(owner, InvocationID='c' * 32)
            return unit_state(owner) if observations == 1 else absent_unit()
        with mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_snapshot', side_effect=snapshot), \
                mock.patch.object(owner, '_control') as control, \
                self.assertRaises(StaleObservation):
            owner.retire(deadline=Deadline.after(30, dilate=False, clock=clock))
        control.assert_not_called()
        owner.process.wait.assert_called_once()
        self.assertFalse(owner.retired)
        self.assertIsNone(owner.forced_retirement)

    def test_already_empty_scope_cannot_issue_a_force_effect_receipt(self):
        owner = self.owner()
        with mock.patch.object(owner, '_control', return_value=[1, 2]) as control, \
                mock.patch.object(owner, '_snapshot', return_value=unit_state(owner, populated=False, members=[])):
            owner._force(Deadline.after(30))
        self.assertEqual([call.args[0] for call in control.call_args_list], ['freeze', 'thaw'])
        self.assertIsNone(owner.forced_retirement)

    def test_lost_kill_ack_cannot_issue_a_force_effect_receipt(self):
        owner = self.owner()
        with mock.patch.object(owner, '_control', side_effect=[[1, 2], RuntimeError('lost kill ACK'), [1, 2]]), \
                mock.patch.object(owner, '_snapshot', return_value=unit_state(owner)), \
                self.assertRaisesRegex(RuntimeError, 'lost kill ACK'):
            owner._force(Deadline.after(30))
        self.assertIsNone(owner.forced_retirement)

    def test_replaced_unit_is_never_signalled_but_local_channel_is_reaped(self):
        owner = self.owner(with_process=True)
        state = unit_state(owner, InvocationID='c' * 32)
        with mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_snapshot', return_value=state), \
                self.assertRaises(StaleObservation):
            owner.retire(deadline=Deadline.after(30))
        owner.guest.ssh.assert_not_called()
        owner.process.wait.assert_called_once()
        self.assertFalse(owner.retired)

    def test_lost_held_reply_cancels_before_final_post_creator_absence(self):
        owner = self.owner(with_process=True)
        owner.identity = owner.custody = None
        owner.guest.observation_authority.invalidate()
        events = []
        owner.process.wait.side_effect = lambda **_kwargs: events.append('creator_reaped')
        def snapshot(_deadline):
            events.append('scope_observed')
            return absent_unit()
        with mock.patch.object(owner, '_registration', side_effect=lambda operation, _deadline: events.append(operation)), \
                mock.patch.object(owner, '_snapshot', side_effect=snapshot):
            owner.retire(deadline=Deadline.after(30))
        self.assertEqual(events, ['revoke', 'scope_observed', 'creator_reaped', 'scope_observed'])
        self.assertTrue(owner.retired)

    def test_local_signal_failure_still_escalates_and_checks_post_creator_scope(self):
        owner = self.owner(with_process=True)
        timeout = subprocess.TimeoutExpired('ssh', 1)
        owner.process.wait.side_effect = [timeout, timeout, -9]
        owner.process.terminate.side_effect = OSError('TERM failed')
        with mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_snapshot', return_value=absent_unit()) as snapshot, \
                self.assertRaisesRegex(OSError, 'TERM failed'):
            owner.retire(deadline=Deadline.after(30))
        owner.process.kill.assert_called_once()
        self.assertEqual(owner.process.wait.call_count, 3)
        self.assertEqual(snapshot.call_count, 2)
        self.assertFalse(owner.retired)

    def test_failed_registration_still_gets_an_independent_cancellation_tombstone(self):
        owner = self.owner()
        owner.dispatched = False
        owner.identity = owner.custody = None
        with mock.patch.object(owner, '_registration') as registration, \
                mock.patch.object(owner, '_snapshot', return_value=absent_unit()):
            owner.retire(deadline=Deadline.after(30))
        registration.assert_called_once()
        self.assertEqual(registration.call_args.args[0], 'revoke')
        self.assertTrue(owner.retired)

    def test_uncertain_stop_can_continue_and_a_cleanup_failure_keeps_primary(self):
        owner = self.owner()
        owner.failure = RuntimeError('original LED failure')
        owner.guest.ssh.side_effect = [RuntimeError('lost stop reply'), SimpleNamespace(returncode=0)]
        state = unit_state(owner)
        with mock.patch.object(owner, '_registration'), \
                mock.patch.object(owner, '_snapshot', return_value=state), \
                mock.patch.object(owner, '_wait_retired'):
            with self.assertRaisesRegex(RuntimeError, 'lost stop reply'):
                owner.retire(deadline=Deadline.after(30))
            self.assertFalse(owner.retired)
            owner.retire(deadline=Deadline.after(30))
        self.assertEqual(owner.guest.ssh.call_count, 2)
        self.assertTrue(owner.retired)
        self.assertIn('lost stop reply', owner.failure.__notes__[0])

    def test_missing_or_weakened_negative_start_condition_is_refused(self):
        owner = self.owner()
        for conditions in ([], unit_state(owner)['conditions'][:1],
                           [['ConditionPathExists', 'false', 'false', owner.directory + '/cancelled', '1']]):
            with self.subTest(conditions=conditions), self.assertRaises(StaleObservation):
                owner._admit_unit(unit_state(owner, conditions=conditions))


class GuestProbeQualificationContracts(unittest.TestCase):
    def test_fault_admission_requires_both_exact_live_cgroup_births_before_ack(self):
        for members, accepted in (([[8, 18], [9, 19]], True), ([[8, 18]], False), ([[8, 18], [9, 99]], False)):
            with self.subTest(members=members):
                owner = mock.Mock(custody={'pid': 7})
                owner.read.return_value = {'kind': 'held_descendants', 'payload': [8, 18], 'detached': [9, 19]}
                owner._snapshot.return_value = {'members': members}
                if accepted:
                    self.assertEqual(qualification.admit_descendants(owner, Deadline.after(30)),
                                     [[8, 18], [9, 19]])
                    owner.acknowledge.assert_called_once()
                else:
                    with self.assertRaises(AssertionError):
                        qualification.admit_descendants(owner, Deadline.after(30))
                    owner.acknowledge.assert_not_called()

    def test_partial_registration_owns_cleanup_before_start_and_reserves_its_budget(self):
        owners = []
        guards = []
        owner = SimpleNamespace(allocation=ALLOCATION, dispatched=False, retirement={'ssh_status': None})
        def start(*, deadline):
            self.assertEqual(owners, [owner])
            guards.append(deadline)
            raise qualification.LostRegistration('lost reply')
        owner.start = start
        owner.retire = lambda *, deadline, force: guards.append(deadline)
        with mock.patch.object(qualification, 'CONTROL_NAMES', ('lost_registration',)), \
                mock.patch.object(qualification, 'LostRegistrationProbe', return_value=owner), \
                mock.patch.object(qualification, 'require_cancelled', return_value={}), \
                contextlib.redirect_stdout(io.StringIO()):
            witnesses = qualification.qualify_probe_processes(object(), owners, deadline=Deadline.after(30))
        self.assertLess(guards[0].expires, guards[1].expires)
        self.assertEqual(witnesses[0]['name'], 'lost_registration')

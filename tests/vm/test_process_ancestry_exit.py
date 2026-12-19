"""Force exit inside actual pidfd/ancestry sampling, without a scheduler race."""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import unittest

from test_owned_process import birth
from vm_acceptance.operation import Deadline
from vm_acceptance.portal_source import PORTAL_PROCESS_OWNERSHIP

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
from process_scope import descendant_scope, subreaper  # noqa: E402
import atomic_file


# The helper itself is written byte-for-byte from PORTAL_PROCESS_OWNERSHIP.
# Only one actual /proc read is gated. Positive schedules return the original
# kernel bytes; the changed/permission negatives explicitly control that read.
SAMPLE_SEAM = r'''
import json, os, runpy, sys
from pathlib import Path
program, encoded, at_read, mode, ready, release = sys.argv[1:]
request = json.loads(encoded)
target = Path(f"/proc/{request['pid']}/stat")
at_read, ready, release = int(at_read), int(ready), int(release)
original = Path.read_text
seen = 0
def read(path, *args, **kwargs):
    global seen
    if path == target:
        seen += 1
        if seen == at_read:
            os.write(ready, str(seen).encode())
            if os.read(release, 1) != b"R":
                raise RuntimeError("the ancestry fixture lost its explicit release")
            if mode == "permission":
                raise PermissionError("controlled proc permission failure")
            value = original(path, *args, **kwargs)
            if mode == "changed":
                before, closing, after = value.rpartition(")")
                fields = after.split()
                fields[1] = str(int(fields[1]) + 1)
                value = before + closing + " " + " ".join(fields) + "\n"
            return value
    return original(path, *args, **kwargs)
Path.read_text = read
sys.argv = [program, encoded]
runpy.run_path(program, run_name="__main__")
'''


class ProcessAncestryExitContracts(unittest.TestCase):
    def setUp(self):
        self.lifetime = ExitStack()
        self.addCleanup(self.lifetime.close)
        self.root = Path(self.lifetime.enter_context(tempfile.TemporaryDirectory()))
        self.lifetime.enter_context(subreaper())
        self.lifetime.enter_context(descendant_scope())
        self.processes = []
        self.addCleanup(self.retire)
        self.deadline = Deadline.after(30)
        self.active = Deadline(self.deadline.expires - 5, self.deadline.clock)
        self.program = self.root / 'actual-helper.py'
        atomic_file.write_text(self.program, PORTAL_PROCESS_OWNERSHIP)
        self.wrapper = self.root / 'sample-seam.py'
        atomic_file.write_text(self.wrapper, SAMPLE_SEAM)

    def spawn(self, arguments, *, pass_fds=()):
        self.active.check('starting an owned ancestry fixture process')
        output = self.lifetime.enter_context(tempfile.TemporaryFile(mode='w+b'))
        process = subprocess.Popen(arguments, stdin=subprocess.DEVNULL,
            stdout=output, stderr=subprocess.STDOUT, pass_fds=pass_fds)
        owned = dict(process=process, output=output, pidfd=None)
        self.processes.append(owned)
        owned['pidfd'] = os.pidfd_open(process.pid)
        return owned

    def pipe(self):
        reading, writing = os.pipe()
        try:
            reader = os.fdopen(reading, 'rb', buffering=0)
        except BaseException:
            os.close(reading)
            os.close(writing)
            raise
        self.lifetime.enter_context(reader)
        try:
            writer = os.fdopen(writing, 'wb', buffering=0)
        except BaseException:
            os.close(writing)
            raise
        self.lifetime.enter_context(writer)
        return reader, writer

    def subject(self):
        target = self.spawn([sys.executable, '-c', 'import signal; signal.pause()'])
        process = target['process']
        request = dict(pid=process.pid, expected_start=birth(process.pid),
            owner_pid=os.getpid(), owner_start=birth(os.getpid()), verify_owner=True,
            terminate=False, seconds=self.active.remaining)
        return target, request

    def helper(self, request, *, at_read=0, mode='kernel'):
        ready, notify = self.pipe()
        receive, release = self.pipe()
        owned = self.spawn([sys.executable, '-B', str(self.wrapper), str(self.program),
            json.dumps(request), str(at_read), mode, str(notify.fileno()), str(receive.fileno())],
            pass_fds=(notify.fileno(), receive.fileno()))
        notify.close()
        receive.close()
        if at_read:
            self.assertTrue(select.select([ready], [], [], self.active.remaining)[0],
                            'the actual helper did not reach the retained target sample')
            self.assertEqual(ready.read(1), str(at_read).encode())
            self.active.check('observing the exact ancestry sampling seam')
        return owned, release

    def result(self, owned):
        status = owned['process'].wait(timeout=self.active.remaining)
        self.active.check('accepting the ancestry helper result')
        owned['output'].seek(0)
        return status, owned['output'].read().decode(errors='replace')

    def end_without_reaping(self, target):
        signal.pidfd_send_signal(target['pidfd'], signal.SIGKILL)
        self.assertTrue(select.select([target['pidfd']], [], [], self.active.remaining)[0])
        self.active.check('observing the actual retained target exit')
        # Do not call Popen.poll/wait: the actual unreaped kernel zombie is
        # precisely the input which used to preempt the final pidfd poll.
        self.assertEqual(Path(f"/proc/{target['process'].pid}/stat").read_text().rsplit(')', 1)[1].split()[0], 'Z')

    def assert_live(self, target, request):
        self.assertFalse(select.select([target['pidfd']], [], [], 0)[0])
        self.assertIsNone(target['process'].poll())
        self.assertEqual(birth(target['process'].pid), request['expected_start'])

    def retire(self):
        errors = []
        for owned in self.processes:
            process, descriptor = owned['process'], owned['pidfd']
            try:
                if process.poll() is None:
                    if descriptor is None:
                        process.kill()
                    else:
                        try:
                            signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    process.wait(timeout=self.deadline.remaining)
            except BaseException as error:
                errors.append(error)
            finally:
                if descriptor is not None:
                    try:
                        os.close(descriptor)
                    except OSError as error:
                        errors.append(error)
        # The outer actual descendant scope remains the final custody boundary
        # if a bounded wait fails; it cannot turn that failure into acceptance.
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]

    def test_real_exit_between_live_sample_and_each_ancestry_pass_reports_gone(self):
        for at_read in (2, 3):
            with self.subTest(at_read=at_read):
                target, request = self.subject()
                helper, release = self.helper(request, at_read=at_read)
                self.end_without_reaping(target)
                release.write(b'R')
                status, output = self.result(helper)
                self.assertEqual(status, 0, output)
                self.assertEqual(json.loads(output), dict(status='gone'))
                self.assertEqual(target['process'].wait(timeout=self.active.remaining), -signal.SIGKILL)

    def test_changed_ancestry_of_a_live_target_still_refuses_without_signalling(self):
        target, request = self.subject()
        request['terminate'] = True
        helper, release = self.helper(request, at_read=3, mode='changed')
        release.write(b'R')
        status, output = self.result(helper)
        self.assertNotEqual(status, 0)
        self.assertIn('ancestry changed during registration', output)
        self.assert_live(target, request)

    def test_invalid_target_birth_and_unrelated_owner_refusals_remain_distinct(self):
        for fault in ('invalid-birth', 'different-birth', 'owner-birth', 'outside-owner'):
            with self.subTest(fault=fault):
                target, actual = self.subject()
                request = dict(actual, terminate=True)
                if fault == 'invalid-birth':
                    request['expected_start'] = None
                elif fault == 'different-birth':
                    request['expected_start'] += 1
                elif fault == 'owner-birth':
                    request['owner_start'] += 1
                else:
                    unrelated, _ = self.subject()
                    request.update(owner_pid=unrelated['process'].pid,
                                   owner_start=birth(unrelated['process'].pid))
                helper, _ = self.helper(request)
                status, output = self.result(helper)
                if fault == 'different-birth':
                    self.assertEqual(status, 0, output)
                    self.assertEqual(json.loads(output), dict(status='replaced'))
                else:
                    self.assertNotEqual(status, 0)
                    self.assertIn({'invalid-birth': 'producer-declared process birth is required',
                        'owner-birth': 'application PID belongs to another birth',
                        'outside-owner': 'outside its application launch'}[fault], output)
                self.assert_live(target, actual)

    def test_exit_fence_does_not_swallow_an_unrelated_permission_failure(self):
        target, request = self.subject()
        helper, release = self.helper(request, at_read=2, mode='permission')
        self.end_without_reaping(target)
        release.write(b'R')
        status, output = self.result(helper)
        self.assertNotEqual(status, 0)
        self.assertIn('PermissionError: controlled proc permission failure', output)
        self.assertEqual(target['process'].wait(timeout=self.active.remaining), -signal.SIGKILL)

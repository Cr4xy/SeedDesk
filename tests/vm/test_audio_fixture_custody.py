"""Actual fixture-root/descendant custody, independent of business admission."""
import os
import select
import signal
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

import audio_fixture_custody
from audio_fixture_custody import AudioFixtureCustody, AudioProcessTree, AudioSpawnGate


class AudioFixtureCustodyContracts(unittest.TestCase):
    def test_unadmitted_actual_child_survives_root_death_until_fixture_retirement_then_is_reaped(self):
        body = r'''
import os, signal, subprocess, sys
child = subprocess.Popen((sys.executable, '-c', 'import signal; signal.pause()'))
print(child.pid, flush=True)
signal.pause()
'''
        with tempfile.TemporaryFile() as errors, AudioFixtureCustody() as cleanup:
            tree = AudioProcessTree(errors)
            cleanup.callback(tree.close)
            tree.start((sys.executable, "-c", body))
            self.assertEqual(select.select([tree.stdout], [], [], 10)[0], [tree.stdout])
            child = int(tree.stdout.readline())
            descriptor = os.pidfd_open(child)
            cleanup.callback(os.close, descriptor)
            # There is deliberately no producer owner/readiness record. The
            # actual supervisor, not a guessed publication, owns this subtree.
            tree.kill()
            root_poll = select.poll()
            root_poll.register(tree.handle, select.POLLIN)
            self.assertTrue(root_poll.poll(5000))
            child_poll = select.poll()
            child_poll.register(descriptor, select.POLLIN)
            self.assertEqual(child_poll.poll(0), [])
            tree.close()
            self.assertTrue(child_poll.poll(0))
            self.assertEqual(set(tree.result["reaped"]), {tree.pid, child})
            self.assertEqual(tree.result["errors"], [])
            self.assertEqual(tree.returncode, -signal.SIGKILL)

    def test_abandoned_startup_closes_and_reaps_the_supervisor_without_any_payload(self):
        with tempfile.TemporaryFile() as errors, AudioFixtureCustody() as cleanup:
            tree = AudioProcessTree(errors)
            cleanup.callback(tree.close)
            tree.close()
            self.assertIsNone(tree.pid)
            self.assertEqual(tree.result["reaped"], [])
            self.assertEqual(tree.result["errors"], [])
            self.assertIsNotNone(tree.supervisor.returncode)

    def test_popen_before_publication_is_retained_atomically_before_the_spawn_gate_closes(self):
        gate = AudioSpawnGate()
        created, release = threading.Event(), threading.Event()
        actual = subprocess.Popen
        handles, failures = [], []
        def held_popen(*args, **kwargs):
            child = actual(*args, **kwargs)
            handles.append(child)
            created.set()
            if not release.wait(10):
                # This endpoint itself already owns the just-created handle.
                child.kill()
                child.wait(timeout=5)
                raise AssertionError("the fixture Popen cutover was not released")
            return child
        def spawn():
            try:
                gate.spawn((sys.executable, "-c", "import signal; signal.pause()"),
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            except BaseException as error:
                failures.append(error)
        with AudioFixtureCustody() as cleanup, mock.patch.object(subprocess, "Popen", held_popen):
            cleanup.callback(gate.close)
            cleanup.callback(release.set)
            worker = threading.Thread(target=spawn)
            gate.start_worker(worker)
            self.assertTrue(created.wait(10))
            closed = threading.Event()
            close_failures = []
            def close():
                try:
                    gate.close()
                except BaseException as error:
                    close_failures.append(error)
                finally:
                    closed.set()
            closer = threading.Thread(target=close)
            def retire_closer():
                release.set()
                if closer.ident is not None:
                    closer.join(15)
                    if closer.is_alive():
                        raise AssertionError("the fixture spawn-gate closer did not retire")
            cleanup.callback(retire_closer)
            closer.start()
            # No assertion assumes whether closer was scheduled yet. Releasing
            # Popen must first retain its actual Child under that same lock.
            release.set()
            self.assertTrue(closed.wait(15))
            closer.join(5)
            self.assertFalse(closer.is_alive())
            self.assertEqual(failures, [])
            self.assertEqual(close_failures, [])
            self.assertEqual(gate.children, handles)
            self.assertEqual(len(handles), 1)
            self.assertIsNotNone(handles[0].poll())
            with self.assertRaisesRegex(RuntimeError, "fenced"):
                gate.spawn((sys.executable, "-c", "raise AssertionError('replay')"))
            self.assertEqual(len(handles), 1)

    def test_setup_failure_keeps_primary_error_and_attempts_every_independent_cleanup(self):
        calls = []
        primary = RuntimeError("actual fixture setup failed")
        def fail(name):
            calls.append(name)
            raise ValueError(name)
        with self.assertRaises(RuntimeError) as raised:
            with AudioFixtureCustody() as cleanup:
                cleanup.callback(fail, "endpoint")
                cleanup.callback(fail, "child")
                raise primary
        self.assertIs(raised.exception, primary)
        self.assertEqual(calls, ["child", "endpoint"])
        self.assertEqual(len(primary.__notes__), 2)

    def test_caught_child_retirement_failure_is_repeated_at_scope_exit_without_another_signal(self):
        gate = AudioSpawnGate()
        failure = RuntimeError("lost final child-wait acknowledgement")
        signals = []
        with self.assertRaises(RuntimeError) as raised:
            with AudioFixtureCustody() as cleanup:
                cleanup.callback(gate.close)
                child = gate.spawn((sys.executable, "-c", "import signal; signal.pause()"),
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                actual_wait, actual_kill = child.wait, child.kill
                def signalled():
                    signals.append(child.pid)
                    actual_kill()
                def waited(*args, **kwargs):
                    actual_wait(*args, **kwargs)
                    raise failure
                with mock.patch.object(child, "kill", signalled), mock.patch.object(child, "wait", waited):
                    with self.assertRaises(RuntimeError) as first:
                        gate.close()
                    self.assertIs(first.exception, failure)
        self.assertIs(raised.exception, failure)
        self.assertEqual(signals, [child.pid])
        self.assertIsNotNone(child.poll())

    def test_failed_actual_supervisor_report_stays_failed_after_the_first_close_is_caught(self):
        # Preserve actual root signalling/reaping. The controlled supervisor
        # reports a failure only after that real cleanup, at its final receipt.
        anchor = "    report({'root_status': root_status"
        self.assertEqual(audio_fixture_custody.SUPERVISOR.count(anchor), 1)
        script = audio_fixture_custody.SUPERVISOR.replace(anchor,
            "    cleanup_errors.append('controlled final custody receipt failure')\n" + anchor)
        with tempfile.TemporaryFile() as errors, mock.patch.object(audio_fixture_custody, "SUPERVISOR", script):
            with self.assertRaises(AssertionError) as raised:
                with AudioFixtureCustody() as cleanup:
                    tree = AudioProcessTree(errors)
                    cleanup.callback(tree.close)
                    tree.start((sys.executable, "-c", "import signal; signal.pause()"))
                    with self.assertRaises(AssertionError) as first:
                        tree.close()
            self.assertIs(raised.exception, first.exception)
            self.assertIs(tree.failure, first.exception)
            self.assertIn(tree, audio_fixture_custody.UNRESOLVED_AUDIO_TREES)
            self.assertEqual(tree.result["reaped"], [tree.pid])
            self.assertEqual(tree.supervisor.returncode, 1)
            self.assertIsNone(tree.handle, "the actual ended root pidfd should be closed")

    def test_second_pipe_failure_closes_the_first_pipe_before_constructor_exit(self):
        actual = os.pipe
        retained = []
        def pipe():
            if retained:
                raise OSError("controlled second pipe failure")
            pair = actual()
            retained.extend(pair)
            return pair
        with tempfile.TemporaryFile() as errors, mock.patch.object(os, "pipe", pipe):
            with self.assertRaisesRegex(OSError, "second pipe"):
                AudioProcessTree(errors)
        self.assertEqual(len(retained), 2)
        for descriptor in retained:
            with self.assertRaises(OSError):
                os.fstat(descriptor)

    def test_failed_constructor_reply_reaps_its_actual_supervisor_before_returning_the_error(self):
        actual = subprocess.Popen
        retained = []
        failure = TimeoutError("controlled lost initial supervisor reply")
        def spawn(*args, **kwargs):
            child = actual(*args, **kwargs)
            retained.append(child)
            return child
        with tempfile.TemporaryFile() as errors, mock.patch.object(subprocess, "Popen", spawn), \
                mock.patch.object(AudioProcessTree, "_read", side_effect=failure):
            with self.assertRaises(TimeoutError) as raised:
                AudioProcessTree(errors)
        self.assertIs(raised.exception, failure)
        self.assertEqual(len(retained), 1)
        self.assertIsNotNone(retained[0].returncode)

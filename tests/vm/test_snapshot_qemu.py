"""Actual QEMU snapshot fences for live and fresh stopped instances."""
from __future__ import annotations

import unittest
from unittest.mock import patch

from snapshot_qemu_fixture import CounterMachine, SnapshotQemuFixture
from vm_acceptance.operation import Deadline, operation_scope
from vm_acceptance.repetition import GuestSnapshot, RestoreFailure, _monitor


class SnapshotQemuTests(unittest.TestCase):
    def test_capture_saves_real_memory_that_a_fresh_process_restores(self):
        with SnapshotQemuFixture() as fixture, operation_scope(Deadline.after(30)):
            live = fixture.start()
            guest = live.guest
            guest.resume_snapshot(guest.pause_for_snapshot(allow_prelaunch=True))
            live.await_boot()
            guest.held_keys, guest.pointer_button_mask = set(), None
            # This tiny machine has no Linux/SSH. Only the service identity
            # probe is supplied here; execution, stop fences, saved RAM and
            # the replacement QEMU are all real.
            guest.detach_host_transports = lambda: None
            guest.attach_host_transports = lambda **options: None
            guest.publish_observations = lambda: None
            guest.abandon_snapshot_restart = live.stop_process
            snapshot = GuestSnapshot(guest)
            probe = {"identity": ["counter", "inactive", "0", "0", "0"],
                     "uptime_before_ns": 0, "uptime_after_ns": 0}
            # The counter only ever advances, so whatever savevm kept lies
            # between these two readings of the live machine.
            before = live.memory()
            with patch.object(snapshot, "_probe", return_value=probe), \
                    patch.object(snapshot, "_rotate_challenge", return_value=probe):
                snapshot.capture()
            after = live.await_advance(before)
            fixture.stop()
            # A new -S process on the same image has executed nothing before
            # the load; this is the machine a powered-off case comes back on.
            fresh = fixture.start()
            self.assertEqual(fresh.memory(), (0, 0))
            pause = fresh.guest.pause_for_snapshot(allow_prelaunch=True)
            _monitor(fresh.guest, f"loadvm {snapshot.tag}", seconds=10)
            fresh.guest.require_snapshot_paused(pause)
            restored = fresh.memory()
            self.assertEqual(restored[1], 0xB007)
            self.assertLessEqual(before, restored)
            self.assertLessEqual(restored, after)
            fresh.guest.resume_snapshot(pause)
            fresh.await_advance(restored)
        self.assertIsNotNone(fresh.guest.process.returncode)

    def test_live_and_fresh_load_preserve_their_stopped_state_until_owned_resume(self):
        with SnapshotQemuFixture() as fixture, operation_scope(Deadline.after(30)):
            live = fixture.start()
            guest = live.guest
            with self.assertRaisesRegex(RuntimeError, "prelaunch"):
                guest.pause_for_snapshot()
            initial = guest.pause_for_snapshot(allow_prelaunch=True)
            self.assertEqual(initial.state, "prelaunch")
            guest.resume_snapshot(initial)
            live.await_boot()

            captured = guest.pause_for_snapshot()
            self.assertEqual(captured.state, "paused")
            saved = live.memory()
            _monitor(guest, "savevm stopped-counter", seconds=10)
            guest.require_snapshot_paused(captured)
            self.assertEqual(live.memory(), saved)
            guest.resume_snapshot(captured)
            live.await_advance(saved)

            paused = guest.pause_for_snapshot()
            _monitor(guest, "loadvm stopped-counter", seconds=10)
            guest.require_snapshot_paused(paused)
            self.assertEqual(live.memory(), saved)
            with self.assertRaisesRegex(RestoreFailure, "does not exist"):
                _monitor(guest, "loadvm absent-counter", seconds=10)
            guest.require_snapshot_paused(paused)

            # Closing the original process releases the image. The new -S
            # process has never executed a guest instruction before loading.
            fresh = fixture.start()
            self.assertIsNotNone(guest.process.returncode)
            with self.assertRaisesRegex(RuntimeError, "live QEMU instance"):
                guest.require_snapshot_paused(paused)
            self.assertEqual(fresh.memory(), (0, 0))
            restored = fresh.guest.pause_for_snapshot(allow_prelaunch=True)
            self.assertEqual(restored.state, "prelaunch")
            _monitor(fresh.guest, "loadvm stopped-counter", seconds=10)
            for _ in range(3):
                fresh.guest.require_snapshot_paused(restored)
                self.assertEqual(fresh.memory(), saved)
            fresh.guest.resume_snapshot(restored)
            fresh.await_advance(saved)
            with self.assertRaisesRegex(RuntimeError, "live QEMU instance"):
                fresh.guest.resume_snapshot(restored)
            final = fresh.guest.pause_for_snapshot()
            self.assertEqual(final.state, "paused")
            final_memory = fresh.memory()
            fresh.guest.require_snapshot_paused(final)
            self.assertEqual(fresh.memory(), final_memory)
        self.assertIsNotNone(fresh.guest.process.returncode)

    def test_an_unowned_resume_invalidates_the_pause_instead_of_accepting_running(self):
        with SnapshotQemuFixture() as fixture, operation_scope(Deadline.after(30)):
            machine = fixture.start()
            guest = machine.guest
            initial = guest.pause_for_snapshot(allow_prelaunch=True)
            guest.resume_snapshot(initial)
            machine.await_boot()
            pause = guest.pause_for_snapshot()
            saved = machine.memory()
            self.assertEqual(guest.qmp("cont")["return"], {})
            machine.await_advance(saved)
            with self.assertRaisesRegex(RuntimeError, "status='running', running=True"):
                guest.require_snapshot_paused(pause)
            self.assertIsNone(guest._snapshot_pause)
            with self.assertRaisesRegex(RuntimeError, "live QEMU instance"):
                guest.resume_snapshot(pause)

    def test_constructor_failure_reaps_the_qemu_before_releasing_its_image(self):
        children = []
        original = CounterMachine.connect

        def fail_after_connect(machine):
            children.append(machine.guest.process)
            original(machine)
            raise RuntimeError("fixture setup interrupted after QMP connected")

        with SnapshotQemuFixture() as fixture, operation_scope(Deadline.after(30)):
            with patch.object(CounterMachine, "connect", fail_after_connect):
                with self.assertRaisesRegex(RuntimeError, "setup interrupted"):
                    fixture.start()
            self.assertEqual(len(children), 1)
            self.assertIsNotNone(children[0].returncode)
            # A new real QEMU can acquire the same image; no constructor leaked
            # a process still holding it, even though no machine was returned.
            replacement = fixture.start()
            self.assertEqual(replacement.guest.qmp("query-status")["return"]["status"], "prelaunch")
        self.assertIsNotNone(replacement.guest.process.returncode)

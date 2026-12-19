"""Transfer actual held-process admission while replacing every case-local reader."""
from dataclasses import replace
import json
import unittest
from unittest import mock

from test_owned_process import FINAL_PRINT, LocalProcessGuest, held_process
from vm_acceptance.operation import Deadline, StaleObservation
from vm_acceptance.owned_process import OwnedProcessRecord, OwnedProcessSource


class OwnedProcessTransferContracts(unittest.TestCase):
    def test_transferred_live_child_uses_fresh_readers_and_old_source_has_no_transport(self):
        with held_process("import signal; signal.pause()") as (source, child, _, _, release):
            owner = source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            record = source.transfer_record(Deadline.after(30))
            source.detach_record(record)
            self.assertEqual(record.process, owner)
            self.assertTrue(record.verified_live)
            self.assertTrue(record.released)
            self.assertTrue(release.exists())
            self.assertIsNone(child.poll())
            with mock.patch.object(source.guest, "ssh", side_effect=AssertionError("detached source sent SSH")):
                for operation in (source.read_owner, source.status, source.exited, source.terminate):
                    with self.subTest(operation=operation.__name__):
                        with self.assertRaises(StaleObservation):
                            operation(Deadline.after(30))
            fresh = OwnedProcessSource.bind_record(source.guest, record, deadline=Deadline.after(30))
            self.assertIsNot(fresh, source)
            self.assertEqual(fresh.status(Deadline.after(30)), "live")
            fresh.terminate(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), -15)
            self.assertTrue(fresh.exited(Deadline.after(30)))

    def test_unadmitted_unreleased_forged_and_obsolete_offers_cannot_transfer(self):
        with held_process("import signal; signal.pause()") as (source, child, _, _, _):
            with self.assertRaises(StaleObservation):
                source.transfer_record(Deadline.after(30))
            source.await_owner(Deadline.after(30))
            with self.assertRaises(StaleObservation):
                source.transfer_record(Deadline.after(30))
            source.release(Deadline.after(30))
            old = source.transfer_record(Deadline.after(30))
            record = source.transfer_record(Deadline.after(30))
            with self.assertRaises(TypeError):
                replace(record, allocation="b" * 32)
            with self.assertRaises(TypeError):
                OwnedProcessRecord(record.owner, record.allocation, record.owner_path,
                    record.release_path, record.process, True, True, None)
            with self.assertRaises(StaleObservation):
                source.detach_record(old)
            self.assertEqual(source.status(Deadline.after(30)), "live")
            source.detach_record(record)
            with self.assertRaises(StaleObservation):
                source.detach_record(record)
            self.assertIsNone(child.poll())
            fresh = OwnedProcessSource.bind_record(source.guest, record, deadline=Deadline.after(30))
            fresh.terminate(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), -15)

    def test_foreign_guest_changed_session_and_old_token_refuse_before_process_transport(self):
        with held_process("import signal; signal.pause()") as (source, child, _, _, _):
            source.release(Deadline.after(30))
            record = source.transfer_record(Deadline.after(30))
            source.detach_record(record)
            foreign = LocalProcessGuest()
            with mock.patch.object(foreign, "ssh", side_effect=AssertionError("foreign process transport")):
                with self.assertRaises(StaleObservation):
                    OwnedProcessSource.bind_record(foreign, record, deadline=Deadline.after(30))
            with mock.patch.object(source.guest, "observe_desktop", return_value={"session_id": "new-session"}), \
                    mock.patch.object(source.guest, "ssh", side_effect=AssertionError("new-session process transport")):
                with self.assertRaises(StaleObservation):
                    OwnedProcessSource.bind_record(source.guest, record, deadline=Deadline.after(30))
            source.guest.observation_authority.invalidate()
            with mock.patch.object(source.guest, "ssh", side_effect=AssertionError("stale process transport")), \
                    mock.patch.object(source.guest, "observe_desktop", side_effect=AssertionError("stale canonical read")):
                with self.assertRaises(StaleObservation):
                    OwnedProcessSource.bind_record(source.guest, record, deadline=Deadline.after(30))
            self.assertIsNone(child.poll())
            # The held_process context still owns its direct Popen child and
            # retires it independently of the deliberately invalidated Guest.

    def test_retirement_proof_survives_transfer_without_reopening_business_or_signals(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, _):
            source.release(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), 0)
            value = json.loads(business.read_text())
            source.terminate(Deadline.after(30))
            record = source.transfer_record(Deadline.after(30))
            source.detach_record(record)
            fresh = OwnedProcessSource.bind_record(source.guest, record, deadline=Deadline.after(30))
            self.assertTrue(fresh.retired)
            with mock.patch.object(source.guest, "ssh", side_effect=AssertionError("retired process signalled again")):
                self.assertTrue(fresh.exited(Deadline.after(30)))
                fresh.terminate(Deadline.after(30))
                with self.assertRaises(StaleObservation):
                    fresh.check_terminal_record(value, Deadline.after(30))

"""Negative controls for MTP custody; no test claims real USB/GVfs behavior."""
from contextlib import contextmanager, nullcontext
from copy import deepcopy
from types import SimpleNamespace
import os
import unittest
from unittest import mock
import atomic_file

from test_emulator_devices import world as emulator_world
from vm_acceptance.emulator_devices import DEVICE_COMMANDS, DeviceCustodyUncertain
from vm_acceptance.operation import StaleObservation
from vm_acceptance.scenario_transport import AccessPurpose, TransportRefused, transport_access
from vm_acceptance.transfer_emulator import PAYLOADS, TransferDeviceOwner


class MtpMonitor:
    def __init__(self):
        self.calls = []
        self.frontends = {}
        self.owner = None
        self.lost_create = self.lost_delete = False
        self.bad_query = False
        self.delay_publication = self.delay_retirement = 0
        self.retiring = set()

    def execute(self, name, arguments=None):
        args = arguments or {}
        self.calls.append((name, deepcopy(arguments)))
        if name == "query-commands":
            answer = [{"name": item} for item in sorted(DEVICE_COMMANDS)]
        elif name == "device-list-properties":
            answer = [{"name": name, "type": kind} for name, kind in
                      (("serial", "str"), ("rootdir", "str"), ("readonly", "bool"))]
        elif name == "qom-list":
            if self.bad_query:
                return {"return": None}
            if self.delay_publication and self.frontends and not self.retiring:
                self.delay_publication -= 1
                answer = []
            else:
                if self.retiring:
                    if self.delay_retirement:
                        self.delay_retirement -= 1
                    else:
                        for frontend in self.retiring:
                            self.frontends.pop(frontend)
                        self.retiring.clear()
                answer = [{"name": item, "type": "child<usb-mtp>"} for item in self.frontends]
        elif name == "qom-get":
            answer = self.frontends[args["path"].rsplit("/", 1)[1]][args["property"]]
        elif name == "device_add":
            allocation = self.owner.attachments[-1]
            command = allocation.creates[0]
            if not (command.attempted and not command.acknowledged
                    and self.owner in self.owner.guest._emulator_device_owners
                    and allocation.dataset in self.owner.datasets):
                raise AssertionError("MTP side effect preceded its cleanup obligation")
            self.frontends[args["id"]] = dict(args)
            if self.lost_create:
                raise RuntimeError("lost MTP creation reply after effect")
            answer = {}
        elif name == "device_del":
            self.retiring.add(args["id"])
            if self.lost_delete:
                raise RuntimeError("lost MTP deletion reply after effect")
            answer = {}
        else:
            raise AssertionError("unregistered MTP endpoint: " + name)
        return {"return": answer}

    def close(self):
        pass


@contextmanager
def world():
    # Install this protocol endpoint before the scenario captures its owner.
    # Replacing it inside that scope correctly refuses resource cleanup.
    with emulator_world(monitor=MtpMonitor()) as value:
        yield value


def bind(value):
    monitor = value.guest.qmp_session
    owner = TransferDeviceOwner(value.guest, value.ledger)
    monitor.owner = owner
    return owner, monitor


class TransferEmulatorContracts(unittest.TestCase):
    def test_retirement_uses_current_entries_and_preserves_foreign_files(self):
        for foreign in (False, True):
            with self.subTest(foreign=foreign), world() as value:
                owner, _ = bind(value)
                dataset = owner.allocate(deadline=value.deadline())
                held = set(dataset.directories.values())
                list_entries = os.listdir

                def stale_held_iterator(descriptor):
                    # The retained descriptors predate entry creation, as in
                    # the native Btrfs failure. Fresh descriptions see them.
                    return [] if descriptor in held else list_entries(descriptor)

                extra = dataset.path / "unowned"
                if foreign:
                    atomic_file.write_bytes(extra, b"foreign")
                value.guest.process.stdin.close()
                value.guest.process.wait(timeout=5)
                with mock.patch("os.listdir", side_effect=stale_held_iterator):
                    if foreign:
                        with self.assertRaisesRegex(DeviceCustodyUncertain,
                                r"missing=\[\], extra=\['unowned'\], extra_count=1"):
                            owner.after_emulator_exit()
                        self.assertFalse(dataset.retired)
                        self.assertEqual(extra.read_bytes(), b"foreign")
                        for name, content in PAYLOADS:
                            self.assertEqual((dataset.path / name).read_bytes(), content)
                        extra.unlink()
                    owner.after_emulator_exit()
                self.assertTrue(dataset.retired)
                self.assertFalse(dataset.path.exists())

    def test_directory_observation_uses_a_fresh_iterator_on_the_held_inode(self):
        with world() as value:
            owner, _ = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            for descriptor in dataset.directories.values():
                os.lseek(descriptor, 2**31 - 1, os.SEEK_SET)
            with transport_access(value.guest, AccessPurpose.OBSERVATION):
                owner.verify_source(dataset, deadline=value.deadline())
            for descriptor in dataset.directories.values():
                self.assertEqual(os.lseek(descriptor, 0, os.SEEK_CUR), 2**31 - 1)

    def test_source_observation_reads_exact_live_owner_without_qmp(self):
        with world() as value:
            owner, monitor = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            before = deepcopy(monitor.calls)
            with transport_access(value.guest, AccessPurpose.OBSERVATION):
                owner.verify_source(dataset, deadline=value.deadline())
            self.assertEqual(monitor.calls, before)
            value.ledger.assert_accepted()

    def test_source_observation_refuses_stale_ended_or_foreign_ownership(self):
        faults = ("ended-case", "foreign-case", "foreign-ledger", "stale-token",
                  "replaced-process", "incarnation", "session", "exited-process", "foreign-dataset")
        for fault in faults:
            with self.subTest(fault=fault), world() as value:
                owner, monitor = bind(value)
                dataset = owner.allocate(deadline=value.deadline())
                before = deepcopy(monitor.calls)
                changes = {
                    "ended-case": (owner.case, "active", False),
                    "foreign-case": (value.guest, "_scenario_transport_case", None),
                    "foreign-ledger": (owner.case, "ledger", object()),
                    "stale-token": (value.guest.observation_authority, "generation", 1),
                    "replaced-process": (value.guest, "process", SimpleNamespace(pid=owner.process.pid)),
                    "incarnation": (value.guest, "_qemu_incarnation", owner.incarnation + 1),
                    "session": (value.guest, "qmp_session", object()),
                }
                changed = mock.patch.object(*changes[fault]) if fault in changes else nullcontext()
                if fault == "stale-token":
                    error, message = StaleObservation, "retired observer epoch"
                elif fault == "foreign-dataset":
                    error, message = DeviceCustodyUncertain, "no retained ownership"
                elif fault in {"ended-case", "foreign-case", "foreign-ledger"}:
                    error, message = TransportRefused, "another or ended case"
                else:
                    error, message = TransportRefused, "birth is no longer current and live"
                if fault == "exited-process":
                    owner.process.stdin.close()
                    owner.process.wait(timeout=5)
                elif fault == "foreign-dataset":
                    foreign = TransferDeviceOwner(value.guest, value.ledger)
                    dataset = foreign.allocate(deadline=value.deadline())
                with transport_access(value.guest, AccessPurpose.OBSERVATION):
                    with changed:
                        with self.assertRaisesRegex(error, message):
                            owner.verify_source(dataset, deadline=value.deadline())
                self.assertEqual(monitor.calls, before)

    def test_source_observation_does_not_authorize_device_mutations(self):
        for action in ("owner", "allocate", "attach", "detach", "retire", "permit", "qmp"):
            with self.subTest(action=action), world() as value:
                owner, monitor = bind(value)
                dataset = owner.allocate(deadline=value.deadline())
                attachment = owner.attach(dataset, deadline=value.deadline())
                before = deepcopy(monitor.calls)
                allocations = list(owner.datasets)
                with transport_access(value.guest, AccessPurpose.OBSERVATION):
                    owner.verify_source(dataset, deadline=value.deadline())
                    with self.assertRaises(TransportRefused):
                        if action == "owner":
                            TransferDeviceOwner(value.guest, value.ledger)
                        elif action == "allocate":
                            owner.allocate(deadline=value.deadline())
                        elif action == "attach":
                            owner.attach(dataset, deadline=value.deadline())
                        elif action == "detach":
                            owner.detach(attachment, deadline=value.deadline())
                        elif action == "retire":
                            owner.retire(deadline=value.deadline())
                        elif action == "permit":
                            owner._exchange(attachment.deletes[0], value.deadline())
                        else:
                            value.guest.qmp("device_del", {"id": attachment.frontend})
                self.assertEqual(monitor.calls, before)
                self.assertEqual(owner.datasets, allocations)
                self.assertFalse(attachment.deletes[0].attempted)
                self.assertFalse(attachment.released)

    def test_guest_teardown_retains_mtp_dataset_until_its_actual_process_exits(self):
        with world() as value:
            owner, _ = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            process = value.guest.process
            process.stdin.close()
            process.wait(timeout=5)
            value.guest._close_observers = lambda: None
            value.guest.ssh_transport = SimpleNamespace(close=lambda: None)
            value.guest.serial = SimpleNamespace(close=lambda: None)
            value.guest.control_directory = value.guest.work / "empty-control"
            value.guest.control_directory.mkdir()
            value.guest._stop()
            self.assertTrue(dataset.retired)
            self.assertFalse(dataset.path.exists())

    def test_delayed_publication_and_retirement_are_observed_without_replaying_mutations(self):
        with world() as value:
            owner, monitor = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            monitor.delay_publication = 3
            first = owner.attach(dataset, deadline=value.deadline())
            monitor.delay_retirement = 3
            owner.detach(first, deadline=value.deadline())
            second = owner.attach(dataset, deadline=value.deadline())
            self.assertNotEqual(first.frontend, second.frontend)
            self.assertTrue(first.released)
            self.assertEqual(first.dataset.serial, second.dataset.serial)
            self.assertTrue(dataset.path.exists())
            self.assertTrue(owner.has_custody)
            with self.assertRaises(DeviceCustodyUncertain):
                owner.after_emulator_exit()
            owner.close(deadline=value.deadline())
            self.assertEqual(sum(name == "device_add" for name, _ in monitor.calls), 2)
            self.assertEqual(sum(name == "device_del" for name, _ in monitor.calls), 2)
            self.assertTrue(all(args["readonly"] is True for name, args in monitor.calls if name == "device_add"))
            self.assertTrue(dataset.path.exists())
            value.ledger.assert_accepted()
        self.assertFalse(dataset.path.exists())
        self.assertTrue(dataset.retired)

    def test_lost_create_never_authorizes_another_attach_or_cleanup_delete(self):
        with world() as value:
            owner, monitor = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            monitor.lost_create = True
            with self.assertRaisesRegex(RuntimeError, "lost MTP creation"):
                owner.attach(dataset, deadline=value.deadline())
            with self.assertRaises(DeviceCustodyUncertain):
                owner.attach(dataset, deadline=value.deadline())
            with transport_access(value.guest, AccessPurpose.CLEANUP):
                with self.assertRaises(DeviceCustodyUncertain):
                    owner.retire(deadline=value.deadline())
            self.assertEqual(sum(name == "device_add" for name, _ in monitor.calls), 1)
            self.assertFalse(any(name == "device_del" for name, _ in monitor.calls))
            self.assertTrue(dataset.path.exists())
        self.assertTrue(dataset.retired)

    def test_absence_after_lost_delete_is_not_a_retirement_receipt(self):
        with world() as value:
            owner, monitor = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            attachment = owner.attach(dataset, deadline=value.deadline())
            monitor.lost_delete = True
            with self.assertRaisesRegex(RuntimeError, "lost MTP deletion"):
                owner.detach(attachment, deadline=value.deadline())
            monitor.frontends.clear()
            monitor.retiring.clear()
            with transport_access(value.guest, AccessPurpose.CLEANUP):
                with self.assertRaises(DeviceCustodyUncertain):
                    owner.retire(deadline=value.deadline())
            self.assertFalse(attachment.released)
            self.assertEqual(sum(name == "device_del" for name, _ in monitor.calls), 1)

    def test_wrong_source_or_capability_and_incomplete_qom_never_become_absence(self):
        for fault in ("serial", "rootdir", "readonly", "query"):
            with self.subTest(fault=fault), world() as value:
                owner, monitor = bind(value)
                dataset = owner.allocate(deadline=value.deadline())
                attachment = owner.attach(dataset, deadline=value.deadline())
                if fault == "query":
                    monitor.bad_query = True
                else:
                    monitor.frontends[attachment.frontend][fault] = False if fault == "readonly" else "foreign"
                with transport_access(value.guest, AccessPurpose.CLEANUP):
                    with self.assertRaises(DeviceCustodyUncertain):
                        owner.retire(deadline=value.deadline())
                self.assertFalse(any(name == "device_del" for name, _ in monitor.calls))
                self.assertTrue(dataset.path.exists())

    def test_host_originals_are_checked_against_independently_held_bytes(self):
        with world() as value:
            owner, _ = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            path, expected = PAYLOADS[0]
            # Deliberately corrupt this retained inode; replacement is a
            # separate negative control below.
            os.pwrite(dataset.files[path], b"changed" + expected[7:], 0)
            with transport_access(value.guest, AccessPurpose.OBSERVATION):
                with self.assertRaisesRegex(AssertionError, "source bytes changed"):
                    owner.verify_source(dataset, deadline=value.deadline())
            os.pwrite(dataset.files[path], expected, 0)
            extra = dataset.path / "unowned"
            atomic_file.write_bytes(extra, b"foreign")
            try:
                with transport_access(value.guest, AccessPurpose.OBSERVATION):
                    with self.assertRaisesRegex(AssertionError, "acquired or lost") as failure:
                        owner.verify_source(dataset, deadline=value.deadline())
                    self.assertIn("directory='.', missing=[], extra=['unowned'], extra_count=1",
                                  str(failure.exception))
            finally:
                extra.unlink()

    def test_replacement_source_is_never_unlinked_even_after_emulator_exit(self):
        with world() as value:
            owner, _ = bind(value)
            dataset = owner.allocate(deadline=value.deadline())
            source = dataset.path / PAYLOADS[0][0]
            retained = dataset.path / "held-original"
            source.rename(retained)
            atomic_file.write_bytes(source, b"foreign")
            process = value.guest.process
            process.stdin.close()
            process.wait(timeout=5)
            try:
                with self.assertRaisesRegex(DeviceCustodyUncertain, "file was replaced"):
                    owner.after_emulator_exit()
                self.assertEqual(source.read_bytes(), b"foreign")
                self.assertFalse(dataset.retired)
            finally:
                source.unlink()
                retained.rename(source)

    def test_fixture_access_is_not_an_arbitrary_qmp_authority(self):
        with world() as value:
            bind(value)
            with self.assertRaises(TransportRefused):
                value.guest.qmp("device_add", {"driver": "usb-mtp", "rootdir": "/foreign"})


if __name__ == "__main__":
    unittest.main()

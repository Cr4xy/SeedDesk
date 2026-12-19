"""Actual Guest boundary and filesystem custody; only QMP device endpoints are modeled."""
from contextlib import ExitStack, contextmanager
from contextvars import copy_context
from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace
import base64
import json
import os
import subprocess
import sys
import tempfile
import unittest
import uuid
from unittest import mock

from idle_guest import idle_guest
from vm_acceptance.configuration import Clock
from vm_acceptance.emulator_devices import (
    DEVICE_COMMANDS, DeviceCustodyUncertain, EmulatorDeviceOwner, _Command,
)
from vm_acceptance.operation import Deadline, OperationExpired, operation_scope
from vm_acceptance.operation_executor import CaseLedger, IncompleteOperation
from vm_acceptance.scenario_transport import (
    AccessPurpose, TransportRefused, case_transport_scope, transport_access,
)
import atomic_file


class Monitor:
    def __init__(self):
        self.calls = []
        self.nodes = {}
        self.frontends = {}
        self.owner = None
        self.fail_create = None
        self.fail_delete = False
        self.bad_observation = False
        self.serial_supported = True
        self.registration_seen = []
        # How many block observations a deleted frontend's backend outlives
        # the frontend by; None never releases it. QEMU unparents the device
        # at once and finalizes it after a deferred grace period.
        self.release_observations = 1
        self.finalizing = {}

    def execute(self, name, arguments=None):
        args = arguments or {}
        self.calls.append((name, arguments))
        if name == "query-commands":
            answer = [{"name": item} for item in sorted(DEVICE_COMMANDS)]
        elif name == "device-list-properties":
            answer = [{"name": "drive", "type": "str"}]
            if self.serial_supported:
                answer.append({"name": "serial", "type": "str"})
        elif name == "query-named-block-nodes":
            if self.bad_observation:
                return {"error": {"class": "GenericError", "desc": "controlled query failure"}}
            answer = list(self.nodes.values())
        elif name == "query-block":
            answer = []
            for frontend, value in self.frontends.items():
                node = value["drive"]
                inserted = dict(self.nodes.get(node, {"node-name": node, "drv": "raw", "file": "unrelated"}))
                answer.append({"device": "", "qdev": "/machine/peripheral/" + frontend
                               + "/" + frontend + ".0/legacy[0]", "inserted": inserted})
            # An unparented device's backend is listed without a qdev, exactly
            # as QEMU 8.2 shows it, until the deferred finalization frees it.
            for node, remaining in list(self.finalizing.items()):
                if remaining is not None and remaining <= 0:
                    del self.finalizing[node]
                    continue
                if remaining is not None:
                    self.finalizing[node] = remaining - 1
                inserted = dict(self.nodes.get(node, {"node-name": node, "drv": "raw", "file": "unrelated"}))
                answer.append({"device": "", "inserted": inserted})
        elif name == "qom-list":
            if self.bad_observation:
                return {"return": None}
            answer = [{"name": item, "type": "child<usb-storage>"} for item in self.frontends]
        elif name == "qom-get":
            answer = ("" if args["property"] == "drive" else
                      self.frontends[args["path"].rsplit("/", 1)[1]][args["property"]])
        elif name in {"blockdev-add", "device_add"}:
            allocation = self.owner.attachments[-1]
            registered = [item for item in allocation.creates if item.execute == name and item.arguments == arguments]
            self.registration_seen.append(
                len(registered) == 1 and registered[0].attempted
                and not registered[0].acknowledged and self.owner in self.owner.guest._emulator_device_owners
                and allocation.image in self.owner.images and len(allocation.deletes) == 3)
            if name == "blockdev-add":
                backing = args["filename"] if args["driver"] == "file" else self.nodes[args["file"]]["file"]
                self.nodes[args["node-name"]] = {"node-name": args["node-name"], "drv": args["driver"], "file": backing}
            else:
                # Newer QEMU's own refusal: the serial also names the SCSI
                # disk's default device_id.
                if len(args["serial"].encode("ascii")) > 20:
                    return {"error": {"class": "GenericError",
                                      "desc": "The serial number can't be longer than 20 characters "
                                              "when it is also used as the default for device_id"}}
                self.frontends[args["id"]] = dict(args)
            if self.fail_create == len(self.registration_seen):
                raise RuntimeError("controlled lost creation reply after device side effect")
            answer = {}
        elif name == "device_del":
            self.finalizing[self.frontends.pop(args["id"])["drive"]] = self.release_observations
            if self.fail_delete:
                raise RuntimeError("controlled lost deletion reply after device side effect")
            answer = {}
        elif name == "blockdev-del":
            node = args["node-name"]
            if any(value["drive"] == node for value in self.frontends.values()) or node in self.finalizing:
                return {"error": {"class": "GenericError", "desc": "Node " + node + " is in use"}}
            self.nodes.pop(node)
            answer = {}
        else:
            raise AssertionError("unexpected physical endpoint: " + name)
        return {"return": answer}

    def execute_many(self, commands, **kwargs):
        raise AssertionError("device commands must not reach a batch endpoint")

    def call_count(self, *names):
        return sum(name in names for name, _ in self.calls)

    def close(self):
        pass


class World:
    def __init__(self, directory, process, cleanup, *, monitor=None):
        self.now = 0.0
        self.clock = Clock(lambda: self.now, self.advance)
        # The Guest's own constructor builds it, never started; the emulator birth and
        # monitor are this world's.
        self.guest = idle_guest(cleanup, work=Path(directory))
        self.guest.process = process
        self.guest._qemu_incarnation = 7
        self.guest.qmp_session = Monitor() if monitor is None else monitor
        self.ledger = CaseLedger()
        self.owner = None

    def advance(self, seconds):
        self.now += seconds

    def deadline(self):
        return Deadline.after(5, dilate=False, clock=self.clock)

    def bind(self):
        self.owner = EmulatorDeviceOwner(self.guest, self.ledger)
        self.guest.qmp_session.owner = self.owner
        return self.owner

    def attach_new(self):
        image = self.owner.allocate_image(deadline=self.deadline())
        return image, self.owner.attach(image, deadline=self.deadline())

    def retire_in_cleanup(self):
        with transport_access(self.guest, AccessPurpose.CLEANUP):
            self.owner.retire(deadline=self.deadline())


@contextmanager
def world(*, monitor=None):
    # A real retained child birth exercises the same poll/exit authority as
    # Guest's Popen; this child does not emulate USB or supply QMP responses.
    with tempfile.TemporaryDirectory(prefix="emulator-owner-contract-") as directory, ExitStack() as owned:
        process = subprocess.Popen(
            [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"],
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        value = World(directory, process, owned.callback, monitor=monitor)
        primary = None
        try:
            with case_transport_scope(value.guest, value.ledger):
                with transport_access(value.guest, AccessPurpose.FIXTURE):
                    value.bind()
                    yield value
        except BaseException as error:
            primary = error
            raise
        finally:
            errors = []
            try:
                process.stdin.close()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
            except BaseException as error:
                errors.append(error)
            # Match the real Guest's registered custody set, including an
            # owner whose later allocation or explicit close raised before a
            # test-local cleanup block was installed.
            for owner in getattr(value.guest, "_emulator_device_owners", ()):
                try:
                    owner.after_emulator_exit()
                except BaseException as error:
                    errors.append(error)
            if errors:
                if primary is not None:
                    for error in errors:
                        primary.add_note(str(error))
                else:
                    for error in errors[1:]:
                        errors[0].add_note(str(error))
                    raise errors[0]


class EmulatorDeviceContracts(unittest.TestCase):
    def test_missing_frontend_block_query_refuses_before_creation(self):
        with world() as value:
            monitor = value.guest.qmp_session
            actual = monitor.execute

            def unsupported(name, arguments=None):
                answer = actual(name, arguments)
                if name == "query-commands":
                    return {"return": [item for item in answer["return"] if item["name"] != "query-block"]}
                return answer

            image = value.owner.allocate_image(deadline=value.deadline())
            with mock.patch.object(monitor, "execute", side_effect=unsupported):
                with self.assertRaisesRegex(DeviceCustodyUncertain, "lacks the finite"):
                    value.owner.attach(image, deadline=value.deadline())
            self.assertFalse(any(command.attempted for command in value.owner.attachments[0].creates))
            self.assertEqual(monitor.call_count("device_add", "blockdev-add"), 0)
            self.assertTrue(image.path.exists())

    def test_frontend_binding_refuses_wrong_scope_incomplete_or_ambiguous_block_facts(self):
        faults = ("sibling-prefix", "relative", "parent", "empty-component", "trailing-slash",
                  "duplicate", "two-children", "wrong-node", "wrong-file", "wrong-format",
                  "no-inserted", "no-qdev", "invalid-qdev", "absent", "malformed")
        for fault in faults:
            with self.subTest(fault=fault), world() as value:
                owner, monitor = value.owner, value.guest.qmp_session
                image, attachment = value.attach_new()
                blocks = deepcopy(monitor.execute("query-block")["return"])
                path = "/machine/peripheral/" + attachment.frontend
                if fault == "sibling-prefix":
                    blocks[0]["qdev"] = path + "-other/child"
                elif fault == "relative":
                    blocks[0]["qdev"] = blocks[0]["qdev"].lstrip("/")
                elif fault == "parent":
                    blocks[0]["qdev"] = path + "/../another/child"
                elif fault == "empty-component":
                    blocks[0]["qdev"] = path + "//child"
                elif fault == "trailing-slash":
                    blocks[0]["qdev"] += "/"
                elif fault in {"duplicate", "two-children"}:
                    blocks.append(deepcopy(blocks[0]))
                    if fault == "two-children":
                        blocks[1]["qdev"] = path + "/another-child"
                elif fault == "wrong-node":
                    blocks[0]["inserted"]["node-name"] = "another-raw-node"
                elif fault == "wrong-file":
                    blocks[0]["inserted"]["file"] = "another-image"
                elif fault == "wrong-format":
                    blocks[0]["inserted"]["drv"] = "file"
                elif fault == "no-inserted":
                    del blocks[0]["inserted"]
                elif fault == "no-qdev":
                    del blocks[0]["qdev"]
                elif fault == "invalid-qdev":
                    blocks[0]["qdev"] = None
                elif fault == "absent":
                    blocks.clear()
                elif fault == "malformed":
                    blocks = None
                actual = monitor.execute

                def observed(name, arguments=None):
                    if name == "query-block":
                        return {"return": blocks}
                    return actual(name, arguments)

                with mock.patch.object(monitor, "execute", side_effect=observed):
                    with self.assertRaises(DeviceCustodyUncertain):
                        owner.detach(attachment, deadline=value.deadline())
                self.assertFalse(attachment.released)
                self.assertFalse(any(command.attempted for command in attachment.deletes))
                self.assertEqual(monitor.call_count("device_del", "blockdev-del"), 0)
                self.assertTrue(image.path.exists())
                self.assertFalse(image.retired)
                owner.close(deadline=value.deadline())
                self.assertTrue(image.retired)

    def test_retirement_waits_for_the_deferred_backend_release_before_deleting_its_node(self):
        with world() as value:
            owner, monitor = value.owner, value.guest.qmp_session
            monitor.release_observations = 3
            image, attachment = value.attach_new()
            owner.detach(attachment, deadline=value.deadline())
            self.assertTrue(attachment.released)
            names = [name for name, _ in monitor.calls]
            deleted, first_node_delete = names.index("device_del"), names.index("blockdev-del")
            self.assertGreater(first_node_delete, deleted)
            self.assertGreaterEqual(names[deleted:first_node_delete].count("query-block"), 3)
            self.assertEqual(names.count("blockdev-del"), 2)
            self.assertEqual(monitor.finalizing, {})
            self.assertEqual(monitor.nodes, {})
            self.assertGreater(value.now, 0)
            owner.close(deadline=value.deadline())
            self.assertTrue(image.retired)

    def test_a_backend_that_never_lets_go_expires_retirement_without_deleting_or_replaying(self):
        with world() as value:
            owner, monitor = value.owner, value.guest.qmp_session
            monitor.release_observations = None
            image, attachment = value.attach_new()
            with self.assertRaises(OperationExpired):
                owner.detach(attachment, deadline=value.deadline())
            self.assertFalse(attachment.released)
            self.assertFalse(attachment.uncertain)
            self.assertEqual(monitor.call_count("device_del"), 1)
            self.assertEqual(monitor.call_count("blockdev-del"), 0)
            self.assertTrue(image.path.exists())
            # A later cleanup neither replays the acknowledged unplug nor
            # deletes the node while the emulator still holds it.
            with transport_access(value.guest, AccessPurpose.CLEANUP):
                with self.assertRaises(OperationExpired):
                    owner.retire(deadline=value.deadline())
                self.assertEqual(monitor.call_count("device_del"), 1)
                self.assertEqual(monitor.call_count("blockdev-del"), 0)
                # Once the emulator finally lets go, the same registered
                # retirement completes from where it stood.
                monitor.finalizing[attachment.raw_node] = 1
                owner.retire(deadline=value.deadline())
            self.assertTrue(attachment.released)
            self.assertTrue(image.retired)
            self.assertEqual(monitor.call_count("device_del"), 1)
            self.assertEqual(monitor.call_count("blockdev-del"), 2)
            self.assertEqual(monitor.nodes, {})

    def test_transport_names_keep_every_uuid_byte_within_qemus_node_limit(self):
        identities = (
            uuid.UUID("ffffffff-ffff-4fff-bfff-ffffffffffff"),
            uuid.UUID("ffffffff-ffff-4fff-bfff-fffffffffffe"),
        )
        with world() as value:
            owner = value.owner
            image = owner.allocate_image(deadline=value.deadline())
            names = []
            with mock.patch("vm_acceptance.emulator_devices.uuid",
                            SimpleNamespace(uuid4=mock.Mock(side_effect=identities))):
                for identity in identities:
                    attachment = owner.attach(image, deadline=value.deadline())
                    for prefix, name in (("mf-", attachment.file_node),
                                         ("mr-", attachment.raw_node),
                                         ("mu-", attachment.frontend)):
                        self.assertTrue(name.startswith(prefix))
                        self.assertLessEqual(len(name.encode("ascii")), 31)
                        suffix = name[len(prefix):]
                        self.assertRegex(suffix, r"^[a-z2-7]{26}$")
                        self.assertEqual(base64.b32decode(suffix.upper() + "=" * 6), identity.bytes)
                        names.append(name)
                    owner.detach(attachment, deadline=value.deadline())
            self.assertEqual(len(set(names)), 6)
            owner.close(deadline=value.deadline())
            self.assertTrue(image.retired)

    def test_qmp_refusal_retains_bounded_detail_without_changing_mutation_custody(self):
        details = (
            {"class": "GenericError", "desc": "Node name too long"},
            {"class": "C" * 129, "desc": "\x1b\n" + "😀" * 600},
            {"class": {"private": "discarded-value"}, "desc": ["discarded-value"]},
        )
        for detail in details:
            with self.subTest(detail_type=type(detail["desc"]).__name__), world() as value:
                monitor = value.guest.qmp_session
                actual = monitor.execute
                attempts = []

                def reject(name, arguments=None):
                    if name == "blockdev-add":
                        attempts.append((name, arguments))
                        return {"error": {**detail, "extra": "discarded-value"},
                                "arguments": {"private": "discarded-value"}}
                    return actual(name, arguments)

                image = value.owner.allocate_image(deadline=value.deadline())
                with mock.patch.object(monitor, "execute", side_effect=reject):
                    with self.assertRaises(DeviceCustodyUncertain) as raised:
                        value.owner.attach(image, deadline=value.deadline())
                    with self.assertRaises(DeviceCustodyUncertain):
                        value.owner.attach(image, deadline=value.deadline())
                notes = raised.exception.__notes__
                self.assertEqual(notes[0], "QMP command: blockdev-add")
                for key, limit in (("class", 128), ("desc", 512)):
                    text = detail[key]
                    if type(text) is str:
                        encoded = text.encode("utf-8")
                        excerpt = encoded[:limit].decode("utf-8", errors="ignore")
                        suffix = " [truncated]" if len(encoded) > limit else ""
                        self.assertIn("QMP " + key + ": " + json.dumps(excerpt) + suffix, notes)
                joined = "\n".join(notes)
                self.assertNotIn("discarded-value", joined)
                self.assertNotIn("\x1b", joined)
                self.assertLess(len(joined.encode("utf-8")), 4096)
                self.assertEqual(len(attempts), 1)
                attachment = value.owner.attachments[0]
                self.assertTrue(attachment.uncertain)
                self.assertTrue(attachment.creates[0].attempted)
                self.assertFalse(attachment.creates[0].acknowledged)
                self.assertFalse(any(command.attempted for command in attachment.creates[1:]))
                self.assertTrue(image.path.exists())
                self.assertFalse(image.retired)

    def test_ordinary_close_retires_only_its_allocated_resources_without_a_cleanup_grant(self):
        with world() as value:
            owner, monitor = value.owner, value.guest.qmp_session
            image, attachment = value.attach_new()
            other = EmulatorDeviceOwner(value.guest, value.ledger)
            other_image = other.allocate_image(deadline=value.deadline())
            try:
                owner.close(deadline=value.deadline())
                self.assertTrue(attachment.released)
                self.assertTrue(image.retired)
                self.assertFalse(image.path.exists())
                self.assertTrue(other_image.path.exists())
                self.assertFalse(other_image.retired)
                self.assertEqual([name for name, _ in monitor.calls if name in {"device_del", "blockdev-del"}],
                                 ["device_del", "blockdev-del", "blockdev-del"])
                value.ledger.assert_accepted()
            finally:
                other.close(deadline=value.deadline())

    def test_ordinary_close_never_replays_a_delete_whose_reply_missed_its_deadline(self):
        with world() as value:
            owner, monitor = value.owner, value.guest.qmp_session
            image, attachment = value.attach_new()
            actual = monitor.execute

            def delayed(name, arguments=None):
                answer = actual(name, arguments)
                if name == "device_del":
                    value.now += 6
                return answer

            with mock.patch.object(monitor, "execute", side_effect=delayed):
                with self.assertRaises(OperationExpired):
                    owner.close(deadline=value.deadline())
            with self.assertRaises(DeviceCustodyUncertain):
                owner.close(deadline=value.deadline())
            self.assertEqual(monitor.call_count("device_del"), 1)
            self.assertEqual(monitor.call_count("blockdev-del"), 0)
            self.assertTrue(attachment.uncertain)
            self.assertFalse(attachment.released)
            self.assertTrue(image.path.exists())
            self.assertFalse(image.retired)

    def _assert_foreign_owner_refused(self, value, retained, method_name, *, check_empty_images=False):
        second = CaseLedger()
        with case_transport_scope(value.guest, second):
            with transport_access(value.guest, AccessPurpose.FIXTURE):
                with self.assertRaises((IncompleteOperation, TransportRefused)):
                    getattr(value.owner, method_name)(deadline=value.deadline())
                if check_empty_images:
                    self.assertEqual(value.owner.images, [])
                    self.assertEqual(value.guest.qmp_session.calls, [])
                with self.assertRaises(IncompleteOperation):
                    second.assert_accepted()
        with self.assertRaises((IncompleteOperation, TransportRefused)):
            retained.run(getattr(value.owner, method_name), deadline=value.deadline())
        self.assertEqual(value.guest.qmp_session.calls, [])

    def test_ordinary_close_cannot_borrow_a_different_cases_retained_owner(self):
        with world() as value:
            owner = value.owner
            owner.allocate_image(deadline=value.deadline())
            retained = copy_context()
        self._assert_foreign_owner_refused(value, retained, "close")
        self.assertTrue(owner.images[0].retired)

    def test_creation_is_registered_before_transport_and_reappearance_gets_new_names(self):
        with world() as value:
            owner, monitor = value.owner, value.guest.qmp_session
            image, first = value.attach_new()
            owner.detach(first, deadline=value.deadline())
            self.assertTrue(first.released)
            self.assertTrue(image.path.exists())
            second = owner.attach(image, deadline=value.deadline())
            # The serial carries the image's allocation identity across
            # replug, within the limit a serial that names the disk's
            # default device_id has.
            self.assertEqual(image.serial, "sd-" + image.directory.name.removeprefix("owned-media-"))
            self.assertEqual(len(image.serial.encode("ascii")), 20)
            self.assertEqual(first.serial, image.serial)
            self.assertEqual(second.serial, image.serial)
            self.assertTrue(set((first.frontend, first.file_node, first.raw_node)).isdisjoint(
                (second.frontend, second.file_node, second.raw_node)))
            self.assertEqual(monitor.registration_seen, [True] * 6)
            self.assertEqual(monitor.call_count("query-commands"), 1)
            value.retire_in_cleanup()
            self.assertTrue(second.released)
            self.assertTrue(image.retired)
            self.assertFalse(image.path.exists())
            self.assertEqual(monitor.nodes, {})
            self.assertEqual(monitor.frontends, {})

    def test_unsupported_serial_refuses_before_any_emulator_mutation(self):
        with world() as value:
            value.guest.qmp_session.serial_supported = False
            image = value.owner.allocate_image(deadline=value.deadline())
            with self.assertRaises(DeviceCustodyUncertain):
                value.owner.attach(image, deadline=value.deadline())
            self.assertEqual(value.guest.qmp_session.registration_seen, [])
            self.assertEqual(len(value.owner.attachments), 1)
            self.assertFalse(any(item.attempted for item in value.owner.attachments[0].creates))
            value.retire_in_cleanup()
            self.assertTrue(image.retired)

    def test_each_lost_creation_reply_keeps_image_custody_and_never_replays_creation(self):
        for stage in (1, 2, 3):
            with self.subTest(stage=stage), world() as value:
                monitor = value.guest.qmp_session
                monitor.fail_create = stage
                image = value.owner.allocate_image(deadline=value.deadline())
                with self.assertRaisesRegex(RuntimeError, "lost creation reply"):
                    value.owner.attach(image, deadline=value.deadline())
                allocation = value.owner.attachments[0]
                with self.assertRaises(DeviceCustodyUncertain):
                    value.retire_in_cleanup()
                self.assertTrue(allocation.uncertain)
                self.assertFalse(allocation.released)
                self.assertTrue(image.path.exists())
                self.assertEqual(len(monitor.registration_seen), stage)
                with self.assertRaises(DeviceCustodyUncertain):
                    value.owner.attach(image, deadline=value.deadline())
                self.assertEqual(len(monitor.registration_seen), stage)

    def test_absence_after_lost_delete_reply_is_not_a_retirement_receipt(self):
        with world() as value:
            image, allocation = value.attach_new()
            monitor = value.guest.qmp_session
            monitor.fail_delete = True
            with self.assertRaisesRegex(RuntimeError, "lost deletion reply"):
                value.owner.detach(allocation, deadline=value.deadline())
            self.assertEqual(monitor.frontends, {})
            with self.assertRaises(DeviceCustodyUncertain):
                value.retire_in_cleanup()
            self.assertEqual(monitor.call_count("device_del"), 1)
            self.assertFalse(allocation.released)
            self.assertTrue(image.path.exists())

    def test_failed_observation_never_becomes_absence_and_failed_ledger_still_allows_cleanup(self):
        with world() as value:
            image, allocation = value.attach_new()
            monitor = value.guest.qmp_session
            monitor.bad_observation = True
            value.ledger._reject(RuntimeError("controlled primary operation failure"))
            with transport_access(value.guest, AccessPurpose.CLEANUP):
                with self.assertRaises(DeviceCustodyUncertain):
                    value.owner.retire(deadline=value.deadline())
                self.assertEqual(monitor.call_count("device_del"), 0)
                self.assertTrue(image.path.exists())
                monitor.bad_observation = False
                value.owner.retire(deadline=value.deadline())
            self.assertTrue(allocation.released)
            self.assertTrue(image.retired)
            with self.assertRaises(IncompleteOperation):
                value.ledger.assert_accepted()

    def test_replaced_image_is_not_unlinked_by_cleanup(self):
        with world() as value:
            image = value.owner.allocate_image(deadline=value.deadline())
            retained = image.directory / "retained.raw"
            image.path.rename(retained)
            atomic_file.write_bytes(image.path, b"unrelated replacement")
            try:
                with self.assertRaises(DeviceCustodyUncertain):
                    value.retire_in_cleanup()
                self.assertEqual(image.path.read_bytes(), b"unrelated replacement")
                self.assertFalse(image.retired)
                self.assertEqual(os.fstat(image.descriptor).st_ino, retained.stat().st_ino)
            finally:
                image.path.unlink()
                retained.rename(image.path)

    def test_an_exact_name_and_serial_cannot_hide_a_replaced_frontend_backend(self):
        with world() as value:
            image, allocation = value.attach_new()
            monitor = value.guest.qmp_session
            monitor.frontends[allocation.frontend]["drive"] = "unrelated-backend"
            with self.assertRaisesRegex(DeviceCustodyUncertain, "another block backend"):
                value.retire_in_cleanup()
            self.assertEqual(monitor.call_count("device_del", "blockdev-del"), 0)
            self.assertTrue(image.path.exists())
            self.assertFalse(allocation.released)

    def test_fixture_or_experiment_grants_never_authorize_unregistered_device_commands(self):
        for purpose in (AccessPurpose.FIXTURE, AccessPurpose.EXPERIMENT):
            with self.subTest(purpose=purpose), world() as value:
                with transport_access(value.guest, purpose):
                    with self.assertRaises(TransportRefused):
                        value.guest.qmp("device_add", {"driver": "usb-storage", "id": "unowned"})
                self.assertEqual(value.guest.qmp_session.calls, [])
                with self.assertRaises(IncompleteOperation):
                    value.ledger.assert_accepted()

    def test_registered_permit_is_one_use_exact_and_expires_with_its_scope(self):
        for fault in ("arguments", "twice", "copied", "batch"):
            with self.subTest(fault=fault), world() as value:
                _image, allocation = value.attach_new()
                command = allocation.deletes[0]
                monitor = value.guest.qmp_session
                before = len(monitor.calls)
                with operation_scope(value.deadline(), guest=value.guest):
                    with value.owner._permit(command, value.deadline(), cleanup=False):
                        saved = copy_context()
                        if fault == "twice":
                            value.guest.qmp(command.execute, command.arguments)
                        if fault in {"arguments", "twice", "batch"}:
                            with self.assertRaises(TransportRefused):
                                if fault == "batch":
                                    value.guest.qmp_many([(command.execute, command.arguments)])
                                else:
                                    arguments = {"id": "another-device"} if fault == "arguments" else command.arguments
                                    value.guest.qmp(command.execute, arguments)
                    if fault == "copied":
                        with self.assertRaises(TransportRefused):
                            saved.run(value.guest.qmp, command.execute, command.arguments)
                self.assertEqual(len(monitor.calls) - before, int(fault == "twice"))

    def test_even_private_permit_factory_refuses_an_unregistered_mutation_or_query(self):
        for command in (_Command("device_del", {"id": "unowned"}),
                        _Command("qom-get", {"path": "/machine/unrelated", "property": "secret"}),
                        _Command("query-block", {"flat": True})):
            with world() as value:
                with self.assertRaises(TransportRefused):
                    with value.owner._permit(command, value.deadline(), cleanup=False):
                        value.guest.qmp(command.execute, command.arguments)
                self.assertEqual(value.guest.qmp_session.calls, [])

    def test_another_dead_process_or_changed_incarnation_never_donates_exit_proof(self):
        with world() as value:
            image = value.owner.allocate_image(deadline=value.deadline())
            retained = value.guest.process
            value.guest.process = SimpleNamespace(poll=lambda: 0)
            value.guest._qemu_incarnation += 1
            with self.assertRaises(DeviceCustodyUncertain):
                value.owner.after_emulator_exit()
            self.assertTrue(image.path.exists())
            with self.assertRaises(TransportRefused):
                value.owner.attach(image, deadline=value.deadline())
            value.guest.process = retained
            value.guest._qemu_incarnation -= 1

    def test_partial_image_setup_and_expired_return_remain_registered_for_cleanup(self):
        for failure in ("truncate", "late-return"):
            with self.subTest(failure=failure), world() as value:
                actual = os.ftruncate

                def truncate(descriptor, size):
                    self.assertEqual(len(value.owner.images), 1)
                    image = value.owner.images[0]
                    self.assertEqual(image.descriptor, descriptor)
                    self.assertEqual(image.identity, (os.fstat(descriptor).st_dev, os.fstat(descriptor).st_ino))
                    if failure == "truncate":
                        raise OSError("controlled allocation failure")
                    actual(descriptor, size)
                    value.now += 6

                with mock.patch("vm_acceptance.emulator_devices.os.ftruncate", side_effect=truncate):
                    with self.assertRaises(OSError if failure == "truncate" else OperationExpired):
                        value.owner.allocate_image(deadline=value.deadline())
                image = value.owner.images[0]
                self.assertTrue(image.path.exists())
                self.assertEqual(value.guest.qmp_session.calls, [])
                value.retire_in_cleanup()
                self.assertTrue(image.retired)
                self.assertFalse(image.directory.exists())

    def test_guest_exit_attempts_every_safe_owner_even_after_observer_and_owner_failures(self):
        with world() as value:
            first = value.owner.allocate_image(deadline=value.deadline())
            second_owner = EmulatorDeviceOwner(value.guest, value.ledger)
            second = second_owner.allocate_image(deadline=value.deadline())
            retained = first.directory / "retained.raw"
            first.path.rename(retained)
            atomic_file.write_bytes(first.path, b"foreign")
            process = value.guest.process
            process.stdin.close()
            process.wait(timeout=5)
            closed = []
            value.guest._close_observers = lambda: RuntimeError("controlled observer error")
            value.guest.ssh_transport = SimpleNamespace(close=lambda: closed.append("ssh"))
            value.guest.serial = SimpleNamespace(close=lambda: closed.append("serial"))
            value.guest.control_directory = Path(value.guest.work) / "empty-control"
            value.guest.control_directory.mkdir()
            try:
                with self.assertRaisesRegex(RuntimeError, "controlled observer error") as failure:
                    value.guest._stop()
                self.assertTrue(any("replaced" in note for note in failure.exception.__notes__))
                self.assertEqual(first.path.read_bytes(), b"foreign")
                self.assertFalse(second.path.exists())
                self.assertTrue(second.retired)
                self.assertEqual(closed, ["ssh", "serial"])
            finally:
                first.path.unlink()
                retained.rename(first.path)

    def test_snapshot_pause_refuses_untransferred_device_custody_before_qmp(self):
        with world() as value:
            value.owner.allocate_image(deadline=value.deadline())
            with self.assertRaisesRegex(RuntimeError, "custody"):
                value.guest.pause_for_snapshot()
            self.assertEqual(value.guest.qmp_session.calls, [])

    def test_caught_retained_owner_from_an_ended_case_latches_the_current_case(self):
        with world() as value:
            owner = value.owner
            retained = copy_context()
        self._assert_foreign_owner_refused(value, retained, "allocate_image", check_empty_images=True)
        self.assertEqual(owner.images, [])

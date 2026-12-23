"""False-success controls for actual namespace evidence, independent of USB."""
import base64
from contextlib import redirect_stdout
from copy import deepcopy
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock
import atomic_file

from vm_acceptance.transfer_observations import device_resource, fresh_replug, listing_page, watch_receipt
from vm_acceptance.transfer_probe import NAMESPACE_PROBE, validate_namespace_probe


class TransferObservationContracts(unittest.TestCase):
    def witness(self):
        return {"allocation": "a" * 32, "mount_namespace": 100, "mapped_root": "/export/device",
                "payloads": {"sample": base64.b64encode(b"original\x00bytes").decode()}, "logical_absent": False,
                "bridge": {"id": 30, "parent": 20, "device": "0:50", "root": "/", "target": "/export",
                           "options": ["rw", "nosuid", "nodev"], "filesystem": "fuse.gvfsd-fuse",
                           "source": "gvfsd-fuse", "super_options": ["rw", "user_id=1000"]}}

    def verify(self, value):
        return validate_namespace_probe(value, allocation="a" * 32, bridge_root="/export",
                                        mapped_root="/export/device", payloads={"sample": b"original\x00bytes"})

    def test_original_bytes_and_actual_writable_mount_are_both_required(self):
        valid = self.witness()
        self.verify(valid)
        for key, changed in (("allocation", "b" * 32), ("mapped_root", "/export/foreign"),
                             ("mount_namespace", True), ("payloads", {})):
            with self.subTest(key=key):
                value = deepcopy(valid)
                value[key] = changed
                with self.assertRaises(RuntimeError):
                    self.verify(value)
        for changed in (base64.b64encode(b"different bytes").decode(), "!!invalid"):
            value = deepcopy(valid)
            value["payloads"]["sample"] = changed
            with self.assertRaises((AssertionError, RuntimeError)):
                self.verify(value)

    def test_foreign_incomplete_or_read_only_mount_cannot_certify_bytes(self):
        for key, changed in (("target", "/foreign"), ("device", "unknown"), ("id", True),
                             ("options", ["ro"]), ("options", ["ro", "rw"]),
                             ("options", ["rw", "rw"]), ("filesystem", "tmpfs"), ("source", "")):
            with self.subTest(key=key, changed=changed):
                value = self.witness()
                value["bridge"][key] = changed
                with self.assertRaises(RuntimeError):
                    self.verify(value)
        value = self.witness()
        del value["bridge"]["parent"]
        with self.assertRaises(RuntimeError):
            self.verify(value)

    def test_cross_namespace_mount_ids_are_not_mistaken_for_superblock_identity(self):
        old, new = self.witness(), self.witness()
        new["mount_namespace"] += 1
        new["bridge"]["id"] += 1
        self.assertEqual(self.verify(old), self.verify(new))
        new["bridge"]["device"] = "0:51"
        self.assertNotEqual(self.verify(old), self.verify(new))


class TransferReceiptContracts(unittest.TestCase):
    def subject(self):
        return {"service": "a" * 32, "id": "b" * 32, "epoch": 3}

    def resource(self, namespace, identity, incarnation="a" * 32):
        return {"kind": "resource", "namespace": namespace, "identity": json.dumps(identity),
                "incarnation": incarnation, "complete": True}

    def test_watch_readiness_is_positive_and_bound_to_the_accepted_service(self):
        accepted = {"registered": True, "service": "a" * 32, "revision": 2,
                    "discovery": {"state": "complete"}}
        value = self.resource("transfer.observer", accepted)
        self.assertEqual(watch_receipt(value, service="a" * 32), 2)
        accepted["revision"] += 1
        self.assertEqual(watch_receipt(self.resource("transfer.observer", accepted), service="a" * 32), 3)
        for key, changed in (("registered", 1), ("service", "b" * 32), ("revision", True),
                             ("discovery", {"state": "failed", "failure": {"kind": "permission"}}),
                             ("discovery", {"state": "partial", "failure": None})):
            with self.subTest(key=key):
                invalid = dict(accepted)
                invalid[key] = changed
                with self.assertRaises(RuntimeError):
                    watch_receipt(self.resource("transfer.observer", invalid), service="a" * 32)
        accepted["registered"] = False
        self.assertIsNone(watch_receipt(self.resource("transfer.observer", accepted), service="a" * 32))

    def test_reused_usb_address_cannot_accept_a_stale_attachment(self):
        original = self.subject()
        address = {"bus": 1, "device": 7}
        value = self.resource("transfer.device", {"handle": original, "usb": address}, "a" * 32 + ":3")
        self.assertIsNotNone(device_resource(value, expected_handle=original, expected_usb=address))
        successor = dict(original, epoch=4)
        fresh_replug(original, successor)
        with self.assertRaises(RuntimeError):
            device_resource(value, expected_handle=successor, expected_usb=address)
        for current in (original, dict(successor, service="c" * 32)):
            with self.assertRaises(RuntimeError):
                fresh_replug(original, current)

    def test_an_older_accepted_watch_cannot_certify_current_readiness(self):
        accepted = {'registered': True, 'service': 'a' * 32, 'revision': 2,
                    'discovery': {'state': 'partial', 'failure': None}}
        value = self.resource('transfer.observer', accepted)
        self.assertIsNone(watch_receipt(value, service='a' * 32, minimum_revision=3))
        with self.assertRaises(RuntimeError):
            watch_receipt(value, service='a' * 32, minimum_revision=2)
        accepted['discovery'] = {'state': 'complete'}
        value = self.resource('transfer.observer', accepted)
        self.assertIsNone(watch_receipt(value, service='a' * 32, minimum_revision=3))
        self.assertEqual(watch_receipt(value, service='a' * 32, minimum_revision=2), 2)

    def test_a_new_device_id_does_not_require_a_globally_ordered_epoch(self):
        original = self.subject()
        successor = dict(original, id="c" * 32, epoch=1)
        fresh_replug(original, successor)
        address = {"bus": 1, "device": 7}
        value = self.resource("transfer.device", {"handle": successor, "usb": address}, "a" * 32 + ":1")
        self.assertIsNotNone(device_resource(value, expected_handle=successor, expected_usb=address))

    def test_device_incarnation_must_match_the_full_handle_service_and_epoch(self):
        subject = self.subject()
        address = {"bus": 1, "device": 7}
        for incarnation in ("a" * 32, "b" * 32 + ":3", "a" * 32 + ":4", "a" * 32 + ":03"):
            with self.subTest(incarnation=incarnation), self.assertRaises(RuntimeError):
                value = self.resource("transfer.device", {"handle": subject, "usb": address}, incarnation)
                device_resource(value, expected_handle=subject, expected_usb=address)

    def listing(self):
        subject = {"mount": self.subject(), "relative_path": "DCIM"}
        scan = {"handle": dict(self.subject(), id="c" * 32), "offset": 1}
        value = {"object": subject,
                 "entries": [{"name": "photo.bin", "display_name": "photo.bin", "kind": "file", "size": 20}],
                 "cursor": scan, "completeness": {"state": "complete"}}
        return subject, value

    def test_terminal_enumeration_errors_cannot_become_empty_success(self):
        subject, value = self.listing()
        for state in ({"state": "failed", "failure": {"kind": "io"}},
                      {"state": "partial", "failure": None}, {}, {"state": "complete", "failure": None}):
            with self.subTest(state=state):
                invalid = dict(value, entries=[], cursor=None, completeness=state)
                with self.assertRaises(RuntimeError):
                    listing_page(invalid, object_ref=subject, cursor=None, seen=set())

    def test_listing_pages_require_one_coherent_scan_and_unique_names(self):
        subject, first = self.listing()
        entries, cursor = listing_page(first, object_ref=subject, cursor=None, seen=set())
        self.assertEqual(len(entries), 1)
        second = deepcopy(first)
        second["entries"][0]["name"] = "another.bin"
        second["cursor"]["offset"] = 2
        listing_page(second, object_ref=subject, cursor=cursor, seen={"photo.bin"})
        for fault in ("scan", "offset", "duplicate", "foreign", "empty-continuation"):
            with self.subTest(fault=fault):
                invalid = deepcopy(second)
                if fault == "scan": invalid["cursor"]["handle"]["id"] = "d" * 32
                elif fault == "offset": invalid["cursor"]["offset"] = 1
                elif fault == "duplicate": invalid["entries"][0]["name"] = "photo.bin"
                elif fault == "foreign": invalid["object"]["mount"]["epoch"] += 1
                else: invalid["entries"] = []
                with self.assertRaises(RuntimeError):
                    listing_page(invalid, object_ref=subject, cursor=cursor, seen={"photo.bin"})

    def test_an_entry_may_state_one_real_modification_date(self):
        subject, value = self.listing()
        value["cursor"] = None
        value["entries"][0]["modified"] = 1_700_000_000
        entries, _ = listing_page(value, object_ref=subject, cursor=None, seen=set())
        self.assertEqual(entries[0]["modified"], 1_700_000_000)
        for date in (None, 0, -1, 2**63, True, "yesterday"):
            with self.subTest(date=date), self.assertRaises(RuntimeError):
                invalid = deepcopy(value)
                invalid["entries"][0]["modified"] = date
                listing_page(invalid, object_ref=subject, cursor=None, seen=set())
        value["entries"][0]["created"] = 1
        with self.assertRaises(RuntimeError):
            listing_page(value, object_ref=subject, cursor=None, seen=set())

    def test_a_listing_continues_past_any_number_of_entries(self):
        subject, value = self.listing()
        seen = {str(index) for index in range(5000)}
        value["cursor"]["offset"] = 5001
        previous = dict(value["cursor"], offset=5000)
        _, cursor = listing_page(value, object_ref=subject, cursor=previous, seen=seen)
        self.assertEqual(cursor["offset"], 5001)

    def test_continuation_without_failure_does_not_certify_the_terminal_page(self):
        subject, value = self.listing()
        value["completeness"] = {"state": "partial", "failure": None}
        _, cursor = listing_page(value, object_ref=subject, cursor=None, seen=set())
        final = dict(value, entries=[], cursor=None)
        with self.assertRaises(RuntimeError):
            listing_page(final, object_ref=subject, cursor=cursor, seen={"photo.bin"})
        final["completeness"] = {"state": "complete"}
        listing_page(final, object_ref=subject, cursor=cursor, seen={"photo.bin"})


class NativeProbeParserContracts(unittest.TestCase):
    def run_probe(self, request, mountinfo, *, ticks=(0.0, 0.0, 5.0), poll=None):
        real_open = open
        def open_file(path, *args, **kwargs):
            if path == "/proc/self/mountinfo":
                return io.BytesIO((mountinfo() if callable(mountinfo) else mountinfo).encode())
            return real_open(path, *args, **kwargs)
        output = io.StringIO()
        with mock.patch("builtins.open", side_effect=open_file), \
                mock.patch.object(sys, "argv", ["probe", json.dumps(request)]), \
                mock.patch("signal.signal"), mock.patch("signal.setitimer"), \
                mock.patch("time.monotonic", side_effect=ticks), \
                mock.patch("select.select", side_effect=lambda *args: poll() if poll else ([], [], [])), \
                redirect_stdout(output):
            exec(compile(NAMESPACE_PROBE, "ordinary-mtp-probe", "exec"), {"__name__": "__main__"})
        return json.loads(output.getvalue())

    def test_actual_probe_decodes_escaped_mountinfo_and_rejects_invalid_paths(self):
        # Real bounded file opens, with only the kernel mountinfo document
        # replaced. This proves parser behavior, never USB or FUSE behavior.
        with tempfile.TemporaryDirectory(prefix="transfer-probe-") as temporary:
            bridge = Path(temporary) / "space tab\t newline\n backslash\\"
            mapped = bridge / "device"
            mapped.mkdir(parents=True)
            atomic_file.write_bytes(mapped / "sample", b"native parser witness\x00")
            def escaped(text):
                return text.replace("\\", "\\134").replace(" ", "\\040").replace("\t", "\\011").replace("\n", "\\012")
            document = "30 20 0:50 / " + escaped(str(bridge)) + " rw,nodev - fuse.gvfsd-fuse fake\\040source rw\n"
            request = {"allocation": "a" * 32, "bridge_root": str(bridge), "mapped_root": str(mapped),
                       "paths": ["sample"], "absent": False, "seconds": 5}
            value = self.run_probe(request, document)
            identity = validate_namespace_probe(value, allocation="a" * 32, bridge_root=str(bridge),
                                               mapped_root=str(mapped), payloads={"sample": b"native parser witness\x00"})
            self.assertEqual(identity[-1], "fake source")
            for path in ("sample\x00suffix", "../sample", "/sample", "device//sample"):
                with self.subTest(path=path), self.assertRaises(RuntimeError):
                    self.run_probe(dict(request, paths=[path]), document)
            with self.assertRaises(RuntimeError):
                self.run_probe(request, document.replace("\\040", "\\777", 1))
            with self.assertRaises(RuntimeError):
                self.run_probe(request, document.replace(" rw,nodev ", " ro,nodev "))

    def test_disconnect_requires_absent_logical_root_and_retained_writable_bridge(self):
        with tempfile.TemporaryDirectory(prefix="transfer-disconnect-") as temporary:
            bridge, mapped = Path(temporary), Path(temporary) / 'device'
            document = f'30 20 0:50 / {bridge} rw,nodev - fuse.gvfsd-fuse original rw\n'
            request = {'allocation': 'a' * 32, 'bridge_root': str(bridge), 'mapped_root': str(mapped),
                       'paths': [], 'absent': True, 'seconds': 5}
            value = self.run_probe(request, document)
            validate_namespace_probe(value, allocation='a' * 32, bridge_root=str(bridge),
                                     mapped_root=str(mapped), payloads={}, expect_absence=True)
            mapped.mkdir()
            with self.assertRaises(RuntimeError):
                self.run_probe(request, document)
            mapped.rmdir()
            with self.assertRaises(RuntimeError):
                self.run_probe(request, '')
            with self.assertRaises(RuntimeError):
                validate_namespace_probe(dict(value, logical_absent=False), allocation='a' * 32,
                                         bridge_root=str(bridge), mapped_root=str(mapped),
                                         payloads={}, expect_absence=True)
            with mock.patch('os.open', side_effect=PermissionError(13, 'permission denied')):
                with self.assertRaises(PermissionError):
                    self.run_probe(request, document)


    def test_disconnect_waits_for_exact_retirement_and_rechecks_original_bridge(self):
        with tempfile.TemporaryDirectory(prefix='transfer-disconnect-late-') as temporary:
            bridge, mapped = Path(temporary), Path(temporary) / 'device'
            original = f'30 20 0:50 / {bridge} rw,nodev - fuse.gvfsd-fuse original rw\n'
            request = {'allocation': 'a' * 32, 'bridge_root': str(bridge), 'mapped_root': str(mapped),
                       'paths': [], 'absent': True, 'seconds': 5}
            mapped.mkdir()
            value = self.run_probe(request, original, ticks=(0.0, 0.0, 1.0), poll=mapped.rmdir)
            validate_namespace_probe(value, allocation='a' * 32, bridge_root=str(bridge),
                                     mapped_root=str(mapped), payloads={}, expect_absence=True)
            mapped.mkdir()
            documents = [original]
            def replaced():
                mapped.rmdir()
                documents[0] = original.replace('0:50', '0:51')
            with self.assertRaises(RuntimeError):
                self.run_probe(request, lambda: documents[0], ticks=(0.0, 0.0, 1.0), poll=replaced)


if __name__ == "__main__":
    unittest.main()

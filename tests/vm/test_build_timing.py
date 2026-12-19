"""Build wait boundaries, failure evidence and diagnostic-only marker contract."""
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import atomic_file

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("build_timing", ROOT / "scripts/build_timing.py")
timing = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(timing)


class BuildTimingTests(unittest.TestCase):
    def test_non_object_evidence_is_unavailable_and_does_not_block_markers(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            directory = root / ".artifacts/build-timings"
            directory.mkdir(parents=True)
            for value in ([], "private content", 42, None):
                atomic_file.write_text(directory / "latest-broker.json", json.dumps(value))
                atomic_file.write_text(directory / "latest-script.json", json.dumps(value))
                self.assertEqual(timing.report(root)["evidence"], "unavailable")
                timing.mark(root, "a" * 32, "gate", "start")
                self.assertNotIn("private content", (directory / "latest-script.json").read_text())

    def test_markers_are_bounded_ordered_and_do_not_copy_content(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            attempt = "a" * 32
            with patch.object(timing.time, "monotonic_ns", side_effect=[10, 20, 30, 40]):
                timing.mark(root, attempt, "source_before", "start")
                timing.mark(root, attempt, "source_before", "succeeded")
                timing.mark(root, attempt, "gate", "start")
                timing.mark(root, attempt, "gate", "failed")
            path = root / ".artifacts/build-timings/latest-script.json"
            record = json.loads(path.read_text())
            self.assertEqual(record["stages"]["gate"], {"start_ns": 30, "end_ns": 40, "outcome": "failed"})
            self.assertEqual(record["stages"]["source_after"]["outcome"], "skipped")
            record["private"] = "user content"
            atomic_file.write_text(path, json.dumps(record))
            timing.mark(root, attempt, "source_after", "start")
            self.assertNotIn("user content", path.read_text())
            self.assertLess(path.stat().st_size, timing.MAX_BYTES)

    def test_cancelled_and_incomplete_are_distinct_from_skipped(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            timing.mark(root, "b" * 32, "gate", "start")
            path = root / ".artifacts/build-timings/latest-script.json"
            self.assertEqual(json.loads(path.read_text())["stages"]["gate"]["outcome"], "running")
            timing.mark(root, "b" * 32, "gate", "cancelled")
            self.assertEqual(json.loads(path.read_text())["stages"]["gate"]["outcome"], "cancelled")
            timing.mark(root, "c" * 32, "source_before", "start")
            self.assertEqual(json.loads(path.read_text())["stages"]["gate"]["outcome"], "skipped")

    def test_missing_or_invalid_identity_never_creates_a_record(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for identity in ("", "../secret", "x" * 32):
                timing.mark(root, identity, "gate", "start")
            self.assertFalse((root / ".artifacts").exists())
            command = '. "$1/scripts/build-timing.sh"; build_timing gate start'
            subprocess.run(["/bin/sh", "-c", command, "sh", str(ROOT)], cwd=root,
                           env={"PATH": "/nonexistent", "ROOT": str(ROOT)}, check=True)
            self.assertFalse((root / ".artifacts").exists())

    def test_nested_intervals_are_not_added_to_the_outer_wait(self):
        identity = {"attempt": "d" * 32, "revision": "e" * 40, "admitted_ns": 3_000_000_000, "operation": "acceptance"}
        client = {"identity": identity, "start_ns": 1_000_000_000, "end_ns": 13_000_000_000}
        broker = {"identity": identity, "outcome": "succeeded", "end_ns": 14_000_000_000}
        script = {"attempt": identity["attempt"], "stages": {
            "gate": {"start_ns": 5_000_000_000, "end_ns": 11_000_000_000},
            "profile_finalization": {"start_ns": 10_000_000_000, "end_ns": 11_000_000_000}}}
        report = timing.summarize(client, broker, script)
        self.assertEqual(report["client_total_seconds"], 12)
        self.assertEqual(report["client_wait_partition_seconds"], {
            "queue_connect_and_client_setup": 2, "nested_test_all_invocation": 6,
            "active_outside_test_all": 4})
        self.assertEqual(sum(report["client_wait_partition_seconds"].values()), 12)
        # Neither the nested summary nor the post-response epilogue widens total.
        self.assertEqual(timing.summarize(None, broker, script)["client_total_seconds"], None)
        client["identity"] = {**identity, "attempt": "f" * 32}
        self.assertEqual(timing.summarize(client, broker, script)["client_evidence"], "unavailable_for_this_attempt")

    def test_every_operation_the_broker_names_is_summarized(self):
        for operation in ("acceptance", "flake_gate", "profile_light", "focused_vm_desktop"):
            identity = {"attempt": "d" * 32, "revision": "e" * 40, "admitted_ns": 3_000_000_000,
                        "operation": operation}
            broker = {"identity": identity, "outcome": "succeeded", "end_ns": 14_000_000_000}
            with self.subTest(operation=operation):
                self.assertEqual(timing.summarize(None, broker, None)["identity"]["operation"], operation)

    def test_a_stage_the_gate_no_longer_marks_is_never_recorded(self):
        # The gate waited for a capacity slot before the Test Worker Pool;
        # nothing marks that wait now, and an older script's marker is refused.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            timing.mark(root, "a" * 32, "gate_slot_queue", "start")
            self.assertFalse((root / ".artifacts").exists())

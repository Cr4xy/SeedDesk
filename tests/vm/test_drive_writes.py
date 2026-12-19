"""
Tests `vm_acceptance/drive_writes.py` without starting QEMU.
Drives `Guest.record_drive_writes` directly with documented `query-blockstats` replies and a
`StandIn` guest across all exit paths.
"""

from __future__ import annotations

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from contextlib import redirect_stdout

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import check_observation  # noqa: E402
from vm_acceptance import drive_writes  # noqa: E402
from vm_acceptance.guest import Guest  # noqa: E402

BLOCKSTATS = {"return": [
    {"device": "virtio0", "node-name": "#block123", "qdev": "/machine/peripheral-anon/device[0]/virtio-backend",
     "stats": {"rd_bytes": 100, "wr_bytes": 4096, "rd_operations": 1, "wr_operations": 2,
               "flush_operations": 3, "wr_total_time_ns": 99}},
    {"device": "", "node-name": "ide2-cd0-node", "stats": {"rd_bytes": 7, "wr_bytes": 0}},
    {"device": "/dev/sda", "stats": {"wr_bytes": 1}},
    {"device": "virtio1"},
]}


class QmpSession:
    def __init__(self, answer):
        self.answer = answer
        self.commands: list[str] = []

    def execute(self, command, arguments=None):
        self.commands.append(command)
        if isinstance(self.answer, BaseException):
            raise self.answer
        return self.answer


class StandIn:

    record_drive_writes = Guest.record_drive_writes

    def __init__(self, work: Path, process, answer):
        self.args = SimpleNamespace(mode="full")
        self.work = work
        self.process = process
        self.planned_cases = ("idle-lock", "shutdown")
        self.qmp_session = QmpSession(answer)
        self._qemu_incarnation = 1
        self._drive_writes_recorded = 0


class DriveWriteTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.work = self.directory / "work"
        self.work.mkdir()
        self.output = self.directory / "output"
        self.output.mkdir()

    def records(self, directory: Path) -> list[dict]:
        path = directory / drive_writes.FILE
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def test_blockstats_are_reduced_to_plain_drive_names_and_counters(self) -> None:
        self.assertEqual(drive_writes.drives_from_blockstats(BLOCKSTATS), [
            {"drive": "virtio0", "read_bytes": 100, "written_bytes": 4096, "read_operations": 1,
             "write_operations": 2, "flush_operations": 3},
            {"drive": "ide2-cd0-node", "read_bytes": 7, "written_bytes": 0},
        ])
        self.assertIsNone(drive_writes.drives_from_blockstats({"error": {"class": "GenericError"}}))

    def test_a_record_is_what_the_check_history_keeps(self) -> None:
        document = drive_writes.run_document("full", ("idle-lock",), 1,
                                             drive_writes.drives_from_blockstats(BLOCKSTATS))
        self.assertEqual(check_observation.normalize_vm_run(document), document)
        exited = drive_writes.run_document("full", ("idle-lock",), 2, None, drive_writes.EXITED)
        self.assertEqual(check_observation.normalize_vm_run(exited), exited)

    def test_a_running_guest_is_asked_once_and_recorded_beside_its_evidence_and_in_its_job(self) -> None:
        process = subprocess.Popen(["sleep", "infinity"])
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        guest = StandIn(self.work, process, BLOCKSTATS)
        environment = {drive_writes.OUTPUT_ENVIRONMENT: os.fspath(self.output)}
        original = dict(os.environ)
        os.environ.update(environment)
        self.addCleanup(lambda: (os.environ.clear(), os.environ.update(original)))
        printed = io.StringIO()
        with redirect_stdout(printed):
            guest.record_drive_writes()
            guest.record_drive_writes()
        self.assertEqual(guest.qmp_session.commands, ["query-blockstats"], "one incarnation is recorded once")
        [record] = self.records(self.work)
        self.assertEqual(self.records(self.output), [record])
        self.assertEqual((record["mode"], record["cases"], record["incarnation"]),
                         ("full", ["idle-lock", "shutdown"], 1))
        self.assertEqual(record["drives"][0]["written_bytes"], 4096)
        self.assertIn("virtio0 wrote 4096 bytes in 2 writes, 3 flushes", printed.getvalue())

    def test_each_line_says_where_the_guests_overlay_is_and_its_size(self) -> None:
        # Review 50 AF.3: the scheduler adds an overlay the harness put on disk to what the run held; the Worker reads
        # its placement and size from this line.
        process = subprocess.Popen(["sleep", "infinity"])
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        overlay = self.work / "guest.qcow2"
        atomic_file.write_bytes(overlay, b"x" * 8192)
        guest = StandIn(self.work, process, BLOCKSTATS)
        guest._overlay = (overlay, "disk", 4 << 30)
        with redirect_stdout(io.StringIO()):
            guest.record_drive_writes()
        [record] = self.records(self.work)
        self.assertEqual(record["overlay"], {"placement": "disk", "allocated_bytes": overlay.stat().st_blocks * 512,
                                             "planned_bytes": 4 << 30})
        self.assertGreaterEqual(record["overlay"]["allocated_bytes"], 8192)
        self.assertEqual(drive_writes.overlay_document(self.work / "gone.qcow2", "ram", 1 << 30),
                         {"placement": "ram", "allocated_bytes": None, "planned_bytes": 1 << 30})

    def test_a_guest_that_powered_off_or_a_monitor_that_failed_is_unobserved_never_zero(self) -> None:
        exited = subprocess.Popen(["true"])
        exited.wait()
        guest = StandIn(self.work, exited, BLOCKSTATS)
        with redirect_stdout(io.StringIO()):
            guest.record_drive_writes()
        self.assertEqual(guest.qmp_session.commands, [], "no request to a QEMU that is gone")
        running = subprocess.Popen(["sleep", "infinity"])
        self.addCleanup(running.wait)
        self.addCleanup(running.kill)
        failing = StandIn(self.work, running, RuntimeError("QMP closed"))
        with redirect_stdout(io.StringIO()):
            failing.record_drive_writes()
        self.assertEqual([(record["drives"], record["unobserved"]) for record in self.records(self.work)],
                         [(None, drive_writes.EXITED), (None, drive_writes.UNANSWERED)])
        # A guest that never launched QEMU ran nothing.
        never = StandIn(self.directory, None, BLOCKSTATS)
        never.record_drive_writes()
        self.assertFalse((self.directory / drive_writes.FILE).exists())

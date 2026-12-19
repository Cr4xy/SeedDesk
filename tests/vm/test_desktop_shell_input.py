"""Controlled kernel, consumption, frame and pixel schedules for the shell smoke.

Only the guest/kernel endpoints are scripted. The exact owned join, frame parser,
original baseline, scanout pixel reader and fixture cleanup run unchanged.
"""
from contextlib import redirect_stdout
from copy import deepcopy
from dataclasses import replace
import io
import json
from pathlib import Path
import shlex
import tempfile
import unittest
from unittest.mock import patch

from physical_input_service import InputFailure
from vm_acceptance.causal_wait import ConditionExpired
from vm_acceptance.configuration import Clock
from vm_acceptance import desktop_shell_input_experiments as shell
from vm_acceptance.focused_desktop_fixture_backend import GuestFocusedDesktopFixtures
from vm_acceptance.input_receipts import InputEvidenceError
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
from vm_acceptance.visual import frames_differ_beyond_the_caret_and_clock
from vm_acceptance.visual_constants import (
    CURSOR_BOTTOM_ROW, CURSOR_FILL_COLOR, CURSOR_OUTLINE_COLOR, CURSOR_TOP_ROW,
)
import atomic_file


SIZE = (320, 200)
BEFORE = (130, 70)
TARGET = (146, 81)


def pixels(path, hotspot=BEFORE, *, noise=False, dimensions=SIZE):
    width, height = dimensions
    value = bytearray(bytes((32, 96, 208)) * width * height)

    def put(x, y, color):
        offset = (y * width + x) * 3
        value[offset:offset + 3] = bytes(color)

    if hotspot is not None:
        x, y = hotspot
        for row in range(CURSOR_TOP_ROW, CURSOR_BOTTOM_ROW + 1):
            put(x - 1, y + row, CURSOR_OUTLINE_COLOR)
            put(x + row + 1, y + row, CURSOR_OUTLINE_COLOR)
            for column in range(row):
                put(x + column, y + row, CURSOR_FILL_COLOR)
    if noise:
        for y in range(10, 25):
            for x in range(10, 25):
                put(x, y, (90, 30, 150))
    atomic_file.write_bytes(path, f"P6\n{width} {height}\n255\n".encode() + value)
    return path


def completed(submission, serial, *, point=TARGET, pending=False, kind="scanout"):
    return {"submission": submission, "composition": {
        "state_revision": submission, "scene_revision": submission,
        "pointer": dict(zip(("x", "y"), point)),
        "dispatched_pointer": dict(zip(("x", "y"), point)),
        "generation_motion_pending": pending,
        "consumed_input": {"source_epoch": 7, "serial": serial}},
        "completion": {"kind": "scanout", "sequence": submission + 20,
                       "device": 226, "connector": 31, "crtc": 6, "raw_sequence": None}
        if kind == "scanout" else {"kind": kind}}


class World:
    def __init__(self, work, fault=None):
        self.work, self.fault = work, fault
        self.observation_authority = ObservationAuthority()
        self.now = 0.0
        self.clock = Clock(lambda: self.now, self.advance)
        self.owners, self.trace, self.reports = [], [], []
        self.ordinal = 0
        self.acked = False
        self.consumption_reads = self.frame_reads = self.pixel_reads = 0
        self.frame = completed(1, 1, point=BEFORE)
        self.session = "broker"
        self.output_incarnation = 3
        self.qemu_commands = []

    def qmp(self, command, arguments):
        self.qemu_commands.append((command, deepcopy(arguments)))
        return {"return": {}}

    def advance(self, seconds):
        self.now += seconds

    def deadline(self):
        return Deadline.after(2, dilate=False, clock=self.clock)

    def observe_desktop(self):
        self.trace.append("observe")
        generation = "applied"
        if self.ordinal == 2 and not self.acked:
            self.consumption_reads += 1
            if self.consumption_reads < 3:
                generation = "pending"
        if self.acked and self.ordinal == 2:
            self.frame_reads += 1
            self.frame = (completed(2, 1) if self.frame_reads == 1 or self.fault == "old_prefix"
                          else completed(3, 2))
            if self.fault == "wrong_direction":
                self.frame = completed(3, 2, point=(120, 60))
            if self.fault == "pending_motion":
                self.frame = completed(3, 2, pending=True)
            if self.fault == "wrong_dispatched_pointer":
                self.frame = completed(3, 2)
                self.frame["composition"]["dispatched_pointer"] = {"x": 120, "y": 60}
            if self.fault == "readback":
                self.frame = completed(3, 2, kind="readback")
        event = {"source_epoch": 7, "serial": self.ordinal,
                 "device_incarnation": 4, "device_serial": self.ordinal,
                 "kernel_device": 123, "kernel_input_id": 789,
                 "source_micros": 123456 if self.ordinal == 2 else None,
                 "kind": {0: "device_added", 1: "device_added", 2: "pointer_motion",
                          3: "device_removed"}[self.ordinal]}
        progress = {"event": event, "broker_routed": True, "generation": generation}
        value = {"schema": 1, "session_id": self.session, "scene_revision": 999 + self.frame_reads,
                 "outputs": [{"name": shell.OUTPUT, "index": 0, "scale_percent": 100,
                              "primary": True, "geometry": {"x": 0, "y": 0,
                              "width": SIZE[0], "height": SIZE[1]},
                              "rendering": {"incarnation": self.output_incarnation,
                                            "completed": deepcopy(self.frame)}}],
                 "input": {"source_epoch": 7, "ordered": True, "history_truncated": False,
                           "events": [progress] if self.ordinal else [],
                           "devices": [progress] if self.ordinal else [],
                           "settled": {"source_epoch": 7, "serial": 1 if generation == "pending"
                                       else self.ordinal} if self.ordinal else None}}
        if self.acked:
            if self.fault == "session":
                value["session_id"] = "replacement"
            elif self.fault == "source":
                value["input"]["source_epoch"] = 8
            elif self.fault == "output":
                value["outputs"][0]["rendering"]["incarnation"] = 4
            elif self.fault == "foreign_output":
                value["outputs"][0]["name"] = "card1-Virtual-1"
        return value

    def hmp(self, command):
        parts = shlex.split(command)
        assert parts[0] == "screendump" and parts[2] == "display0"
        self.trace.append("pixels_after" if self.acked else "pixels_before")
        point, noise = BEFORE, False
        if self.qemu_commands:
            self.pixel_reads += 1
            point = (210, 120) if self.pixel_reads > 1 else BEFORE
            noise = self.pixel_reads == 1
            if self.fault == "lost_qemu":
                point, noise = BEFORE, True
        if self.acked:
            self.pixel_reads += 1
            point = TARGET if self.pixel_reads > 1 else BEFORE
            if self.fault in {"stale_pixels", "unrelated_damage"}:
                point, noise = BEFORE, self.fault == "unrelated_damage"
            if self.fault == "late_output_replacement":
                self.output_incarnation = 4
        pixels(Path(parts[1]), point, noise=noise)

    def producer_type(self):
        world = self

        class Producer:
            def __init__(self, guest, *, kind):
                assert guest is world and kind == "relative"
                self.join = None
                self.retired = False

            def start(self, *, deadline):
                assert self in world.owners
                world.trace.append("start")
                if world.fault == "start":
                    raise InputFailure("disconnected")
                world.ordinal = 1
                return {"schema": 1, "allocation": "a" * 32, "kernel_device": 123,
                        "kernel_input_id": 789, "clock": "monotonic", "repeat": "disabled",
                        "produced_reports": 0, "device_kind": "relative"}

            def bind(self, join, *, deadline):
                self.join = join
                world.trace.append("bind")

            def emit(self, batch, report, *, deadline):
                self.join.admit(batch, report)
                world.reports.append((batch, deepcopy(report)))
                world.trace.append("emit")
                world.ordinal = 2
                self.witness = {"schema": 1, **self.join.binding, "batch_id": batch,
                                "clock": "monotonic", "produced_reports": batch,
                                "reports": [[[123456, *edge] for edge in [*report, [0, 0, 0]]]]}
                if world.fault == "foreign_witness":
                    self.witness["allocation"] = "b" * 32
                if world.fault == "lost_emit":
                    raise InputFailure("disconnected")

            def consumed(self, observation):
                receipt = self.join.consumed(observation, self.witness)
                if receipt is not None and world.fault == "foreign_receipt":
                    return replace(receipt, device=replace(receipt.device, session="foreign"))
                return receipt

            def acknowledge(self, receipt, *, deadline):
                self.join.acknowledgement(receipt)
                if world.fault == "lost_ack":
                    raise InputFailure("disconnected")
                self.join.acknowledged(receipt)
                world.trace.append("ack")
                world.acked = True
                if world.fault == "observer":
                    world.observation_authority.invalidate()

            def retire(self, *, deadline):
                if self.retired:
                    return
                if self.join is not None:
                    self.join.retire()
                self.retired = True
                world.trace.append("retire")
                if world.fault != "missing_removal":
                    world.ordinal = 3

        return Producer


class ShellInputContracts(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.before = pixels(self.work / "before.ppm")

    def exercise(self, world):
        with patch.object(shell, "PhysicalInputProducer", world.producer_type()):
            return shell.verify_owned_pointer_motion(world, world.owners, self.before,
                                                     deadline=world.deadline())

    def retire(self, world):
        fixture = GuestFocusedDesktopFixtures(world, None, None, None, None)
        fixture._physical_input_owners = world.owners
        fixture._session_started = True
        fixture.retire_dependents(deadline=world.deadline())
        self.assertTrue(fixture._session_started)
        self.assertTrue(all(owner.retired for owner in world.owners))

    def test_delayed_consumer_frame_and_pixels_keep_one_report_and_the_original_baseline(self):
        world = World(self.work)
        output = io.StringIO()
        with redirect_stdout(output):
            moved = self.exercise(world)
        self.assertEqual(world.reports, [(1, [[2, 0, 16], [2, 1, 11]])])
        self.assertEqual(world.consumption_reads, 3)
        self.assertGreaterEqual(world.frame_reads, 3)
        self.assertEqual(world.pixel_reads, 2)
        self.assertGreater(world.now, 0)
        self.assertTrue(shell.arrow_at(moved, TARGET, SIZE))
        self.assertLess(world.trace.index("pixels_before"), world.trace.index("emit"))
        self.assertLess(world.trace.index("ack"), world.trace.index("pixels_after"))
        self.assertLess(world.trace.index("pixels_after"), world.trace.index("retire"))
        evidence = json.loads(output.getvalue().removeprefix("shell_input_witness "))
        self.assertEqual((evidence["baseline_submission"], evidence["submission"],
                          evidence["sampled_prefix"], evidence["consumed_serial"]), (1, 3, 2, 2))
        self.assertEqual(evidence["removed_device_serial"], 3)
        self.retire(world)

    def test_qemu_motion_keeps_exact_device_axes_and_waits_for_the_arrow(self):
        world = World(self.work)
        moved = shell.verify_qemu_pointer_motion(world, self.before, deadline=world.deadline())
        self.assertEqual(world.qemu_commands, [("input-send-event", {
            "events": [
                {"type": "rel", "data": {"axis": "x", "value": 80}},
                {"type": "rel", "data": {"axis": "y", "value": 50}}]})])
        self.assertEqual(world.pixel_reads, 2)
        self.assertTrue(shell.arrow_at(moved, (210, 120), SIZE))
        self.assertEqual(world.owners, [])

    def test_lost_qemu_motion_never_passes_on_unrelated_damage_or_replays(self):
        world = World(self.work, "lost_qemu")
        with self.assertRaises((ConditionExpired, OperationExpired)):
            shell.verify_qemu_pointer_motion(world, self.before, deadline=world.deadline())
        self.assertEqual(len(world.qemu_commands), 1)
        self.assertGreater(world.pixel_reads, 1)
        self.assertEqual(world.owners, [])

    def test_unrelated_damage_passes_the_old_inequality_but_not_the_target_arrow(self):
        noisy = pixels(self.work / "noise.ppm", noise=True)
        self.assertTrue(frames_differ_beyond_the_caret_and_clock(self.before, noisy))
        self.assertFalse(shell.arrow_at(noisy, TARGET, SIZE))
        world = World(self.work, "unrelated_damage")
        with redirect_stdout(io.StringIO()), self.assertRaises((ConditionExpired, OperationExpired)):
            self.exercise(world)
        self.assertEqual(len(world.reports), 1)
        self.assertGreater(world.pixel_reads, 1)
        self.retire(world)

    def test_new_consumed_frame_never_certifies_stale_pixels(self):
        world = World(self.work, "stale_pixels")
        output = io.StringIO()
        with redirect_stdout(output), self.assertRaises((ConditionExpired, OperationExpired)):
            self.exercise(world)
        self.assertTrue(world.acked)
        self.assertEqual(output.getvalue(), "")
        self.assertEqual(len(world.reports), 1)
        self.retire(world)

    def test_live_consumption_and_target_pixels_cannot_relabel_an_old_submitted_prefix(self):
        world = World(self.work, "old_prefix")
        with redirect_stdout(io.StringIO()), self.assertRaises((ConditionExpired, OperationExpired)):
            self.exercise(world)
        self.assertTrue(world.acked)
        self.assertEqual(world.pixel_reads, 0)
        self.assertEqual(len(world.reports), 1)
        self.retire(world)

    def test_session_source_output_and_observer_replacement_refuse_before_pixels(self):
        for fault in ("session", "source", "output", "foreign_output", "observer"):
            with self.subTest(fault=fault):
                world = World(self.work, fault)
                with redirect_stdout(io.StringIO()), self.assertRaises(StaleObservation):
                    self.exercise(world)
                self.assertEqual(world.pixel_reads, 0)
                self.assertEqual(len(world.reports), 1)
                self.retire(world)

    def test_output_replacement_during_screendump_cannot_publish_success(self):
        world = World(self.work, "late_output_replacement")
        output = io.StringIO()
        with redirect_stdout(output), self.assertRaises(StaleObservation):
            self.exercise(world)
        self.assertEqual(output.getvalue(), "")
        self.assertGreater(world.pixel_reads, 0)
        self.retire(world)

    def test_foreign_kernel_witness_and_unissued_receipt_cannot_be_acknowledged(self):
        for fault in ("foreign_witness", "foreign_receipt"):
            with self.subTest(fault=fault):
                world = World(self.work, fault)
                with redirect_stdout(io.StringIO()), self.assertRaises(InputEvidenceError):
                    self.exercise(world)
                self.assertFalse(world.acked)
                self.assertEqual(world.pixel_reads, 0)
                self.assertEqual(len(world.reports), 1)
                self.retire(world)

    def test_lost_start_emit_or_ack_keeps_custody_without_replaying_input(self):
        for fault in ("start", "lost_emit", "lost_ack"):
            with self.subTest(fault=fault):
                world = World(self.work, fault)
                with redirect_stdout(io.StringIO()), self.assertRaises(InputFailure):
                    self.exercise(world)
                self.assertEqual(len(world.owners), 1)
                self.assertEqual(len(world.reports), int(fault != "start"))
                self.assertEqual(world.pixel_reads, 0)
                self.retire(world)

    def test_wrong_direction_or_incomplete_pointer_adoption_cannot_start_pixel_wait(self):
        for fault in ("wrong_direction", "pending_motion", "wrong_dispatched_pointer"):
            with self.subTest(fault=fault):
                world = World(self.work, fault)
                with redirect_stdout(io.StringIO()), self.assertRaises(RuntimeError):
                    self.exercise(world)
                self.assertEqual(world.pixel_reads, 0)
                self.retire(world)

    def test_readback_is_not_a_scanout_completion(self):
        world = World(self.work, "readback")
        with redirect_stdout(io.StringIO()), self.assertRaises((ConditionExpired, OperationExpired)):
            self.exercise(world)
        self.assertEqual(world.pixel_reads, 0)
        self.retire(world)

    def test_missing_consumed_removal_is_not_successful_retirement_evidence(self):
        world = World(self.work, "missing_removal")
        output = io.StringIO()
        with redirect_stdout(output), self.assertRaises((ConditionExpired, OperationExpired)):
            self.exercise(world)
        self.assertEqual(output.getvalue(), "")
        self.assertTrue(world.owners[0].retired)
        self.retire(world)

    def test_arrow_requires_complete_matching_output_pixels(self):
        target = pixels(self.work / "target.ppm", TARGET)
        self.assertTrue(shell.arrow_at(target, TARGET, SIZE))
        self.assertFalse(shell.arrow_at(target, (TARGET[0] + 1, TARGET[1]), SIZE))
        wrong = pixels(self.work / "wrong.ppm", TARGET, dimensions=(321, 200))
        with self.assertRaises(StaleObservation):
            shell.arrow_at(wrong, TARGET, SIZE)
        atomic_file.write_bytes(target, target.read_bytes()[:-1])
        with self.assertRaises(RuntimeError):
            shell.arrow_at(target, TARGET, SIZE)

    def test_output_parser_rejects_foreign_duplicate_and_changed_geometry(self):
        world = World(self.work)
        for mutate in (
            lambda output: output.update(name="card1-Virtual-1"),
            lambda output: output.update(index=True),
            lambda output: output.update(scale_percent=125),
            lambda output: output["geometry"].update(x=10),
        ):
            value = world.observe_desktop()
            mutate(value["outputs"][0])
            with self.assertRaises((ValueError, StaleObservation)):
                shell._scanout_output(value, SIZE)
        value = world.observe_desktop()
        value["outputs"].append(deepcopy(value["outputs"][0]))
        with self.assertRaises(StaleObservation):
            shell._scanout_output(value, SIZE)

    def test_cleanup_keeps_borrowed_session_and_attempts_each_owner_after_failure(self):
        world = World(self.work)
        seen = []

        class Owner:
            def __init__(self, name, fail=False):
                self.name, self.fail = name, fail

            def retire(self, *, deadline):
                seen.append((self.name, deadline.remaining))
                if self.fail:
                    world.advance(deadline.remaining)
                    raise InputFailure("cleanup")

        fixture = GuestFocusedDesktopFixtures(world, None, None, None, None)
        fixture._physical_input_owners = [Owner("second"), Owner("first", fail=True)]
        fixture._session_started = True
        world.observation_authority.invalidate()
        with self.assertRaises(InputFailure):
            fixture.retire_dependents(deadline=world.deadline())
        self.assertEqual([name for name, _ in seen], ["first", "second"])
        self.assertTrue(all(seconds > 0 for _, seconds in seen))
        self.assertTrue(fixture._session_started)

"""
Tests vm_acceptance.guest_time, which subtracts cgroup full PSI stalls from wall time so 12-20 s
host memory-pressure freezes do not falsely fail guests.
Drives a manual wall clock and synthetic cgroup full pressure totals without reading the host
machine.
"""

from __future__ import annotations

import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
from vm_acceptance import configuration  # noqa: E402
from vm_acceptance.configuration import Clock  # noqa: E402
from vm_acceptance.guest_time import (  # noqa: E402
    CombinedStalls, GroupStalls, GuestTime, NANOS, QemuRunwait, full_total,
)
from vm_acceptance.operation import Deadline  # noqa: E402

MICROS = 1_000_000


class Group:

    def __init__(self, path: Path, *, cpu: int = 0, memory: int = 0, io: int = 0):
        self.path = path
        path.mkdir(parents=True)
        self.totals = {"cpu": cpu, "memory": memory, "io": io}
        self.write()

    def write(self) -> None:
        for name, full in self.totals.items():
            atomic_file.write_text(self.path / f"{name}.pressure",
                                   f"some avg10=0.00 avg60=0.00 avg300=0.00 total={full + 7}\n"
                                   f"full avg10=0.00 avg60=0.00 avg300=0.00 total={full}\n")

    def stall(self, seconds: float, *, resource: str = "cpu") -> None:
        self.totals[resource] += int(seconds * MICROS)
        self.write()


class ManualWall:

    def __init__(self, now: float = 1000.0):
        self.now = now

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


class GuestTimeTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.group = Group(self.root / "run-group" / "main")
        self.wall = ManualWall()
        self.counted = GuestTime(GroupStalls(self.group.path).seconds)
        self.clock = Clock(lambda: self.counted.at(self.wall.monotonic()), self.wall.sleep)

    def test_a_20_s_limit_over_30_s_in_which_the_guest_got_no_processor_has_not_run_out(self) -> None:
        deadline = Deadline.after(20, dilate=False, clock=self.clock)
        self.wall.now += 30
        self.group.stall(30)
        self.assertFalse(deadline.expired, "30 s in which the guest never ran used up a 20 s limit")
        self.assertAlmostEqual(deadline.remaining, 20.0)
        self.wall.now += 19.5
        self.assertFalse(deadline.expired)
        self.wall.now += 0.5
        self.assertTrue(deadline.expired, "20 s in which the guest ran did not end a 20 s limit")

    def test_waits_for_memory_and_the_disk_stop_it_as_a_wait_for_a_processor_does(self) -> None:
        deadline = Deadline.after(20, dilate=False, clock=self.clock)
        self.wall.now += 12
        self.group.stall(12, resource="memory")
        self.wall.now += 8
        self.group.stall(8, resource="io")
        self.assertAlmostEqual(deadline.remaining, 20.0)

    def test_an_idle_guest_counts_every_second_so_a_hang_is_still_ended(self) -> None:
        deadline = Deadline.after(20, dilate=False, clock=self.clock)
        self.wall.now += 20
        self.assertTrue(deadline.expired, "a guest that waited for nothing held its limit open")

    def test_overlapping_waits_never_move_it_backwards(self) -> None:
        # A task reading back a swapped-out page waits for memory and the disk at once: both totals grow.
        before = self.clock.monotonic()
        self.wall.now += 5
        self.group.stall(5, resource="memory")
        self.group.stall(5, resource="io")
        middle = self.clock.monotonic()
        self.assertEqual(middle, before, "an interval's waits counted more than the interval")
        self.wall.now += 3
        self.assertAlmostEqual(self.clock.monotonic() - middle, 3.0, msg="the excess of one interval was taken from the next")

    def test_a_group_whose_pressure_cannot_be_read_counts_the_wall_clock(self) -> None:
        counted = GuestTime(GroupStalls(self.root / "absent").seconds)
        start = counted.at(self.wall.now)
        self.assertEqual(counted.at(self.wall.now + 7), start + 7)
        self.assertEqual(counted.summary()["stalled_seconds"], 0.0)

    def test_its_first_reading_is_the_wall_clock_and_it_summarises_what_it_counted(self) -> None:
        self.assertEqual(self.clock.monotonic(), self.wall.now, "a deadline taken before it was installed moved")
        self.wall.now += 10
        self.group.stall(4)
        self.clock.monotonic()
        self.assertEqual(self.counted.summary(), {"wall_seconds": 10.0, "ran_seconds": 6.0, "stalled_seconds": 4.0})

    def test_the_harness_system_clock_counts_the_installed_guest_time(self) -> None:
        original = configuration.time
        configuration.time = self.wall
        self.addCleanup(setattr, configuration, "time", original)
        previous = configuration.count_guest_time(self.counted)
        self.addCleanup(configuration.count_guest_time, previous)
        deadline = Deadline.after(20, dilate=False)
        self.assertIs(deadline.clock, configuration.SYSTEM_CLOCK)
        self.wall.now += 30
        self.group.stall(30)
        self.assertFalse(deadline.expired, "the harness's own clock counted time in which the guest never ran")
        self.assertIs(configuration.count_guest_time(previous), self.counted)
        self.assertTrue(deadline.expired, "the wall clock did not return once guest time was removed")


class ForkedWorkerTests(unittest.TestCase):
    def test_a_forked_child_takes_a_lock_of_its_own(self) -> None:
        # A VM job's mode worker is forked while other harness threads may be reading the clock: the child's copy of
        # their held lock would never be released, and every limit in the child would wait for ever.
        from vm_acceptance import guest_time
        held = guest_time._LOCK
        self.addCleanup(setattr, guest_time, "_LOCK", held)
        with held:
            guest_time._new_lock_in_child()
            self.assertIsNot(guest_time._LOCK, held)
            self.assertTrue(guest_time._LOCK.acquire(blocking=False), "the child's lock was taken")
            guest_time._LOCK.release()


class PressureReadingTests(unittest.TestCase):
    def test_only_the_full_line_counts(self) -> None:
        self.assertEqual(full_total("some avg10=1.00 avg60=0.50 avg300=0.10 total=900\n"
                                    "full avg10=0.20 avg60=0.10 avg300=0.00 total=300\n"), 300)
        # A kernel whose processor pressure has no `full` line for a group, and text that is no pressure file.
        self.assertIsNone(full_total("some avg10=1.00 avg60=0.50 avg300=0.10 total=900\n"))
        self.assertIsNone(full_total("full avg10=0.20 total=many\n"))

    def test_a_process_reads_its_own_group(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            Group(root / "cgroup" / "background" / "run-1" / "main", cpu=MICROS, memory=2 * MICROS, io=3 * MICROS)
            membership = root / "cgroup-of-self"
            atomic_file.write_text(membership, "0::/background/run-1/main\n")
            stalls = GroupStalls.of_process(membership=membership, root=root / "cgroup")
            self.assertEqual(stalls.group, root / "cgroup" / "background" / "run-1" / "main")
            self.assertEqual(stalls.seconds(), 6.0)
            atomic_file.write_text(membership, "1:name=systemd:/\n")
            self.assertIsNone(GroupStalls.of_process(membership=membership, root=root / "cgroup"))


class QemuRunwaitTests(unittest.TestCase):
    def _write_schedstat(self, proc: Path, pid: int, threads: dict[int, int]) -> None:
        for tid, wait_ns in threads.items():
            folder = proc / str(pid) / "task" / str(tid)
            folder.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(folder / "schedstat", f"1000000 {wait_ns} 10\n")

    def test_qemu_thread_runwait_stops_limits_even_when_group_full_cpu_psi_is_zero(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            group = Group(root / "cgroup" / "vm")
            proc = root / "proc"
            self._write_schedstat(proc, 4242, {4242: 0, 4243: 0})
            wall = ManualWall()
            stalls = CombinedStalls(GroupStalls(group.path), QemuRunwait(lambda: {4242}, proc=proc))
            counted = GuestTime(stalls.seconds)
            clock = Clock(lambda: counted.at(wall.monotonic()), wall.sleep)

            deadline = Deadline.after(10, dilate=False, clock=clock)
            wall.now += 8
            # One vCPU thread waited 6 s in the host runqueue while the harness kept cgroup `full` CPU PSI at 0.
            self._write_schedstat(proc, 4242, {4242: 0, 4243: 6 * NANOS})
            self.assertAlmostEqual(deadline.remaining, 8.0)

            # Both vCPUs waiting 4 s in a 5 s wall window must not double-count to 8 s.
            wall.now += 5
            self._write_schedstat(proc, 4242, {4242: 4 * NANOS, 4243: 10 * NANOS})
            self.assertAlmostEqual(deadline.remaining, 7.0)

            # An idle/hung guest accumulates zero runwait, so the limit still expires cleanly.
            wall.now += 7
            self.assertTrue(deadline.expired)

    def test_combined_stalls_does_not_double_count_cpu_full_psi_and_qemu_runwait(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            group = Group(root / "cgroup" / "vm")
            proc = root / "proc"
            self._write_schedstat(proc, 5150, {5150: 0})
            wall = ManualWall()
            stalls = CombinedStalls(GroupStalls(group.path), QemuRunwait(lambda: {5150}, proc=proc))
            counted = GuestTime(stalls.seconds)
            before = counted.at(wall.now)
            wall.now += 10
            group.stall(4, resource="cpu")
            self._write_schedstat(proc, 5150, {5150: 6 * NANOS})
            group.stall(1, resource="memory")
            after = counted.at(wall.now)
            # CPU stall takes max(4, 6) = 6 plus 1 s memory = 7 s stalled, so 3 s ran.
            self.assertAlmostEqual(after - before, 3.0)

    def test_caller_monotonic_uses_system_clock_unless_caller_replaced_time(self) -> None:
        import sys
        import types
        from vm_acceptance import margins

        self.assertIs(margins.caller_monotonic(sys._getframe(0)), configuration.SYSTEM_CLOCK.monotonic)

        fake_monotonic = lambda: 123.0  # noqa: E731
        fake_frame = types.SimpleNamespace(f_globals={"time": types.SimpleNamespace(monotonic=fake_monotonic)})
        self.assertIs(margins.caller_monotonic(fake_frame), fake_monotonic)

    def test_multiplexed_ssh_command_timeout_follows_guest_time(self) -> None:
        import subprocess
        from unittest import mock
        from vm_transport import MultiplexedSsh, TransportMetrics

        wall = ManualWall(500.0)
        group = Group(Path(tempfile.mkdtemp()) / "vm")
        self.addCleanup(lambda: __import__("shutil").rmtree(group.path.parent, ignore_errors=True))
        counted = GuestTime(GroupStalls(group.path).seconds)
        original_time = configuration.time
        configuration.time = wall
        self.addCleanup(setattr, configuration, "time", original_time)
        previous = configuration.count_guest_time(counted)
        self.addCleanup(configuration.count_guest_time, previous)

        calls = 0

        class SlowProcess:
            returncode = 0

            def poll(self):
                return None if calls < 3 else 0

            def communicate(self, timeout=None):
                nonlocal calls
                calls += 1
                if calls < 3:
                    # Wall advances by 5 s while the host stalls for 5 s: GuestTime must not advance.
                    wall.now += 5.0
                    group.stall(5.0)
                    raise subprocess.TimeoutExpired(["ssh"], timeout or 1.0)
                return ("ok", "")

            def terminate(self):
                pass

            def kill(self):
                pass

            def wait(self, timeout=None):
                return 0

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            master = mock.Mock()
            master.poll.return_value = None
            transport = MultiplexedSsh(
                root / "key", 22022, root / "known", root / "control", root / "ssh.log",
                TransportMetrics(), popen=mock.Mock(return_value=SlowProcess()),
            )
            transport._master = master
            # 10 s of stalled wall time must not trip a 2 s guest command timeout.
            completed = transport.command("true", timeout=2.0)
            self.assertEqual(completed.stdout, "ok")
            self.assertEqual(calls, 3)


if __name__ == "__main__":
    unittest.main()

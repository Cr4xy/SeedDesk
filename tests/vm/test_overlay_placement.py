"""Where a guest's throwaway overlay lives: in RAM while the host has room."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from vm_acceptance import failure_artifacts, overlay_placement
import atomic_file
from host_pressure import dilated
from lock_context import acquire_flock, LockMode, LockPurpose, release_flock

MIB = 1 << 20
RUN = "desktop-0b4a3c52-0d3e-4f5c-9c43-3f1a0f5b6a11"


class OverlayPlacement(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        base = Path(self.directory.name)
        self.work = base / f".{RUN}.active"
        self.work.mkdir()
        self.root = base / "shm" / "seeddesk-vm-overlays"
        self.root.parent.mkdir()
        self.record = base / "overlay-sizes.json"
        self.meminfo = base / "meminfo"
        # Placement is arithmetic over synthetic capacities; it allocates no
        # guest RAM. Keep the forecast and filesystem independent of /tmp.
        forecast = mock.patch.object(overlay_placement, "DEFAULT_OVERLAY_BYTES", 4 * MIB)
        capacity = mock.patch.object(overlay_placement.shutil, "disk_usage",
                                     return_value=mock.Mock(free=8 * MIB))
        forecast.start()
        capacity.start()
        self.addCleanup(forecast.stop)
        self.addCleanup(capacity.stop)

    def tearDown(self) -> None:
        for directory in list(overlay_placement._CAPACITY_LEASES):
            if directory.is_relative_to(Path(self.directory.name)):
                overlay_placement._release_capacity(directory)
        self.directory.cleanup()

    def host(self, total_mib: float, available_mib: float) -> None:
        atomic_file.write_text(self.meminfo,
            f"MemTotal:       {int(total_mib * MIB / 1024)} kB\n"
            f"MemFree:        1024 kB\n"
            f"MemAvailable:   {int(available_mib * MIB / 1024)} kB\n",
            encoding="ascii",
        )

    def place(self) -> tuple[Path, str]:
        return overlay_placement.place_overlay(
            self.work, "desktop", root=self.root, meminfo=self.meminfo, record=self.record
        )

    def test_a_host_with_room_puts_the_overlay_in_a_private_ram_directory(self) -> None:
        self.host(total_mib=100, available_mib=80)

        path, reason = self.place()

        self.assertEqual(path, self.root / RUN / "guest.qcow2")
        self.assertTrue(reason.startswith("in RAM:"), reason)
        for directory in (self.root, self.root / RUN):
            self.assertEqual(os.stat(directory).st_mode & 0o777, 0o700)

    def test_the_guests_own_memory_counts_against_the_share(self) -> None:
        # QEMU gives the guest its memory only after placement. An 8 GiB host
        # with 1.8 GiB in use looked roomy for a 2.2 GiB overlay until its
        # 3 GiB guest started; the overlay's writes then failed in the guest.
        self.host(total_mib=100, available_mib=60)
        path, reason = overlay_placement.place_overlay(
            self.work, "desktop", root=self.root, meminfo=self.meminfo, record=self.record,
            guest_memory=20 * MIB)
        self.assertEqual(path, self.root / RUN / "guest.qcow2", reason)
        overlay_placement._release_capacity(path.parent)
        path, reason = overlay_placement.place_overlay(
            self.work, "desktop", root=self.root, meminfo=self.meminfo, record=self.record,
            guest_memory=30 * MIB)
        self.assertEqual(path, self.work / "guest.qcow2")
        self.assertIn("the guest's", reason)
        self.assertIn("not below 70%", reason)

    def test_live_overlays_reserve_only_their_unwritten_growth(self) -> None:
        self.host(total_mib=100, available_mib=80)
        free = mock.Mock(free=6 * MIB)
        with mock.patch.object(overlay_placement.shutil, 'disk_usage', return_value=free):
            first, _ = self.place()
            other = self.work.with_name('.desktop-other.active')
            other.mkdir()
            path, reason = overlay_placement.place_overlay(other, 'desktop', root=self.root,
                meminfo=self.meminfo, record=self.record)
            self.assertEqual(path, other / 'guest.qcow2')
            self.assertEqual(overlay_placement._remaining_capacity(self.root), 4 * MIB)
            # Allocated blocks, rather than apparent qcow2 length, count as
            # already written; free tmpfs already excludes these bytes.
            real_stat = Path.stat
            def allocated(path, *args, **kwargs):
                if path == first:
                    return mock.Mock(st_mode=0o100600, st_blocks=3 * MIB // 512)
                return real_stat(path, *args, **kwargs)
            with mock.patch.object(Path, 'stat', allocated):
                self.assertEqual(overlay_placement._remaining_capacity(self.root), 1 * MIB)
                path, reason = overlay_placement.place_overlay(other, 'desktop', root=self.root,
                    meminfo=self.meminfo, record=self.record)
                self.assertEqual(overlay_placement._remaining_capacity(self.root), 5 * MIB)
            self.assertNotEqual(path, other / 'guest.qcow2')
            overlay_placement.retire_overlay(other, root=self.root, record=self.record)
            overlay_placement._release_capacity(first.parent)
            self.assertEqual(overlay_placement._remaining_capacity(self.root), 0)
            path, reason = overlay_placement.place_overlay(other, 'desktop', root=self.root,
                meminfo=self.meminfo, record=self.record)
            self.assertNotEqual(path, other / 'guest.qcow2')
            self.assertEqual(overlay_placement._remaining_capacity(self.root), 4 * MIB)
            self.assertFalse((first.parent / overlay_placement.CAPACITY_RECORD).exists())

    def test_capacity_lease_survives_with_an_inheriting_guest_until_it_exits(self) -> None:
        self.host(total_mib=100, available_mib=80)
        overlay, _ = self.place()
        guest = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()'],
                                 stdin=subprocess.PIPE,
                                 pass_fds=overlay_placement.capacity_pass_fds(self.work, root=self.root))
        try:
            overlay_placement._release_capacity(overlay.parent)
            self.assertEqual(overlay_placement._remaining_capacity(self.root), 4 * MIB)
        finally:
            guest.stdin.close()
            try:
                guest.wait(timeout=dilated(30))
            finally:
                if guest.poll() is None:
                    guest.kill()
                    guest.wait(timeout=dilated(30))
        self.assertEqual(overlay_placement._remaining_capacity(self.root), 0)
        self.assertFalse((overlay.parent / overlay_placement.CAPACITY_RECORD).exists())

    def test_free_space_is_sampled_inside_the_namespace_lock(self) -> None:
        self.host(total_mib=100, available_mib=80)
        def room(root):
            descriptor = os.open(root / 'placement.lock', os.O_RDWR)
            try:
                held = acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                                     purpose=LockPurpose.VM_OVERLAY_PLACEMENT)
                if held:
                    release_flock(descriptor)
                self.assertFalse(held, 'placement sampled capacity without exclusion')
            finally:
                os.close(descriptor)
            return mock.Mock(free=8 * MIB)
        with mock.patch.object(overlay_placement.shutil, 'disk_usage', side_effect=room):
            path, _ = self.place()
        self.assertNotEqual(path, self.work / 'guest.qcow2')

    def test_growth_above_the_expectation_never_creates_negative_commitments(self) -> None:
        self.host(total_mib=100, available_mib=80)
        first, _ = self.place()
        real_stat = Path.stat
        def allocated(path, *args, **kwargs):
            if path == first:
                return mock.Mock(st_mode=0o100600, st_blocks=8 * MIB // 512)
            return real_stat(path, *args, **kwargs)
        with mock.patch.object(Path, 'stat', allocated):
            self.assertEqual(overlay_placement._remaining_capacity(self.root), 0)

    def test_memory_in_use_below_the_limit_is_not_enough_without_room_for_the_overlay(self) -> None:
        # Half of a synthetic 10 MiB machine is in use; with the 4 MiB an overlay is
        # expected to take before any run was measured, that is 90 %.
        self.host(total_mib=10, available_mib=5)

        path, reason = self.place()

        self.assertEqual(path, self.work / "guest.qcow2")
        self.assertIn("not below 70%", reason)
        self.assertFalse((self.root / RUN).exists())

    def test_the_largest_recently_measured_overlay_of_the_mode_is_what_is_expected(self) -> None:
        self.host(total_mib=10, available_mib=5)
        for size in (MIB // 2, MIB, MIB // 4):
            overlay_placement.remember_overlay_bytes("desktop", size, self.record)
        overlay_placement.remember_overlay_bytes("full", 8 * MIB, self.record)

        self.assertEqual(overlay_placement.typical_overlay_bytes("desktop", self.record), MIB)
        path, reason = self.place()

        self.assertEqual(path, self.root / RUN / "guest.qcow2")
        self.assertIn("60%", reason)

    def test_small_synthetic_tmpfs_uses_the_measured_forecast(self) -> None:
        self.host(total_mib=10, available_mib=8)
        with mock.patch.object(overlay_placement.shutil, "disk_usage",
                               return_value=mock.Mock(free=3 * MIB)):
            path, _ = self.place()
            self.assertEqual(path, self.work / "guest.qcow2")
            overlay_placement.remember_overlay_bytes("desktop", MIB, self.record)
            path, _ = self.place()
        self.assertEqual(path, self.root / RUN / "guest.qcow2")
        self.assertEqual(overlay_placement._remaining_capacity(self.root), MIB)

    def test_a_ram_filesystem_without_room_for_the_overlay_keeps_it_on_disk(self) -> None:
        self.host(total_mib=100, available_mib=80)
        with mock.patch.object(overlay_placement.shutil, "disk_usage",
                               return_value=mock.Mock(free=MIB)):
            path, reason = self.place()

        self.assertEqual(path, self.work / "guest.qcow2")
        self.assertIn("GiB free", reason)

    def test_unreadable_memory_or_a_foreign_directory_keeps_the_overlay_on_disk(self) -> None:
        path, reason = self.place()
        self.assertEqual(path, self.work / "guest.qcow2")
        self.assertIn("could not be read", reason)

        self.host(total_mib=100, available_mib=80)
        self.root.mkdir(mode=0o755, exist_ok=True)
        os.chmod(self.root, 0o755)
        path, reason = self.place()
        self.assertEqual(path, self.work / "guest.qcow2")
        self.assertIn("not a private directory", reason)

    def test_retiring_removes_the_ram_overlay_and_remembers_its_size(self) -> None:
        self.host(total_mib=100, available_mib=80)
        path, _ = self.place()
        atomic_file.write_bytes(path, b"\1" * (1 << 20))

        removed = overlay_placement.retire_overlay(self.work, root=self.root, record=self.record)

        self.assertIn("in RAM", removed or "")
        self.assertFalse((self.root / RUN).exists())
        sizes = json.loads(self.record.read_text())["modes"]["desktop"]
        self.assertEqual(len(sizes), 1)
        self.assertGreaterEqual(sizes[0], 1 << 20)
        self.assertIsNone(overlay_placement.retire_overlay(self.work, root=self.root, record=self.record))

    def test_an_overlay_on_disk_is_measured_and_left_for_the_run_directory(self) -> None:
        overlay = self.work / "guest.qcow2"
        atomic_file.write_bytes(overlay, b"\1" * (1 << 20))

        self.assertIsNone(overlay_placement.retire_overlay(self.work, root=self.root, record=self.record))

        self.assertTrue(overlay.exists())
        self.assertGreaterEqual(json.loads(self.record.read_text())["modes"]["desktop"][0], 1 << 20)

    def test_a_directory_named_for_no_mode_never_reaches_the_record(self) -> None:
        """Tests hand temporary directories to the same retirement, and their
        names reached the real record as modes of their own previously."""
        work = Path(tempfile.mkdtemp(prefix="tmp", dir=self.work.parent))
        atomic_file.write_bytes(work / "guest.qcow2", b"\1" * 4096)
        overlay_placement.retire_overlay(work, root=self.root, record=self.record)
        overlay_placement.remember_overlay_bytes("tmpabc123", 4096, self.record)
        self.assertFalse(self.record.exists())

    def test_the_remembered_sizes_are_bounded(self) -> None:
        for size in range(1, overlay_placement.REMEMBERED_SIZES + 10):
            overlay_placement.remember_overlay_bytes("desktop", size, self.record)
        sizes = json.loads(self.record.read_text())["modes"]["desktop"]
        self.assertEqual(len(sizes), overlay_placement.REMEMBERED_SIZES)
        self.assertEqual(sizes[-1], overlay_placement.REMEMBERED_SIZES + 9)

    def test_a_failed_or_killed_run_retires_its_ram_overlay_with_its_other_inputs(self) -> None:
        self.host(total_mib=100, available_mib=80)
        path, _ = self.place()
        atomic_file.write_bytes(path, b"\1" * 4096)
        with mock.patch.object(overlay_placement, "RAM_OVERLAYS", self.root), \
                mock.patch.object(overlay_placement, "SIZE_RECORD", self.record):
            self.assertTrue(failure_artifacts.retire_bulky_vm_run_inputs(self.work))

        self.assertFalse((self.root / RUN).exists())
        self.assertIn("in RAM", (self.work / failure_artifacts.RETIRED_RUN_INPUTS_NAME).read_text())

    def test_stale_overlay_directories_and_images_are_reclaimed_while_live_ones_stay(self) -> None:
        self.host(total_mib=100, available_mib=80)
        live_overlay, _ = self.place()
        atomic_file.write_bytes(live_overlay, b"\1" * (MIB // 2))

        stale_work = self.work.with_name(".desktop-stale.active")
        stale_work.mkdir()
        stale_overlay, _ = overlay_placement.place_overlay(
            stale_work, "desktop", root=self.root, meminfo=self.meminfo, record=self.record
        )
        atomic_file.write_bytes(stale_overlay, b"\2" * (MIB // 2))
        overlay_placement._release_capacity(stale_overlay.parent)

        # Also reclaim an earlier leaked directory whose capacity.json was already unlinked
        # while its guest.qcow2 remained behind in /dev/shm.
        orphaned_dir = self.root / "desktop-orphaned"
        orphaned_dir.mkdir(mode=0o700)
        atomic_file.write_bytes(orphaned_dir / overlay_placement.OVERLAY_NAME, b"\3" * (MIB // 2))
        (orphaned_dir / overlay_placement.CAPACITY_LEASE).touch()

        remaining = overlay_placement._remaining_capacity(self.root)
        self.assertGreater(remaining, 0)
        self.assertTrue(live_overlay.exists())
        self.assertTrue((live_overlay.parent / overlay_placement.CAPACITY_RECORD).exists())
        self.assertFalse(stale_overlay.parent.exists())
        self.assertFalse(orphaned_dir.exists())

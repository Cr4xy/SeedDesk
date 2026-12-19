"""Disk refusals preserve work and evidence without inventing candidate failures."""
import ast
from contextlib import nullcontext, redirect_stderr, redirect_stdout
import errno
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from repo_test_support import ROOT, capture_streams, clean_environ, temp_dir, write_file

import atomic_file
from bounded_scheduler import ScheduledTask, ScheduledTaskFailed, run_tasks
import host_storage as storage
from vm_acceptance import failure_artifacts as artifacts

BULKY_VM_INPUTS = ("guest.qcow2", "artifacts.iso", "checkpoint-base.qcow2", ".checkpoint-base.partial")


def _two_device_stat(secondary: Path):
    real_stat = Path.stat

    def stat(path, *args, **kwargs):
        info = real_stat(path, *args, **kwargs)
        return SimpleNamespace(st_dev=2 if path == secondary else 1, st_mode=info.st_mode)

    return stat


class HostStorageTests(unittest.TestCase):
    def setUp(self):
        self.root = temp_dir(self)

    def test_retained_allocation_counts_hard_links_once_sparse_holes_and_explicit_gaps(self):
        output = write_file(self.root / "output", b"x" * 8192)
        link = self.root / "link"
        os.link(output, link)
        sparse = self.root / "sparse"
        with sparse.open("wb") as stream:  # atomic-write: exempt deliberately measure sparse in-place allocation
            stream.truncate(64*1024**2)
        observed = storage.allocated_outputs([output,link,sparse])
        self.assertEqual(observed['allocated_bytes'],output.stat().st_blocks*512+sparse.stat().st_blocks*512)
        self.assertLess(observed['allocated_bytes'],sparse.stat().st_size)
        self.assertIsNone(storage.allocated_outputs(self.root,maximum_entries=1))

    def test_a_stopped_walk_ends_at_its_next_directory_with_no_estimate(self):
        # A run's end never waits for a walk its owner no longer wants: the walk asks at every
        # directory, and a stopped walk gives no estimate, as an incomplete one gives none.
        for name in ("a", "a/b", "a/b/c", "d"):
            (self.root / name).mkdir()
        listed = []
        scandir = storage.os.scandir
        def counted(path):
            listed.append(Path(path))
            return scandir(path)
        with patch.object(storage.os, "scandir", counted):
            self.assertIsNone(storage.allocated_outputs(self.root, stopped=lambda: bool(listed)))
        self.assertEqual(listed, [self.root], "the walk read another directory after it was stopped")
        self.assertEqual(storage.allocated_outputs(self.root, stopped=lambda: False)["entries"], 5)

    @patch("component_store.memory_available", new=lambda: 8 * 1024 ** 3)
    def test_allocation_walk_streams_more_than_one_hundred_thousand_entries(self):
        count = 100001
        def metadata(path):
            root = path == self.root
            return SimpleNamespace(st_dev=1, st_ino=0 if root else int(path.name) + 1,
                                   st_mode=0o40700 if root else 0o100600, st_blocks=8)
        def entries(_directory):
            return nullcontext((SimpleNamespace(path=os.fspath(self.root / str(i))) for i in range(count)))
        with patch.object(Path, "lstat", metadata), patch.object(storage.os, "scandir", entries):
            observed = storage.allocated_outputs(self.root)
        self.assertEqual(observed["entries"], count + 1)
        self.assertEqual(observed["allocated_bytes"], (count + 1) * 4096)

    def test_wide_directory_refuses_during_enqueue_without_consuming_the_whole_listing(self):
        count = 100001
        consumed = []
        def metadata(path):
            return SimpleNamespace(st_dev=1, st_ino=0, st_mode=0o40700, st_blocks=8)
        def listing():
            for index in range(count):
                consumed.append(index)
                yield SimpleNamespace(path=os.fspath(self.root / str(index)))
        def capacity(size, **_kwargs):
            if size > 400000:
                import component_store
                raise component_store.StoreError("fixture measured memory exhausted")
        with patch.object(Path, "lstat", metadata), \
                patch.object(storage.os, "scandir", lambda _path: nullcontext(listing())), \
                patch("component_store.admit_memory", side_effect=capacity):
            self.assertIsNone(storage.allocated_outputs(self.root))
        self.assertGreater(len(consumed), 0)
        self.assertLess(len(consumed), count)

    def test_known_delivery_accounts_tar_capsule_store_and_checkout_additively_without_lru_cap(self):
        size = 16 * storage.GIB + 1
        delivery_root = self.root / "capsules"
        delivery_root.mkdir()
        store = self.root / "component-outputs"
        manifest = {"output_sizes": (size,), "output_directories": 4, "record_bytes": 8193,
                    "bundle_sizes": (size, 8193), "bundle_directories": 2, "tar_size": size + 10240,
                    "stores": {"checked-tests": {"output_sizes": (size,), "record_bytes": 8193}}}
        needs = storage.pool_needs(self.root, "restore", {"SEEDDESK_COMPONENT_STORE": os.fspath(store)},
                                   delivery_manifest=manifest, delivery_root=delivery_root)
        checkout = next(need for need in needs if need.purpose == "restored outputs")
        capsule = next(need for need in needs if need.purpose == "delivered bundle and private capsule")
        retained = [need for need in needs if need.purpose.startswith("delivered retained outputs ")]
        self.assertGreater(checkout.bytes, size + 8193)
        self.assertGreater(capsule.bytes, size + manifest["tar_size"] + 8193)
        self.assertEqual(capsule.path, delivery_root)
        self.assertTrue(retained)
        self.assertTrue(all(need.bytes > size + 8193 and need.shared is None for need in retained))
        self.assertTrue(all(need.path.is_relative_to(store / "checked-tests") for need in retained))
        per_device = storage.filesystem_needs(needs)
        self.assertGreater(next(iter(per_device.values()))[1], 4 * size)

    def test_output_store_growth_forecasts_are_additive_estimates_and_use_observed_writes(self):
        environment = {"SEEDDESK_COMPONENT_STORE": os.fspath(self.root / "store")}
        unknown = storage.pool_needs(self.root, "build", environment)
        forecasts = [need for need in unknown if need.purpose.startswith("output store growth estimate ")]
        self.assertTrue(forecasts)
        self.assertEqual({need.bytes for need in forecasts},
                         {storage.COMPONENT_STORE_BYTES, storage.CHECKED_TEST_STORE_BYTES})
        self.assertTrue(all(need.shared is None for need in forecasts))
        self.assertFalse(any("bounded output store" in need.purpose for need in unknown))
        written = 40 * storage.GIB
        measured = storage.pool_needs(self.root, "build", environment, written=written)
        self.assertEqual({need.bytes for need in measured if need.path.is_relative_to(self.root / "store")},
                         {storage.measured_write_need(written)})
        self.assertEqual({need.purpose for need in measured if need.path.is_relative_to(self.root / "store")},
                         {"compiler outputs"})
        self.assertEqual(next(iter(storage.filesystem_needs(measured).values()))[1],
                         storage.measured_write_need(written) + storage.SCRATCH_BYTES)
        parts = storage.reservation_parts(measured)
        expected = sum(amount for _device, shared, amount in parts if shared is None)
        records = [{"disk_version": 2, "disk_parts": parts} for _ in range(3)]
        self.assertEqual(sum(storage.reserved_parts(records).values()), 3 * expected)

    def test_invalid_delivery_sizes_are_refused_instead_of_underestimating_writes(self):
        for manifest in ({"output_sizes": (-1,)}, {"output_sizes": (True,)},
                         {"bundle_sizes": ("large",)}, {"stores": {"unknown": {}}}):
            with self.subTest(manifest=manifest), self.assertRaises(ValueError):
                storage.pool_needs(self.root, "restore", {}, delivery_manifest=manifest)

    def test_restore_record_reservation_uses_actual_bytes_beyond_the_former_ceiling(self):
        size = 8 * 1024 ** 2 + 1
        admission = SimpleNamespace(output_sizes=(0,), record_bytes=size, output_directories=0)
        needs = storage.pool_needs(self.root, "restore", {}, admission=admission)
        restored = next(need for need in needs if need.purpose == "restored outputs")
        self.assertGreaterEqual(restored.bytes, size + storage.MINIMUM_FREE_BYTES)

    def test_app_debug_target_warmth_needs_finished_fingerprints_and_actual_artifacts(self):
        target = self.root / "target/seeddesk-app-diagnostics/example"
        write_file(target / "debug/deps/example.rmeta", b"artifact")
        record = write_file(target / "debug/.fingerprint/example-a/lib-example.json", "{}")
        self.assertEqual(storage.target_need(target, "compiler").bytes, storage.COLD_TARGET_BYTES)
        write_file(record, '{"rustc":1,"target":2,"profile":3}')
        self.assertEqual(storage.target_need(target, "compiler").bytes, storage.WARM_TARGET_BYTES)
        self.assertEqual(storage.target_need(self.root / "target", "compiler").bytes, storage.COLD_TARGET_BYTES)

    def test_only_bounded_output_capacity_coalesces_and_old_leases_still_reserve(self):
        records = [{'disk_version':2,'disk_parts':[['1','bounded-store',24],['1',None,5]]} for _ in range(3)]
        self.assertEqual(storage.reserved_parts(records),{'1':39})
        self.assertEqual(storage.reserved_parts([*records,{'disk':{'1':41,'2':9}}]),{'1':80,'2':9})
        for kind in ('tests','vm','restore','check'):
            needs = storage.pool_needs(self.root,kind,{'SEEDDESK_COMPONENT_STORE':str(self.root/'store')})
            self.assertFalse(any(need.shared for need in needs),kind)

    def test_a_measured_compilation_reserves_what_it_wrote_and_an_unmeasured_one_the_cold_figure(self):
        def compiler(needs):
            return next(need.bytes for need in needs if need.purpose == "compiler outputs")
        self.assertEqual(compiler(storage.pool_needs(self.root, "build", {})), storage.COLD_TARGET_BYTES)
        written = 3 * storage.GIB
        measured = storage.pool_needs(self.root, "build", {}, written=written)
        self.assertEqual(compiler(measured), int(written * storage.MEASURED_WRITE_MARGIN) + storage.MEASURED_WRITE_SLACK)
        self.assertLess(compiler(measured), storage.COLD_TARGET_BYTES)
        self.assertEqual(compiler(storage.pool_needs(self.root, "check", {}, compile_check=True, written=0)),
                         storage.MEASURED_WRITE_SLACK, "a run that wrote nothing still keeps the slack")
        table = {"build-a": {"written_bytes": written}, "build-b": {"seconds": 4.0}, "build-c": {"written_bytes": -1}}
        self.assertEqual([storage.measured_written(table, name) for name in ("build-a", "build-b", "build-c", "gone")],
                         [written, None, None, None])

    def test_running_jobs_share_one_bookkeeping_reservation_per_device(self):
        # Ten running test jobs once reserved ten times the gate's
        # bookkeeping on its disk; they share one.
        environment = {"SEEDDESK_GATE_HISTORY_FILE": str(self.root / "history"),
                       "SEEDDESK_ARTIFACT_QUARANTINE": str(self.root / "quarantine")}
        records = [{"disk_version": 2, "disk_parts": storage.reservation_parts(
                       storage.pool_needs(self.root, "tests", environment))} for _ in range(10)]
        device = str(self.root.stat().st_dev)
        self.assertEqual(storage.reserved_parts(records)[device],
                         10 * storage.SCRATCH_BYTES + storage.BOOKKEEPING_BYTES)

    def test_component_compilation_and_publication_keep_their_actual_output_locations(self):
        job = SimpleNamespace(kind='build',command='./scripts/release-builds.py --component mutator --production-target-dir "$PWD/target"')
        compiler = self.root/'target/seeddesk-component-targets/mutator'
        needs = storage.pool_needs(self.root,'build',{},job=job)
        self.assertIn(storage.Need('compiler outputs',compiler,storage.COLD_TARGET_BYTES),needs)
        self.assertIn(storage.Need('published compiler outputs',self.root/'target',storage.WARM_TARGET_BYTES),needs)
        check = SimpleNamespace(kind='check',command='python3 -B scripts/production_check.py mutator')
        compiler = self.root/'target/seeddesk-checked-tests/root-production-mutator'
        self.assertEqual(storage.compilation_target(self.root,check,self.root/'target'),compiler)

    def test_restore_reserves_the_whole_manifest_with_headroom_and_unknown_data_keeps_the_fallback(self):
        def output_need(admission):
            return next(need for need in storage.pool_needs(self.root,'restore',{},admission=admission)
                        if need.purpose == 'restored outputs')
        known = output_need(SimpleNamespace(output_sizes=(8192,),output_directories=4))
        self.assertGreaterEqual(known.bytes,8192+storage.MINIMUM_FREE_BYTES)
        self.assertLess(known.bytes,storage.WARM_TARGET_BYTES)
        largest = output_need(SimpleNamespace(output_sizes=(storage.WARM_TARGET_BYTES,),output_directories=4))
        self.assertGreater(largest.bytes,storage.WARM_TARGET_BYTES)
        self.assertEqual(output_need(None).bytes,storage.WARM_TARGET_BYTES)
        separate = self.root / "mounted-target"
        separate.mkdir()
        with patch.object(Path, "stat", _two_device_stat(separate)):
            needs = storage.pool_needs(self.root,'restore',{},
                                      admission=SimpleNamespace(output_sizes=(8192,),output_directories=4,
                                                                output_paths=('mounted-target/output',)))
            devices = storage.filesystem_needs(needs)
        self.assertEqual(set(devices),{1,2},'manifest outputs and the relocated record can use different disks')

    def test_an_empty_app_handover_reserves_only_bookkeeping_and_cleans_no_vm_inputs(self):
        with patch.dict(os.environ, {}, clear=True):
            needs = storage.gate_needs(self.root, "apps", self.root / "target")
            self.assertEqual(needs, storage.bookkeeping_needs(self.root))
            with patch.object(storage, "clean_vm") as clean, patch.object(storage, "check") as check, \
                    patch.object(sys, "argv", ["host_storage.py", "check", "--root", str(self.root), "--scope", "apps"]):
                self.assertEqual(storage.main(), 0)
                clean.assert_not_called()
                check.assert_called_once_with(needs)

    def test_the_vm_cache_is_where_a_build_sandbox_that_boots_guests_names_it(self):
        # A chat's build sandbox shows the shared cache at canonical's own
        # path and names it; anywhere else the checkout holds its own.
        shared = self.root / "canonical/tests/vm/cache"
        shared.mkdir(parents=True)
        with patch.dict(os.environ, {"SEEDDESK_VALIDATION_VM_CACHE": str(shared)}, clear=True):
            self.assertEqual(storage.vm_cache_directory(self.root), shared)
            needs = storage.gate_needs(self.root, "full", self.root / "target")
        growth = [need for need in needs if need.purpose == "VM cache growth"]
        self.assertEqual([need.path for need in growth], [shared])
        for environment in ({}, {"SEEDDESK_VALIDATION_VM_CACHE": ""}):
            with self.subTest(environment=environment), patch.dict(os.environ, environment, clear=True):
                self.assertEqual(storage.vm_cache_directory(self.root), self.root / "tests/vm/cache")

    def test_small_statvfs_refuses_as_a_host_condition(self):
        output = io.StringIO()
        # This fixture is a new gate, even when its test runs inside a gate
        # which already has real log and pool paths.
        with patch.dict(os.environ, {}, clear=True), patch.object(storage.os, "statvfs", return_value=SimpleNamespace(f_bavail=17, f_frsize=4096)), \
                redirect_stderr(output):
            with self.assertRaises(storage.HostStorageUnavailable) as raised:
                storage.check(storage.gate_needs(self.root, "full", self.root / "target"))
            self.assertEqual(storage.report(raised.exception), 78)
        self.assertIn("host unusable", output.getvalue())
        self.assertIn("69632 bytes free", output.getvalue())
        self.assertIn("bytes needed", output.getvalue())
        self.assertIn("clean-vm", output.getvalue())

    def test_secondary_filesystem_and_same_device_sum(self):
        # A roomy worktree must not hide the full shared checkpoint/log disk.
        paths = [self.root / "work", self.root / "shared"]
        for path in paths:
            path.mkdir()
        def capacity(path):
            return SimpleNamespace(f_bavail=2 if path == paths[1] else 1000, f_frsize=1)
        with patch.object(Path, "stat", _two_device_stat(paths[1])), \
                patch.object(storage.os, "statvfs", side_effect=capacity):
            with self.assertRaisesRegex(storage.HostStorageUnavailable, "3 bytes needed"):
                storage.check([storage.Need("work", paths[0], 20), storage.Need("checkpoint", paths[1], 2),
                               storage.Need("log", paths[1], 1), storage.Need("log", paths[1], 1)])

    def test_a_named_compiler_target_replaces_an_inherited_scratch_target(self):
        # A build sandbox hides the agent's workspace below a read-only tmpfs;
        # its scratch target says nothing about the disk a job compiles on.
        scratch = self.root / "workspace/target"
        target = self.root / "checkout/target"
        write_file(target / "release/seeddesk", b"linked")
        environment = {"CARGO_TARGET_DIR": str(scratch)}
        for kind, compile_check in (("build", False), ("check", True)):
            with self.subTest(kind=kind):
                named = storage.pool_needs(self.root / "checkout", kind, environment,
                                           compile_check=compile_check, target=target)
                self.assertIn(storage.Need("compiler outputs", target, storage.WARM_TARGET_BYTES), named)
                self.assertNotIn(scratch, [need.path for need in named])
        # The Cargo wrapper names its own target for a hand run, explicitly.
        inherited = storage.pool_needs(self.root / "checkout", "build", environment)
        self.assertIn(storage.Need("compiler outputs", scratch, storage.COLD_TARGET_BYTES), inherited)
        self.assertIn(storage.Need("compiler outputs", target, storage.WARM_TARGET_BYTES),
                      storage.pool_needs(self.root / "checkout", "build", {}))

    def test_a_gate_handed_the_runtime_component_store_reserves_what_it_keeps_there(self):
        store = self.root / "component-outputs"
        with patch.dict(os.environ, {"SEEDDESK_COMPONENT_STORE": os.fspath(store)}, clear=True):
            needs = storage.bookkeeping_needs(self.root)
        self.assertIn(storage.Need("the runtime component store", store, storage.COMPONENT_STORE_BYTES), needs)
        with patch.dict(os.environ, {}, clear=True):
            self.assertFalse(any(need.purpose == "the runtime component store"
                                 for need in storage.bookkeeping_needs(self.root)))

    def test_a_build_s_store_reservations_stay_short_enough_for_its_pool_record(self):
        # Pool job-table records share a fixed 1 KiB slot with CPU/disk readings; full 64-digit
        # store names across multiple devices must stay bounded so they never overflow the slot.
        store = self.root / "component-outputs"
        environment = {"SEEDDESK_COMPONENT_STORE": os.fspath(store),
                       "SEEDDESK_GATE_HISTORY_FILE": os.fspath(self.root / "history")}
        needs = storage.pool_needs(self.root / "checkout", "build", environment)
        parts = storage.reservation_parts(needs)
        shared = [domain for _, domain, _ in parts if isinstance(domain, str)]
        self.assertEqual(len(shared), len(set(shared)), parts)
        # Both stores' growth is still reserved; as per-producer forecasts
        # their parts carry no shared domain at all.
        self.assertEqual(sum(need.purpose.startswith("output store growth estimate ") for need in needs), 7, needs)
        self.assertTrue(all(len(domain) <= 16 for domain in shared), parts)
        # Seven devices' worth of the largest part still leaves the rest of
        # the record most of its slot.
        widest = max(len(json.dumps(part, separators=(",", ":"))) for part in parts)
        self.assertLess(7 * widest, 512, parts)

    def test_retained_trees_stay_warm_after_their_release_executables_are_removed(self):
        # Merge manager deletes top-level release executables between gates while runtime components
        # keep their own Cargo sub-targets (fault binaries are only copied there); treating this as
        # cold wrongly refused a gate with 77.1 GiB free.
        production = self.root / "target"
        release_builds = ast.parse((ROOT / "scripts/release-builds.py").read_text(encoding="utf-8"))
        leaves = {name.id: node.value.value for node in release_builds.body
                  if isinstance(node, ast.Assign) and isinstance(node.value, ast.Constant)
                  for name in node.targets if isinstance(name, ast.Name)}
        production_cache = production / leaves["COMPONENT_TARGET_LEAF"] / "root"
        self.assertEqual((production_cache.relative_to(production),), storage.COMPONENT_COMPILATION_CACHES)
        deps = production_cache / "release/deps"
        write_file(deps / "seeddesk-240a6cbfd4c5edc6", b"linked", executable=True)
        write_file(deps / "seeddesk-240a6cbfd4c5edc6.d", "depfile")
        free = SimpleNamespace(f_bavail=82745446400, f_frsize=1)
        with patch.dict(os.environ, {}, clear=True), patch.object(storage.os, "statvfs", return_value=free):
            needs = storage.gate_needs(self.root, "full", production)
            self.assertEqual({need.purpose: need.bytes for need in needs if need.purpose.endswith(" build")},
                             {"production build": storage.WARM_TARGET_BYTES})
            storage.check(needs)

    def test_a_target_without_a_linked_release_is_charged_cold(self):
        target = self.root / "target"
        self.assertEqual(storage.target_need(target, "production build").bytes, storage.COLD_TARGET_BYTES)
        deps = target / "release/deps"
        (target / "release/.fingerprint").mkdir(parents=True)
        write_file(deps / "seeddesk-240a6cbfd4c5edc6.d", "depfile")
        write_file(deps / "libseeddesk-240a6cbfd4c5edc6.rlib", "library")
        (deps / "seeddesk-81c1579b5ff82a9c").symlink_to(self.root / "elsewhere")
        self.assertEqual(storage.target_need(target, "production build").bytes, storage.COLD_TARGET_BYTES)

    def test_nested_make_failure_names_disk_cause(self):
        write_file(self.root / "Makefile",
                   "all:\n\t@echo 'SeedDesk host unusable: scratch quota exhausted' >&2; exit 78\n")
        output = io.BytesIO()
        with self.assertRaises(ScheduledTaskFailed) as caught:
            run_tasks((ScheduledTask("app fixture", ("/usr/bin/make", "--no-print-directory")),),
                heading="storage fixture", working_directory=self.root, max_parallel=1, output=output)
        self.assertIn("scratch quota exhausted", caught.exception.host_unavailable)
        self.assertEqual(caught.exception.outcome.returncode, 78)
        self.assertIn(b"SeedDesk host unusable: app fixture", output.getvalue())

    def test_passing_disk_fixtures_cannot_reclassify_a_later_lane_failure(self):
        # A real child writes the same kind of uncaptured diagnostic as the
        # Rust /dev/full fixture, then a different child fails the lane.
        script = """
import subprocess, sys
subprocess.run([sys.executable, '-c', '''import os
try:
    with open('/dev/full', 'wb', buffering=0) as full:
        full.write(b'fixture')
except OSError as error:
    os.write(2, ('fixture reason=' + str(error) + '\\n').encode())
for name in ('No space left on device', 'Disk quota exceeded', 'StorageFull'):
    os.write(2, ('fixture reason=' + repr(name) + '\\n').encode())
print('test simulated_disk_failure ... ok')
'''], check=True)
subprocess.run([sys.executable, '-c', "print('the required test is absent'); raise SystemExit(2)"], check=True)
"""
        command = [sys.executable, "-c", script]
        output = io.BytesIO()
        with self.assertRaises(ScheduledTaskFailed) as caught:
            run_tasks((ScheduledTask("ordered checks", tuple(command)),
                       ScheduledTask("independent", ("/bin/true",))),
                      heading="fixture", working_directory=self.root,
                      max_parallel=1, output=output)
        self.assertIsNone(caught.exception.host_unavailable)
        self.assertIsNone(caught.exception.abandoned)
        self.assertEqual(caught.exception.outcome.returncode, 1)
        self.assertIn(b"finished independent: status 0", output.getvalue())
        with capture_streams():
            self.assertEqual(storage.run_checked(command), 1)

    def test_only_unquoted_explicit_host_reports_cross_a_log_boundary(self):
        report = storage.HOST_UNUSABLE_PREFIX + "checkpoint quota exhausted"
        for padding in (0, 65535, 65536 - len(storage.HOST_UNUSABLE_PREFIX) // 2):
            for prefix, expected in (("", True), ("AssertionError: ", False), ("[fixture] ", False)):
                with self.subTest(padding=padding, prefix=prefix), tempfile.TemporaryFile() as log:
                    log.write(b"x" * padding + b"\n" + (prefix + report + "\n").encode())
                    log.flush()
                    self.assertEqual(storage.failed_log_reason(log) is not None, expected)

    def test_storage_exceptions_are_typed_not_guessed_from_their_messages(self):
        for code in (errno.ENOSPC, errno.EDQUOT):
            error = OSError(code, "failed write")
            self.assertTrue(storage.storage_error(error))
            wrapped = RuntimeError("could not retain output")
            wrapped.__cause__ = error
            self.assertTrue(storage.storage_error(wrapped))
        for message in ("No space left on device", "Disk quota exceeded", "StorageFull",
                        storage.HOST_UNUSABLE_PREFIX + "a quoted fixture"):
            self.assertFalse(storage.storage_error(AssertionError(message)))
            self.assertFalse(storage.storage_error(OSError(errno.EINVAL, message)))

    def test_python_failures_use_the_exception_not_the_formatted_traceback(self):
        from gate_test_progress import TestObserver, test_result_class
        for subtest in (False, True):
            for error in (OSError(errno.ENOSPC, "write failed"), OSError(errno.EDQUOT, "write failed"),
                          AssertionError("fixture expected No space left on device")):
                with self.subTest(subtest=subtest, error=type(error).__name__):
                    class Fixture(unittest.TestCase):
                        def runTest(self):
                            with self.subTest() if subtest else nullcontext():
                                raise error
                    with patch.dict(os.environ, {}, clear=True), redirect_stderr(io.StringIO()):
                        observer = TestObserver()
                        result = unittest.TextTestRunner(stream=io.StringIO(),
                            resultclass=test_result_class(observer)).run(Fixture())
                    self.assertFalse(result.wasSuccessful())
                    self.assertEqual(result.host_unusable, isinstance(error, OSError))

    def test_inode_exhaustion_is_measured_even_when_byte_capacity_is_roomy(self):
        for available in (0, 1000):
            with self.subTest(available=available), patch.object(storage.os, "statvfs", return_value=SimpleNamespace(
                    f_bavail=100 * storage.GIB, f_frsize=1, f_files=1000, f_favail=available)):
                reason = storage.exhausted_filesystem([self.root])
            self.assertEqual(reason is None, available != 0)

    def test_successful_disk_error_fixture_is_not_a_host_failure_and_fd_survives(self):
        with tempfile.TemporaryFile() as inherited:
            inherited.write(b"authority")
            inherited.seek(0)
            os.set_inheritable(inherited.fileno(), True)
            command = [sys.executable, "-c", "import os,sys; assert os.read(int(sys.argv[1]),9)==b'authority'; print('No space left on device')", str(inherited.fileno())]
            with redirect_stdout(io.StringIO()):
                self.assertEqual(storage.run_checked(command), 0)

    def test_partial_inputs_are_removed_even_when_diagnostic_note_cannot_be_written(self):
        for name in (*BULKY_VM_INPUTS, "serial.log"):
            write_file(self.root / name, "fixture")
        with patch.object(atomic_file, "replacing", side_effect=OSError(errno.ENOSPC, "No space left on device")):
            artifacts.retire_bulky_vm_run_inputs(self.root)
        for name in BULKY_VM_INPUTS:
            self.assertFalse((self.root / name).exists())
        self.assertEqual((self.root / "serial.log").read_text(), "fixture")
        write_file(self.root / "artifact-source/payload", "fixture")
        artifacts.retire_bulky_vm_run_inputs(self.root)
        self.assertFalse((self.root / "artifact-source").exists())

    def clone_of_the_harness(self, base, *, marked=True):
        clone = base / "scheduler-sources/registration/source"
        shutil.copytree(ROOT / "tests/vm/vm_acceptance", clone / "tests/vm/vm_acceptance",
                        ignore=shutil.ignore_patterns("__pycache__"))
        (clone / "src").mkdir()
        shutil.copyfile(ROOT / "src/agent_models.json", clone / "src/agent_models.json")
        (clone / ".git").mkdir()
        if marked:
            write_file(clone / ".git/seeddesk-scheduler-diagnostic.json", "{}\n")
        return clone

    def harness_answer(self, clone, expression, *, compiler_store=None, diagnostic=False):
        """Evaluates expression in the clone's harness with an explicit compiler_store
        (sdscheduler/src/host.cpp sets this env var on every job, so the test clears its own job's
        value).
        """
        script = ("import sys\n"
                  f"sys.path[:0] = [{str(clone / 'tests/vm')!r}, {str(ROOT / 'scripts')!r}]\n"
                  "from vm_acceptance import configuration\n"
                  f"print({expression})\n")
        extra = {}
        if diagnostic:
            extra["SEEDDESK_VM_DIAGNOSTIC_STORES"] = "1"
        if compiler_store is not None:
            extra["SEEDDESK_COMPILER_CACHE"] = str(compiler_store)
        environment = clean_environ(
            drop_names=("SEEDDESK_COMPILER_CACHE", "SEEDDESK_COMPONENT_STORE", "SEEDDESK_VM_DIAGNOSTIC_STORES"),
            extra=extra,
        )
        return subprocess.run([sys.executable, "-I", "-B", "-c", script], check=True, capture_output=True, text=True,
                              timeout=120, env=environment).stdout.strip()

    def test_a_diagnostic_clones_failures_live_in_the_stores_its_job_names(self):
        """Diagnostic clones are ephemeral and may live under a separate Worktree storage path where
        no sibling stores/ exists or is writable (every such VM job failed); failed VM artifacts
        must use the scheduler-named writable store.
        """
        work = self.root / "work"
        stores = work / "stores"
        (stores / "compiler-cache").mkdir(parents=True)
        for place in (work, self.root / "disk/.seeddesk-mutator-worktrees/SeedDesk/.seeddesk-private/scheduler-work"):
            with self.subTest(place=place.relative_to(self.root)):
                clone = self.clone_of_the_harness(place)
                store = Path(self.harness_answer(clone, "configuration.ARTIFACTS", compiler_store=stores / "compiler-cache"))
                self.assertEqual(store, stores / "vm-failures")
                self.assertFalse(store.is_relative_to(clone.parent), "a diagnostic's VM failure evidence lives inside its clone")
                self.assertEqual(self.harness_answer(clone, "configuration.USES_FAILURE_STORES",
                                                     compiler_store=stores / "compiler-cache"), "True")
        # An ordinary checkout keeps its own, even one with that directory's name whose sandbox names a compiler
        # store as a chat's does.
        ordinary = self.clone_of_the_harness(self.root / "ordinary", marked=False)
        for compiler_store in (None, stores / "compiler-cache"):
            self.assertEqual(Path(self.harness_answer(ordinary, "configuration.ARTIFACTS", compiler_store=compiler_store)),
                             ordinary / "tests/vm/artifacts")
            self.assertEqual(self.harness_answer(ordinary, "configuration.USES_FAILURE_STORES", compiler_store=compiler_store),
                             "False")

    def test_a_committed_diagnostic_keeps_failed_vm_evidence_without_a_clone_marker(self):
        checkout = self.clone_of_the_harness(self.root / "work", marked=False)
        compiler = self.root / "stores/compiler-cache"
        compiler.mkdir(parents=True)
        self.assertEqual(self.harness_answer(checkout, "configuration.ARTIFACTS", compiler_store=compiler,
                                             diagnostic=True), str(compiler.parent / "vm-failures"))
        self.assertEqual(self.harness_answer(checkout, "configuration.USES_FAILURE_STORES", compiler_store=compiler,
                                             diagnostic=True), "True")
        self.assertIn("named no stores", self.harness_answer(checkout, "configuration.failure_store_refusal()",
                                                            diagnostic=True))

    def test_importing_the_harness_in_a_clone_never_fails_for_its_stores(self):
        """Gate scripts, key probes, and unit tests import the harness without running guests:
        missing or unset stores must fail at runner._run_vm_attempt, never at import time, and must
        never fall back into the clone (which would retain it).
        """
        clone = self.clone_of_the_harness(self.root / "disk/.seeddesk-private/scheduler-work")
        missing = self.root / "absent/stores"
        self.assertEqual(Path(self.harness_answer(clone, "configuration.ARTIFACTS", compiler_store=missing / "compiler-cache")),
                         missing / "vm-failures")
        for compiler_store in (None, "disabled"):
            with self.subTest(compiler_store=compiler_store):
                store = Path(self.harness_answer(clone, "configuration.ARTIFACTS", compiler_store=compiler_store))
                self.assertTrue(store.is_absolute())
                self.assertFalse(store.is_relative_to(clone.parent), "a diagnostic's VM failure evidence lives inside its clone")
                self.assertEqual(self.harness_answer(clone, "configuration.USES_FAILURE_STORES", compiler_store=compiler_store),
                                 "True")

    def test_a_failed_run_in_a_clone_takes_its_records_and_a_passed_one_nothing(self):
        published = self.root / "desktop-run"
        records = self.root / ".artifacts/vm-observations/desktop-run"
        write_file(records / "observation-summary.json", "{}\n")
        with patch.object(artifacts, "USES_FAILURE_STORES", True):
            artifacts.keep_run_records(published, (records,))
            self.assertFalse(published.exists(), "a passed run published a directory")
            published.mkdir()
            artifacts.keep_run_records(published, (records, self.root / "absent/records"))
        self.assertEqual((published / "run-records/vm-observations/observation-summary.json").read_text(), "{}\n")
        ordinary = self.root / "ordinary-run"
        ordinary.mkdir()
        with patch.object(artifacts, "USES_FAILURE_STORES", False):
            artifacts.keep_run_records(ordinary, (records,))
        self.assertEqual(list(ordinary.iterdir()), [], "an ordinary checkout's records already outlive the run")

    def test_killed_fixture_layer_releases_inputs_but_retains_logs(self):
        script = """
import pathlib, signal, sys
sys.path[:0] = [sys.argv[1] + '/scripts', sys.argv[1] + '/tests/vm']
from vm_acceptance import failure_artifacts as artifacts
artifacts.ARTIFACTS = pathlib.Path(sys.argv[2])
def publish(path, text):
    staged = path.with_name(path.name + '.staged')
    staged.write_text(text)
    staged.replace(path)
lease = artifacts.new_vm_artifact_directory('desktop')
for name in ('guest.qcow2', 'artifacts.iso', 'checkpoint-base.qcow2', '.checkpoint-base.partial', 'serial.log'):
    publish(lease.active / name, 'fixture')
(lease.active / 'artifact-source').mkdir()
publish(lease.active / 'artifact-source/payload', 'fixture')
print(lease.active.name, flush=True)
signal.pause()
"""
        child = subprocess.Popen([sys.executable, "-B", "-c", script, str(ROOT), str(self.root)], stdout=subprocess.PIPE, text=True)
        try:
            import select
            self.assertTrue(select.select([child.stdout], [], [], 30)[0])
            name = child.stdout.readline().strip()
            with patch.object(artifacts, "ARTIFACTS", self.root):
                self.assertEqual(artifacts.prune_orphaned_vm_active_artifacts().active, 1)
                self.assertTrue((self.root / name / "guest.qcow2").exists())
                child.kill()
                child.wait(timeout=30)
                with patch.object(artifacts, "publish_exclusive_context", side_effect=OSError(errno.ENOSPC, "No space left on device")):
                    result = artifacts.prune_orphaned_vm_active_artifacts()
                self.assertEqual(result.removed, 1, result.errors)
            retained = self.root / name.removeprefix(".").removesuffix(".active")
            self.assertEqual((retained / "serial.log").read_text(), "fixture")
            for name in (*BULKY_VM_INPUTS, "artifact-source"):
                self.assertFalse((retained / name).exists())
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=30)
            child.stdout.close()

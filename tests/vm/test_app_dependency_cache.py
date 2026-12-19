"""Compiler cache evidence may save work, never change the Cargo contract."""
from __future__ import annotations

import copy
from contextlib import contextmanager
import json
import multiprocessing
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tarfile
import unittest
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_dependency_cache as cache
import atomic_file
import rust_toolchain  # noqa: E402

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release


def registry_fixture(root):
    source = "registry+https://github.com/rust-lang/crates.io-index"
    packages, nodes = [], []
    for name, dependencies in (("leaf", []), ("parent", ["leaf"])):
        directory = root / "registry/src/index" / name
        directory.mkdir(parents=True)
        atomic_file.write_text(directory / "Cargo.toml", f'[package]\nname="{name}"\nversion="1.0.0"\n')
        atomic_file.write_text(directory / "lib.rs", "pub const VALUE: u8 = 1;\n")
        archive = root / "registry/cache/index" / f"{name}.crate"
        archive.parent.mkdir(parents=True, exist_ok=True)
        with atomic_file.replacing(archive, "wb") as output, \
                tarfile.open(archive, "w:gz", fileobj=output) as stream:
            stream.add(directory, arcname=name)
        packages.append({"id": name, "name": name, "version": "1.0.0", "source": source,
                         "manifest_path": str(directory / "Cargo.toml"), "links": None,
                         "targets": [{"name": name, "kind": ["lib"], "crate_types": ["lib"]}]})
        nodes.append({"id": name, "features": [], "deps": [{"name": dep, "pkg": dep, "dep_kinds": [{"kind": None, "target": None}]} for dep in dependencies]})
    app = root / "app"
    app.mkdir()
    manifest = app / "Cargo.toml"
    atomic_file.write_text(manifest, '[package]\nname="app"\nversion="1.0.0"\n')
    atomic_file.write_text(app / "Cargo.lock", "\n".join(f'[[package]]\nname="{name}"\nversion="1.0.0"\nsource="{source}"\nchecksum="{cache.file_hash(root / "registry/cache/index" / f"{name}.crate")}"\n' for name in ("leaf", "parent")))
    return manifest, {"packages": packages, "resolve": {"nodes": nodes}}


def unit_fixture(target, name="leaf", profile="debug"):
    unit = target / profile / ".fingerprint" / f"{name}-0123456789abcdef"
    unit.mkdir(parents=True)
    for leaf in (f"lib-{name}", f"dep-lib-{name}", "invoked.timestamp"):
        atomic_file.write_text(unit / leaf, "finished")
    atomic_file.write_text(unit / f"lib-{name}.json", '{"rustflags":[],"profile":1}')
    deps = target / profile / "deps"
    deps.mkdir(parents=True, exist_ok=True)
    atomic_file.write_bytes(deps / f"lib{name}-0123456789abcdef.rlib", b"complete library")
    atomic_file.write_text(deps / f"{name}-0123456789abcdef.d", f"{deps}/lib{name}.rlib: /registry/{name}/lib.rs\n")
    return unit


@contextmanager
def controlled_invocation_stamps(target):
    """Supply only owned invocation metadata; all cache bytes remain real."""
    stamp = [101, 1_000, 1_000]
    stat = Path.stat
    def observed(path, *arguments, **options):
        info = stat(path, *arguments, **options)
        if path.name == "invoked.timestamp" and path.is_relative_to(target):
            fields = {name: getattr(info, name) for name in dir(info) if name.startswith("st_")}
            fields.update(zip(("st_ino", "st_mtime_ns", "st_ctime_ns"), stamp))
            return SimpleNamespace(**fields)
        return info
    with mock.patch.object(Path, "stat", observed):
        yield stamp


def concurrent_consumer(shared, target, eligible):
    with cache.target_lease(target):
        cache.hydrate(shared, target, eligible)
        # Targets may be changed by Cargo without changing the shared snapshot.
        for path in target.glob("debug/deps/*.rlib"):
            atomic_file.write_bytes(path, b"private")


def interrupted_producer(shared, donor, eligible, copied):
    original = cache.shutil.copy2
    def pause(source, destination):
        original(source, destination)
        copied.set()
        multiprocessing.Event().wait(30)
    with mock.patch.object(cache.shutil, "copy2", side_effect=pause):
        cache.publish(shared, donor, eligible, {})


def lease_holder(target, entered, release):
    with cache.target_lease(target):
        entered.set()
        release.wait(30)


class AppDependencyCacheTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.shared = self.root / "cache"
        self.donor = self.root / "donor"
        self.eligible = {"leaf": {"key": "a" * 64, "library": "leaf", "source_directories": ["/registry/leaf"]}}

    def test_identity_includes_closure_features_sources_profiles_and_toolchain(self):
        manifest, metadata = registry_fixture(self.root)
        def keys(document=metadata, context="toolchain-one"):
            return cache.eligible_graphs(self.root, manifest, document, context)
        original = keys()
        self.assertEqual(set(original), {"leaf", "parent"})
        altered = copy.deepcopy(metadata)
        altered["resolve"]["nodes"][0]["features"] = ["different"]
        self.assertNotEqual(original["parent"]["key"], keys(altered)["parent"]["key"])
        self.assertNotEqual(original["leaf"]["key"], keys(context="toolchain-two")["leaf"]["key"])
        atomic_file.write_text(manifest, manifest.read_text() + "\n[profile.test]\nopt-level=2\n")
        self.assertNotEqual(original["parent"]["key"], keys()["parent"]["key"])
        atomic_file.write_text(self.root / "registry/src/index/leaf/lib.rs", "pub const VALUE: u8 = 2;")
        self.assertEqual(keys(), {})

    def test_entire_closure_excludes_build_scripts_macros_local_and_native_inputs(self):
        manifest, metadata = registry_fixture(self.root)
        for change in ("custom-build", "proc-macro", "local", "native"):
            altered = copy.deepcopy(metadata)
            leaf = altered["packages"][0]
            if change == "local":
                leaf["source"] = None
            elif change == "native":
                leaf["links"] = "native-library"
            else:
                leaf["targets"].append({"kind": [change]})
            with self.subTest(change=change):
                self.assertEqual(cache.eligible_graphs(self.root, manifest, altered, {}), {})

    def test_registry_checksum_added_file_and_missing_evidence_fall_back(self):
        manifest, metadata = registry_fixture(self.root)
        atomic_file.write_text(self.root / "registry/src/index/leaf/extra.rs", "extra")
        self.assertEqual(cache.eligible_graphs(self.root, manifest, metadata, {}), {})
        self.assertEqual(cache.hydrate(self.shared, self.root / "consumer", self.eligible), 0)

    def test_completed_units_are_copied_without_binaries_incremental_or_hardlinks(self):
        unit_fixture(self.donor)
        atomic_file.write_bytes(self.donor / "debug/app", b"application")
        (self.donor / "debug/incremental").mkdir()
        self.assertEqual(cache.publish(self.shared, self.donor, self.eligible, {}), 1)
        target = self.root / "consumer"
        self.assertEqual(cache.hydrate(self.shared, target, self.eligible), 1)
        self.assertFalse((target / "debug/app").exists())
        self.assertFalse((target / "debug/incremental").exists())
        output = next(target.glob("debug/deps/*.rlib"))
        cached = next(self.shared.glob("**/*.rlib"))
        self.assertNotEqual(output.stat().st_ino, cached.stat().st_ino)
        atomic_file.write_bytes(output, b"changed by Cargo")
        self.assertEqual(cached.read_bytes(), b"complete library")
        self.assertEqual(cache.hydrate(self.shared, target, self.eligible), 0)

    def test_old_finished_units_cannot_acquire_current_graph_provenance(self):
        from vm_acceptance.configuration import Clock
        from vm_acceptance.operation import Deadline, operation_scope
        from vm_acceptance.operation_executor import CaseLedger, ScenarioContext, case_ledger_scope
        from vm_acceptance.scenario_runtime import _FixtureBinding

        def forbidden_sleep(_seconds):
            raise AssertionError("invocation provenance does not wait for a filesystem clock")
        clock, ledger = Clock(lambda: 0.0, forbidden_sleep), CaseLedger()
        owner = self
        class InvocationFixtures:
            def compilation(self, *, deadline): ...
        class InvocationBackend:
            def compilation(self, *, deadline):
                with operation_scope(deadline), controlled_invocation_stamps(owner.donor) as stamp:
                    unit = unit_fixture(owner.donor)
                    before = cache.invocation_stamps(owner.donor)
                    old = cache.publish(owner.shared, owner.donor, owner.eligible, before)
                    (unit / "invoked.timestamp").unlink()
                    atomic_file.write_text(unit / "invoked.timestamp", "new compilation")
                    unchanged = cache.publish(owner.shared, owner.donor, owner.eligible, before)
                    stamp[:] = [102, 2_000, 2_000]
                    fresh = cache.publish(owner.shared, owner.donor, owner.eligible, before)
                    deadline.check("the owned compilation publication completed")
                    return old, unchanged, fresh
        fixtures = _FixtureBinding(SimpleNamespace(), InvocationBackend(), InvocationFixtures, ledger)
        context = ScenarioContext(None, None, fixtures, None,
            _budget_factory=lambda seconds, *, dilate: Deadline.after(seconds, dilate=dilate, clock=clock))
        def scenario(context: ScenarioContext):
            old, unchanged, fresh = context.fixtures.compilation(deadline=context.deadline(1, dilate=False))
            self.assertEqual(old, 0)
            self.assertEqual(unchanged, 0)
            self.assertEqual(fresh, 1)
        with case_ledger_scope(ledger):
            scenario(context)

    def test_corrupt_or_interrupted_population_is_a_miss(self):
        unit_fixture(self.donor)
        real_copy = cache.shutil.copy2
        def interrupt(source, destination):
            real_copy(source, destination)
            raise OSError("interrupted population")
        with mock.patch.object(cache.shutil, "copy2", side_effect=interrupt):
            self.assertEqual(cache.publish(self.shared, self.donor, self.eligible, {}), 0)
        self.assertEqual(cache.hydrate(self.shared, self.root / "empty", self.eligible), 0)
        cache.publish(self.shared, self.donor, self.eligible, {})
        artifact = next(self.shared.glob("**/*.rlib"))
        artifact.chmod(0o644)
        atomic_file.write_bytes(artifact, b"truncated")
        self.assertEqual(cache.hydrate(self.shared, self.root / "empty", self.eligible), 0)
        self.assertFalse((self.root / "empty/debug/.fingerprint").exists())

    def test_interrupted_hydration_never_installs_a_finished_fingerprint(self):
        unit_fixture(self.donor)
        cache.publish(self.shared, self.donor, self.eligible, {})
        target = self.root / "consumer"
        with mock.patch.object(cache.shutil, "copy2", side_effect=OSError("interrupted copy")):
            self.assertEqual(cache.hydrate(self.shared, target, self.eligible), 0)
        self.assertEqual(list(target.glob("debug/.fingerprint/leaf-*")), [])
        self.assertEqual(cache.hydrate(self.shared, target, self.eligible), 1)

    def test_env_inputs_outside_package_and_external_depinfo_are_not_cached(self):
        unit_fixture(self.donor)
        depinfo = next(self.donor.glob("debug/deps/*.d"))
        original = depinfo.read_text()
        for extra in ("# env-dep:SEEDDESK_APP_BUILD_ID=exact\n", "object: /outside/input.rs\n"):
            atomic_file.write_text(depinfo, original + extra)
            self.assertEqual(cache.publish(self.shared, self.donor, self.eligible, {}), 0)

    def test_concurrent_consumers_and_producers_have_independent_mutable_targets(self):
        unit_fixture(self.donor)
        context = multiprocessing.get_context("fork")
        producers = [context.Process(target=cache.publish, args=(self.shared, self.donor, self.eligible, {})) for _ in range(3)]
        for process in producers:
            process.start()
        for process in producers:
            process.join(60)
            self.assertEqual(process.exitcode, 0)
        self.assertEqual(len(list(self.shared.glob("**/unit.json"))), 1)
        consumers = [context.Process(target=concurrent_consumer, args=(self.shared, self.root / f"consumer-{index}", self.eligible)) for index in range(3)]
        for process in consumers:
            process.start()
        for process in consumers:
            process.join(60)
            self.assertEqual(process.exitcode, 0)
        self.assertEqual(next(self.shared.glob("**/*.rlib")).read_bytes(), b"complete library")

    def test_killed_producer_leaves_no_visible_snapshot_and_retry_can_publish(self):
        unit_fixture(self.donor)
        context = multiprocessing.get_context("fork")
        copied = context.Event()
        process = context.Process(target=interrupted_producer, args=(self.shared, self.donor, self.eligible, copied))
        process.start()
        try:
            self.assertTrue(copied.wait(20))
            process.kill()
            process.join(60)
            self.assertIsNotNone(process.exitcode)
            self.assertEqual(cache.hydrate(self.shared, self.root / "consumer", self.eligible), 0)
            self.assertEqual(cache.publish(self.shared, self.donor, self.eligible, {}), 1)
        finally:
            if process.is_alive():
                process.kill()
                process.join(60)

    def test_a_rooted_target_lease_lives_below_artifacts_not_beside_the_target(self):
        # Beside the target the lock stood at a worktree root, where the Mutator
        # broker's clean-snapshot inspection counted it as an unexpected ignored
        # input and refused the next gate. Below `.artifacts/` it is known output.
        target = self.root / "target"
        target.mkdir()
        with cache.target_lease(target, self.root):
            locks = list((self.root / ".artifacts" / "app-cargo-locks").glob("*.lock"))
            self.assertEqual(len(locks), 1)
            self.assertFalse((self.root / ".target.seeddesk-app-cargo.lock").exists())

    def test_target_lease_serializes_two_consumers_of_the_same_target(self):
        context = multiprocessing.get_context("fork")
        entered = [context.Event(), context.Event()]
        release = [context.Event(), context.Event()]
        processes = [context.Process(target=lease_holder, args=(self.root / "target", entered[i], release[i])) for i in range(2)]
        processes[0].start()
        try:
            self.assertTrue(entered[0].wait(20))
            processes[1].start()
            self.assertFalse(entered[1].wait(0.2))
            release[0].set()
            self.assertTrue(entered[1].wait(20))
            release[1].set()
        finally:
            for event in release:
                event.set()
            for process in processes:
                if process.pid is not None:
                    process.join(60)
                    if process.is_alive():
                        process.kill()
                        process.join(60)
        self.assertEqual([process.exitcode for process in processes], [0, 0])

    def test_unsupported_native_rust_is_refused_even_with_a_valid_archive(self):
        manifest, metadata = registry_fixture(self.root)
        package = self.root / "registry/src/index/leaf"
        archive = self.root / "registry/cache/index/leaf.crate"
        old = cache.file_hash(archive)
        atomic_file.write_text(package / "lib.rs", '#[link(name="native", kind="static")] extern "C" {}')
        with atomic_file.replacing(archive, "wb") as output, \
                tarfile.open(archive, "w:gz", fileobj=output) as stream:
            stream.add(package, arcname="leaf")
        lock = manifest.with_name("Cargo.lock")
        atomic_file.write_text(lock, lock.read_text().replace(old, cache.file_hash(archive)))
        self.assertEqual(cache.eligible_graphs(self.root, manifest, metadata, {}), {})

    def test_debug_and_release_snapshots_stay_separate(self):
        unit_fixture(self.donor, profile="debug")
        unit_fixture(self.donor, profile="release")
        release = next(self.donor.glob("release/deps/*.rlib"))
        atomic_file.write_bytes(release, b"optimized release")
        self.assertEqual(cache.publish(self.shared, self.donor, self.eligible, {}), 2)
        consumer = self.root / "consumer"
        self.assertEqual(cache.hydrate(self.shared, consumer, self.eligible), 2)
        self.assertEqual(next(consumer.glob("debug/deps/*.rlib")).read_bytes(), b"complete library")
        self.assertEqual(next(consumer.glob("release/deps/*.rlib")).read_bytes(), b"optimized release")

    def test_unknown_cargo_inputs_never_enter_the_cache(self):
        ordinary = cache.cargo_command(TOOLCHAIN) + ["test", "--locked", "--all-targets"]
        self.assertTrue(cache.supported_command(ordinary))
        observed = ["/usr/bin/python3", "-B", str(ROOT / "scripts/build_cache.py"),
                    "--root", str(ROOT), "--target", str(ROOT / "target"), "--", *ordinary]
        self.assertTrue(cache.supported_command(observed))
        for arguments in (["--features", "extra"], ["--profile", "optimized"], ["--target", "another-target"], ["--config", "profile.dev.opt-level=3"]):
            self.assertFalse(cache.supported_command(ordinary + arguments))
            self.assertFalse(cache.supported_command(observed + arguments))

    def test_metadata_failure_still_executes_exact_cargo_and_preserves_failure(self):
        command = cache.cargo_command(TOOLCHAIN) + ["build", "--release", "--locked"]
        with mock.patch.dict(os.environ, {"CARGO_HOME": "/proc/self/fd/9"}), mock.patch.object(cache.subprocess, "run") as run:
            run.side_effect = [subprocess.CompletedProcess([], 1, "", "metadata unavailable"), subprocess.CompletedProcess(command, 17)]
            self.assertEqual(cache.run(self.root, self.root / "Cargo.toml", self.root / "target", self.shared, command), 17)
            self.assertEqual(run.call_args.args[0], command)
            self.assertFalse(self.shared.exists())

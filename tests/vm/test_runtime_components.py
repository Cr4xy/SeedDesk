#!/usr/bin/env python3
"""Tests for runtime_components and component_store: reuse requires an exact HEAD key, matching
digests, and a clean tree, and LRU eviction never drops a leased entry. Uses minimal ELF images with
build-identity slots and stubbed execution probes.
"""

from __future__ import annotations

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import struct
import subprocess
import sys
import time
from types import SimpleNamespace
import unittest
from unittest import mock

_TESTS_VM = os.fspath(Path(__file__).resolve().parent)
if _TESTS_VM not in sys.path:
    sys.path.insert(0, _TESTS_VM)

from repo_test_support import (  # noqa: E402
    FixtureRepo, ROOT, capture_streams, clean_environ, commit_all, enter_clean_environ, enter_patches,
    git, job_def, load_script_module, read_json, temp_dir, write_file, write_files, write_job_definitions,
    write_json,
)

import build_identity  # noqa: E402
import build_inputs  # noqa: E402
import component_store  # noqa: E402
import fault_runtime  # noqa: E402
import localization_catalogs  # noqa: E402
import production_build_inputs  # noqa: E402
import runtime_assets  # noqa: E402
import runtime_components  # noqa: E402
from runtime_components import ComponentError, NotReused  # noqa: E402
import runtime_snapshots  # noqa: E402
import test_job_model  # noqa: E402

SCRIPTS = ROOT / "scripts"
SHT_PROGBITS = 1
SHT_STRTAB = 3
SHF_ALLOC = 0x2
DESKTOP = "build-runtime-desktop"
ROOT_JOB = "build-runtime-root"
MUTATOR = "build-runtime-mutator"
X_SERVER = "build-xserver"
DESKTOP_PAYLOADS = {"seeddesk-desktop": b"desktop", "seeddesk-session-bus-holder": b"holder"}


def elf_image(payload: bytes, shared_slot: bool = False) -> bytes:
    """Minimal 64-bit ELF with a .rodata payload, unstamped build-identity slot, and optional
    shared-crate slot as apps built on SeedDesk's shared crates reserve.
    """

    sections = [(b".rodata", SHT_PROGBITS, payload),
                (build_identity.SECTION_NAME.encode(), SHT_PROGBITS,
                 build_identity.MARKER + b"\0" * build_identity.FIELD_BYTES)]
    if shared_slot:
        sections.append((build_identity.SHARED_SECTION_NAME.encode(), SHT_PROGBITS,
                         build_identity.SHARED_MARKER + b"\0" * build_identity.FIELD_BYTES))
    names = b"\0"
    name_offsets = []
    for name, _kind, _data in sections:
        name_offsets.append(len(names))
        names += name + b"\0"
    shstrtab_name = len(names)
    names += b".shstrtab\0"
    body = b""
    offsets = []
    for _name, _kind, data in sections:
        offsets.append(64 + len(body))
        body += data
    names_offset = 64 + len(body)
    body += names
    section_header_offset = 64 + len(body)
    headers = [struct.pack("<IIQQQQIIQQ", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)]
    for (_name, kind, data), name_offset, offset in zip(sections, name_offsets, offsets):
        headers.append(struct.pack("<IIQQQQIIQQ", name_offset, kind, SHF_ALLOC, 0, offset, len(data), 0, 0, 1, 0))
    headers.append(struct.pack("<IIQQQQIIQQ", shstrtab_name, SHT_STRTAB, 0, 0, names_offset, len(names), 0, 0, 1, 0))
    header = (b"\x7fELF" + bytes([2, 1, 1, 0]) + b"\0" * 8
              + struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, 0, section_header_offset, 0, 64, 0, 0, 64,
                            len(headers), len(headers) - 1))
    return header + body + b"".join(headers)


def executable(path: Path, payload: bytes, identity: str | None = None, shared: str | None = None) -> bytes:

    image = elf_image(payload, shared_slot=shared is not None)
    if identity is not None:
        image = runtime_components.stamped(image, identity, os.fspath(path), shared)
    write_file(path, image, executable=True)
    return image


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _checkout(directory: Path) -> FixtureRepo:

    return FixtureRepo(directory / "checkout", user_name="Runtime Components",
                       gitignore="/target/\n/.artifacts/\n", files={"README.md": "fixture\n"}, commit_message="first")


def _install_probes(case: unittest.TestCase) -> list[tuple[str, str]]:

    probed: list[tuple[str, str]] = []

    def identity_probe(path: Path, expected: str) -> None:
        case.assertEqual(runtime_components.carried_identity(path.read_bytes(), os.fspath(path)), expected)
        probed.append((path.name, expected))

    def manifest_probe(path: Path, argument: str, expected: str) -> dict[str, str]:
        probed.append((f"{path.name} {argument}", expected))
        return {"build_id": expected}

    enter_patches(case, runtime_components, require_identity=identity_probe, require_manifest=manifest_probe)
    return probed


def _input_witness(root: Path, relative: str) -> dict:
    return {"schema": 1, "coverage": "depinfo-and-declared-build-inputs",
            "inputs": [["file", relative, build_inputs.file_digest(root / relative)]],
            "units": [{"target": "fixture"}]}


def _write_rust_record(root: Path, record: str, target: Path) -> Path:
    return write_json(root / runtime_components.RUST_RECORDS / f"{record}.json",
                      {"schema": 1, "target_directory": os.fspath(target), "executables": []})


def _write_fault_source(target: Path, name: str, features: tuple[str, ...] | None = None) -> bytes:
    """An unstamped executable as Cargo links it into the checked build's
    `release`, carrying the markers of `features` (by default every one
    its fault twin must carry)."""

    if features is None:
        features = runtime_components.FAULT_TEST_ONLY_FEATURES[name]
    markers = b"".join(runtime_components.TEST_ONLY_MARKER + feature.encode() + b";" for feature in features)
    return executable(target / "release" / name, f"checked {name}".encode() + markers)


def outputs_of(root: Path, head: str, payloads: dict[str, bytes]) -> dict:
    """Release outputs a component build at `head` leaves in `root`: its
    production executables, the only ones a component job builds."""

    images = {("production", name): executable(runtime_components.runtime_location(root, "production", name),
                                               payload, head)
              for name, payload in payloads.items()}
    for job, names in runtime_components.ROOT_WORKSPACE_COMPONENTS.items():
        if set(names) == set(payloads):
            production_build_inputs.write_receipt(
                root / "target", job.removeprefix("build-runtime-"), head, _input_witness(root, ".gitignore"),
                {name: digest(images[("production", name)]) for name in names})
    return images


class StoreTestCase(unittest.TestCase):

    KEY = "a" * 64

    def setUp(self) -> None:
        self.directory = temp_dir(self)
        self.builder = _checkout(self.directory / "builder")
        self.taker = _checkout(self.directory / "taker")
        self.taker.commit_file("README.md", "another commit\n", "another commit")
        self.store = self.directory / "store"
        self.environment = {component_store.STORE_ENVIRONMENT: os.fspath(self.store)}
        self.probed = _install_probes(self)

    def keys(self, key: str | dict[str, str]):
        return mock.patch.object(runtime_components, "head_keys",
                                 side_effect=lambda root, head, jobs, *_environment: {
                                     job: key[job] if isinstance(key, dict) else key for job in jobs})

    def deposit(self, job: str = DESKTOP, key: str | None = None, *, checkout: FixtureRepo | None = None,
                head: str | None = None, **kwargs) -> str:
        repo = self.builder if checkout is None else checkout
        return runtime_components.deposit(repo.root, job, key or self.KEY, head or repo.head, self.store, **kwargs)

    def reuse(self, job: str = DESKTOP, *, key: str | dict[str, str] | None = None,
              environment: dict[str, str] | None = None, root: Path | None = None, **kwargs) -> str:
        with self.keys(self.KEY if key is None else key):
            return runtime_components.reuse(self.taker.root if root is None else root, job,
                                            self.environment if environment is None else environment, **kwargs)

    def assert_not_reused(self, pattern: str, job: str = DESKTOP, **kwargs) -> None:
        with self.assertRaisesRegex(NotReused, pattern):
            self.reuse(job, **kwargs)

    def build_desktop(self, key: str | None = None) -> dict:

        images = outputs_of(self.builder.root, self.builder.head, DESKTOP_PAYLOADS)
        self.assertEqual(self.deposit(DESKTOP, key), "; its outputs are kept for other checkouts")
        return images

    def taken(self, variant: str, name: str) -> Path:
        return runtime_components.runtime_location(self.taker.root, variant, name)

    def entry(self, key: str | None = None) -> Path:
        return self.store / component_store.ENTRIES / production_build_inputs.cache_key(key or self.KEY)


class ProductionInputEvidenceTests(unittest.TestCase):
    def fixture(self):
        root = temp_dir(self)
        target = root / "target/component"
        source = root / "src/compiler_input.rs"
        output = target / "release/deps/libfixture-123.rlib"
        write_files(root, {
            "src/compiler_input.rs": "pub fn input() {}\n",
            "Cargo.toml": '[package]\nname="fixture"\nversion="0.1.0"\n',
            "Cargo.lock": "version = 3\n",
            "target/component/release/deps/libfixture-123.rlib": b"library",
            "target/component/release/deps/fixture-123.d": f"{output}: {source}\n",
        })
        observed = production_build_inputs.Observation()
        observed.line(json.dumps({"reason": "compiler-artifact", "package_id": "path+file://fixture#fixture@0.1.0",
                                  "manifest_path": str(root / "Cargo.toml"), "filenames": [str(output)],
                                  "profile": {"test": False}, "features": ["default"],
                                  "target": {"name": "fixture"}, "fresh": True}).encode())
        observed.line(b'{"reason":"build-finished","success":true}')
        return root, target, source, observed

    def assert_ineligible(self, pattern, root, target, observed, *extra):
        with self.assertRaisesRegex(build_inputs.Ineligible, pattern):
            production_build_inputs.collect(root, target, observed, *extra)

    def test_production_depinfo_uses_shared_streaming_reader_without_stat_ceiling(self):
        root, target, _source, observed = self.fixture()
        depinfo = target / "release/deps/fixture-123.d"
        # The stream itself, not dep-info's metadata size, supplies facts.
        with self.stat_override(depinfo, st_size=8 * 1024 ** 2 + 1), \
                mock.patch.object(build_inputs, "parse_depinfo", side_effect=AssertionError("whole text")):
            witness = production_build_inputs.collect(root, target, observed)
        self.assertIsNone(production_build_inputs.compare(root, witness))

    def test_cumulative_depinfo_fact_capacity_refuses_before_consuming_an_unbounded_stream(self):
        root, target, _source, observed = self.fixture()
        consumed = []
        def facts(_stream):
            for index in range(10000):
                consumed.append(index)
                yield "path", str(root / f"missing-{index}")
        def capacity(size, **_kwargs):
            if size > 20000:
                raise component_store.StoreError("fixture physical memory exhausted")
        with mock.patch.object(build_inputs, "depinfo_facts", facts), \
                mock.patch.object(component_store, "admit_memory", side_effect=capacity), \
                self.assertRaisesRegex(build_inputs.Ineligible, "bookkeeping needs available memory"):
            production_build_inputs.collect(root, target, observed)
        self.assertLess(len(consumed), 10000)
        self.assertGreater(len(consumed), 1)

    def test_witness_admits_final_sorted_copies_before_allocation(self):
        root, target, source, observed = self.fixture()
        actual_digest = build_inputs.file_digest
        locks = []
        def digest(path, **kwargs):
            result = actual_digest(path, **kwargs)
            if path == root / "Cargo.lock":
                locks.append(path)
            return result
        def facts(_stream):
            yield "path", str(root / "Cargo.lock")
            yield "path", str(source)
        actual_capacity = component_store.admit_memory
        def capacity(size, **kwargs):
            if len(locks) == 2:
                raise component_store.StoreError("fixture memory changed before final copies")
            return actual_capacity(size, **kwargs)
        with mock.patch.object(build_inputs, "depinfo_facts", facts), \
                mock.patch.object(build_inputs, "file_digest", side_effect=digest), \
                mock.patch.object(component_store, "admit_memory", side_effect=capacity), \
                mock.patch.object(production_build_inputs, "sorted", wraps=sorted, create=True) as sorting, \
                self.assertRaisesRegex(build_inputs.Ineligible, "bookkeeping needs available memory"):
            production_build_inputs.collect(root, target, observed)
        self.assertEqual(len(locks), 2)
        sorting.assert_not_called()

    def test_fresh_compiler_units_keep_their_sources_and_source_changes_are_misses(self):
        root, target, source, observed = self.fixture()
        inputs = production_build_inputs.collect(root, target, observed)
        self.assertIsNone(production_build_inputs.compare(root, inputs))
        write_file(source, "pub fn changed() {}\n")
        self.assertIn("compiler_input.rs differs", production_build_inputs.compare(root, inputs))

    def test_declared_missing_build_script_input_is_not_a_present_empty_file(self):
        root, target, _source, observed = self.fixture()
        out = target / "release/build/fixture/out"
        out.mkdir(parents=True)
        write_file(out.parent / "output", "cargo::rerun-if-changed=optional.txt\n")
        observed.line(json.dumps({"reason": "build-script-executed", "package_id": "path+file://fixture#fixture@0.1.0",
                                  "out_dir": str(out)}).encode())
        observed.began = None  # Inject immutable input time, independent of filesystem timestamp resolution.
        inputs = production_build_inputs.collect(root, target, observed)
        self.assertIsNone(production_build_inputs.compare(root, inputs))
        write_file(root / "optional.txt", b"")
        self.assertIn("optional.txt differs", production_build_inputs.compare(root, inputs))

    def test_no_artifacts_or_missing_depinfo_cannot_establish_input_evidence(self):
        root, target, _source, observed = self.fixture()
        self.assert_ineligible("no compiler inputs", root, target, production_build_inputs.Observation())
        (target / "release/deps/fixture-123.d").unlink()
        self.assert_ineligible("no dep-info", root, target, observed)

    def test_failed_or_incomplete_cargo_cannot_establish_selected_outputs(self):
        root, target, _source, observed = self.fixture()
        self.assert_ineligible("every selected executable", root, target, observed, ("missing-executable",))
        observed.line(b'{"reason":"build-finished","success":false}')
        self.assert_ineligible("successful completion", root, target, observed)

    def test_source_changed_during_compilation_cannot_be_deposited(self):
        root, target, source, observed = self.fixture()
        observed.began = source.stat().st_ctime_ns  # Inject the boundary; no clock race.
        self.assert_ineligible("changed while", root, target, observed)

    def depinfo_also_names(self, target, *paths):
        depinfo = target / "release/deps/fixture-123.d"
        rule = depinfo.read_text().rstrip("\n")
        write_file(depinfo, rule + "".join(f" {path}" for path in paths) + "\n")

    @staticmethod
    def settled(root):
        return max(path.lstat().st_ctime_ns for path in (root, *root.rglob("*"))) + 1

    @contextmanager
    def stat_override(self, target_path, **fields):
        actual = Path.stat
        def stat(path, *args, **kwargs):
            found = actual(path, *args, **kwargs)
            return SimpleNamespace(st_mode=found.st_mode, **fields) if path == target_path else found
        with mock.patch.object(Path, "stat", stat):
            yield

    def changed_at(self, folder, when):
        return self.stat_override(folder, st_ctime_ns=when)

    def test_a_crate_source_the_wrapper_unpacked_and_removed_is_its_cargo_home_not_an_input(self):
        """Build scripts resolving links (e.g. khronos_api) bypass /proc/self/fd/9 and record /tmp
        private Cargo homes deleted on exit, causing spurious "/tmp changed while the test build
        ran" failures.
        """
        root, target, _source, observed = self.fixture()
        home = Path(f"/tmp/seeddesk-cargo-home.{os.geteuid()}.FixtureGone1")
        self.assertFalse(home.exists(), "the wrapper removed this fixture's Cargo home")
        unpacked = home / "registry/src/index.crates.io-1949cf8c6b5b557f/khronos_api-3.1.0/api_webgl/extension.xml"
        self.depinfo_also_names(target, unpacked)
        observed.began = self.settled(root)
        with self.changed_at(Path("/tmp"), observed.began):
            witness = production_build_inputs.collect(root, target, observed)
        self.assertEqual([item for item in witness["inputs"] if "seeddesk-cargo-home" in item[1]], [])
        self.assertIsNone(production_build_inputs.compare(root, witness))

    def test_a_crate_source_named_in_the_accounts_shared_cargo_home_is_not_a_machine_bound_input(self):
        """Resolved symlinks into ~/.cargo/registry/src leaked 36 machine-local files into root
        witnesses, breaking cross-machine comparison; only Cargo source paths there are excluded.
        """
        import pwd
        root, target, _source, observed = self.fixture()
        shared = Path(pwd.getpwuid(os.geteuid()).pw_dir) / ".cargo"
        names = [shared / "registry/src/index.crates.io-1949cf8c6b5b557f/fixture-unpacked-0.0.0/src/lib.rs",
                 shared / "git/checkouts/fixture-0123456789abcdef/0123456/src/lib.rs"]
        self.depinfo_also_names(target, *names)
        observed.began = None  # No time boundary: what is recorded, not when, is this case.
        witness = production_build_inputs.collect(root, target, observed)
        self.assertEqual([item for item in witness["inputs"] if item[1].startswith(os.fspath(shared))], [])
        # Anything else of that home, and a look-alike outside it, stays an input.
        elsewhere = [shared / "fixture-not-a-cargo-source.toml",
                     root / "not-cargo/registry/src/index/crate-1.0.0/src/lib.rs"]
        self.depinfo_also_names(target, *elsewhere)
        witness = production_build_inputs.collect(root, target, observed)
        self.assertIn(["external-absent", os.fspath(elsewhere[0]), ""], witness["inputs"])
        self.assertIn(["absent", "not-cargo/registry/src/index/crate-1.0.0/src/lib.rs", ""], witness["inputs"])

    def test_an_absent_input_in_a_folder_every_process_writes_to_is_refused_whatever_its_change_time(self):
        """Sticky world-writable dirs (e.g. /tmp, 0o1777) have ctime polluted by unrelated
        processes, so absent inputs there cannot be proven absent and are always refused; private
        dirs still use ctime.
        """
        root, target, source, observed = self.fixture()
        shared, private = root / "shared", root / "private"
        shared.mkdir()
        shared.chmod(0o1777)
        private.mkdir(mode=0o700)
        self.depinfo_also_names(target, shared / "gone/input.rs")
        observed.began = self.settled(root)
        with self.subTest(shared="unchanged since the build began"):
            self.assert_ineligible("every process writes to", root, target, observed)
        with self.subTest(shared="changed while the build ran"), self.changed_at(shared, observed.began):
            self.assert_ineligible("every process writes to", root, target, observed)
        output = target / "release/deps/libfixture-123.rlib"
        write_file(output.with_name("fixture-123.d"), f"{output}: {source} {private / 'gone/input.rs'}\n")
        observed.began = self.settled(root)
        witness = production_build_inputs.collect(root, target, observed)
        self.assertIn(["absent", "private/gone/input.rs", ""], witness["inputs"])
        with self.changed_at(private, observed.began):
            self.assert_ineligible("private changed while", root, target, observed)

    def test_per_run_compiler_environment_prevents_cross_checkout_reuse(self):
        root, target, _source, observed = self.fixture()
        depinfo = target / "release/deps/fixture-123.d"
        write_file(depinfo, depinfo.read_text() + "# env-dep:SEEDDESK_BUILD_ID=producer\n")
        self.assert_ineligible("per-run environment", root, target, observed)

    def test_unknown_schema_and_malformed_inputs_are_unavailable(self):
        root = Path("/fixture")
        for document in ({"schema": 99}, {}, {"schema": 1, "coverage": "depinfo-and-declared-build-inputs",
                         "inputs": [None], "units": [{}]}):
            self.assertIsNotNone(production_build_inputs.compare(root, document))

    @mock.patch.object(component_store, "memory_available", new=lambda: 8 * 1024 ** 3)
    def test_production_receipt_and_observations_exceed_former_caps_without_lost_units(self):
        target = temp_dir(self)
        inputs = {"metadata": "x" * (8 * 1024 ** 2 + 1)}
        outputs = {"fixture": "a" * 64}
        production_build_inputs.write_receipt(target, "root", "build", inputs, outputs)
        self.assertEqual(production_build_inputs.read_receipt(target, "root", "build", outputs), inputs)
        with self.assertRaises(build_inputs.Ineligible):
            production_build_inputs.read_receipt(target, "root", "other-build", outputs)
        before = production_build_inputs.receipt_path(target, "root").read_bytes()
        with mock.patch.object(component_store, "memory_available", return_value=0), \
                self.assertRaises(build_inputs.Ineligible):
            production_build_inputs.write_receipt(target, "root", "new-build", inputs, outputs)
        self.assertEqual(production_build_inputs.receipt_path(target, "root").read_bytes(), before)
        observed = production_build_inputs.Observation()
        for index in range(20001):
            observed.line(json.dumps({"reason": "compiler-artifact", "serial": index, "data": "x" * 500}).encode())
        observed.line(b'{"reason":"build-finished","success":true}')
        self.assertIsNone(observed.unavailable)
        self.assertTrue(observed.finished)
        self.assertEqual([record["serial"] for record in observed.records], list(range(20001)))
        self.assertGreater(observed.bytes, 8 * 1024 ** 2)

    def test_cargo_diagnostics_are_visible_and_memory_refusal_invalidates_witness(self):
        observed = production_build_inputs.Observation()
        self.assertEqual(observed.line(b"compiler progress\n"), b"compiler progress\n")
        self.assertEqual(observed.line(b'{"reason":"compiler-message","message":{"rendered":"problem\\n"}}'),
                         b"problem\n")
        with mock.patch.object(component_store, "memory_available", return_value=0):
            observed.line(b'{"reason":"compiler-artifact"}')
        self.assertIsNotNone(observed.unavailable)
        self.assertEqual(observed.records, [])


class ReuseTests(StoreTestCase):

    def test_public_linked_build_checks_worker_input_evidence_before_replacing_outputs(self):
        self.store = self.taker.root / ".git/seeddesk/component-outputs"
        self.store.parent.mkdir(parents=True)
        built = self.build_desktop()
        linked = self.directory / "linked"
        self.taker.git("worktree", "add", "-q", "--detach", str(linked), self.taker.head)
        desktop = runtime_components.runtime_location(linked, "production", "seeddesk-desktop")
        self.reuse(root=linked, environment={}, public_build=True)
        expected = runtime_components.stamped(built[("production", desktop.name)], self.taker.head, desktop.name)
        self.assertEqual(desktop.read_bytes(), expected)
        # Keep the mapped key fixed while an actual compiler input changes.
        write_file(linked / ".gitignore", "/target/\n/.artifacts/\n/other/\n")
        commit_all(linked, "change witnessed input")
        self.assert_not_reused("gitignore differs", root=linked, environment={}, public_build=True)
        self.assertEqual(desktop.read_bytes(), expected)

    def test_public_build_prefers_common_store_and_respects_an_explicit_store(self):
        state = self.taker.root / ".git/seeddesk"
        common = state / "component-outputs"
        worker = state / "scheduler-work/stores/component-outputs"
        worker.parent.mkdir(parents=True)
        for store, payload in ((worker, b"worker X server"), (common, b"common X server")):
            component_store.publish(store, job=X_SERVER, key=self.KEY, outputs=[("production", "Xwayland", payload)])
        self.reuse(X_SERVER, environment={}, public_build=True)
        self.assertEqual(self.taken("production", "Xwayland").read_bytes(), b"common X server")
        self.assert_not_reused("no entry", X_SERVER, public_build=True)
        # Neither store's entry name vouches for its bytes.
        for store in (common, worker):
            write_file(store / component_store.ENTRIES / self.KEY / "Xwayland", b"different bytes")
        self.assert_not_reused("recorded digest", X_SERVER, environment={}, public_build=True)
        self.assertEqual(self.taken("production", "Xwayland").read_bytes(), b"common X server")

    def test_large_runtime_deposit_and_reuse_stream_without_compatibility_hydration(self):
        source = runtime_components.runtime_location(self.builder.root, "production", "Xwayland")
        source.parent.mkdir(parents=True)
        size = 256 * 1024 ** 2 + 1
        with source.open("wb") as stream:  # atomic-write: exempt owned sparse executable fixture
            stream.write(b"X server fixture")
            stream.truncate(size)
        source.chmod(0o755)
        with mock.patch.object(runtime_components, "read_executable", side_effect=AssertionError("hydrated image")), \
                mock.patch.object(component_store.Entry, "read", side_effect=AssertionError("hydrated entry")):
            self.deposit(X_SERVER)
            self.reuse(X_SERVER)
        copied = self.taken("production", "Xwayland")
        self.assertEqual(copied.stat().st_size, size)
        self.assertLess(copied.stat().st_blocks * 512, size // 100)
        self.assertEqual(build_inputs.file_digest(copied), build_inputs.file_digest(source))

    def test_shared_descriptor_stamp_matches_existing_fields_at_every_chunk_boundary(self):
        source = self.store.parent / "identity-image"
        original = executable(source, b"payload", self.builder.head, self.builder.head)
        expected = runtime_components.stamped(original, self.taker.head, "fixture", self.taker.head)
        with source.open("rb") as stream:
            for width in (1, 37, 255, 256, 257):
                blocks = (original[offset:offset + width] for offset in range(0, len(original), width))
                self.assertEqual(b"".join(build_identity.stamped_chunks(stream.fileno(), source, blocks,
                                    self.taker.head, self.taker.head)), expected)
        with source.open("r+b") as stream:  # atomic-write: exempt patch an owned private staged ELF fixture
            build_identity.stamp_descriptor(stream.fileno(), source, self.taker.head, self.taker.head)
        self.assertEqual(source.read_bytes(), expected)

    def test_manifest_probe_accepts_more_than_one_mib_with_resource_admission(self):
        probe = write_file(self.store.parent / "large-probe",
                           '#!/usr/bin/python3\nimport json\nprint(json.dumps({"build_id":"fixture","padding":"x"*(1024**2+1)}))\n',
                           executable=True)
        manifest = json.loads(runtime_components.probe(probe, "--seeddesk-manifest"))
        self.assertEqual(manifest["build_id"], "fixture")
        self.assertEqual(len(manifest["padding"]), 1024 ** 2 + 1)

    def test_an_unmapped_compiler_input_change_refuses_reuse_without_replacing_outputs(self):
        self.build_desktop()
        inputs = _input_witness(self.builder.root, "README.md")
        key = production_build_inputs.cache_key(self.KEY)
        with component_store.leased(self.store, key) as entry:
            images = [("production", name, entry.read("production", name)) for name in entry.outputs["production"]]
        component_store.publish(self.store, job=DESKTOP, key=key, outputs=images, inputs=inputs)
        earlier = executable(self.taken("production", "seeddesk-desktop"), b"previous runtime")
        self.assert_not_reused("README.md differs")
        self.assertEqual(self.taken("production", "seeddesk-desktop").read_bytes(), earlier)

    def test_old_entries_are_not_evidence_for_verified_rust_components(self):
        images = outputs_of(self.builder.root, self.builder.head, DESKTOP_PAYLOADS)
        component_store.publish(self.store, job=DESKTOP, key=self.KEY,
                                outputs=[(variant, name, image) for (variant, name), image in images.items()])
        with self.assertRaises(NotReused):
            self.reuse()
        with component_store.leased(self.store, self.KEY) as entry:
            entry.verify()

    def test_missing_receipt_preserves_the_build_but_deposits_nothing(self):
        outputs_of(self.builder.root, self.builder.head, DESKTOP_PAYLOADS)
        production_build_inputs.receipt_path(self.builder.root / "target", "desktop").unlink()
        self.assertIn("compiler input evidence unavailable", self.deposit())
        self.assertFalse(self.entry().exists())

    def test_corrupt_input_evidence_is_a_miss_before_any_output_is_restored(self):
        self.build_desktop()
        witness = self.entry() / component_store.INPUT_RECORD
        witness.chmod(0o600)
        write_file(witness, "{}")
        self.assert_not_reused("witness does not match")
        self.assertFalse(self.taken("production", "seeddesk-desktop").exists())

    def test_changed_output_cannot_be_deposited_with_an_older_build_receipt(self):
        self.build_desktop()
        executable(self.builder.root / "target/release/seeddesk-desktop", b"another binary", self.builder.head)
        self.assertIn("receipt belongs to another build", self.deposit(key="b" * 64))
        self.assertFalse(self.entry("b" * 64).exists())

    def test_a_key_built_in_one_checkout_is_taken_by_another_with_its_own_identity(self) -> None:
        built = self.build_desktop()
        self.assertEqual(self.reuse(), self.KEY)
        head = self.taker.head
        self.assertNotEqual(head, self.builder.head)
        for name in ("seeddesk-desktop", "seeddesk-session-bus-holder"):
            image = self.taken("production", name).read_bytes()
            self.assertEqual(runtime_components.carried_identity(image, name), head)
            self.assertTrue(os.access(self.taken("production", name), os.X_OK))
            self.assertEqual(image, runtime_components.stamped(built[("production", name)], head, name))
            # The fault executables are the checked builds', never a
            # component's.
            self.assertFalse(self.taken("fault", name).exists())
        self.assertIn(("seeddesk-desktop --seeddesk-manifest", head), self.probed)
        self.assertIn(("seeddesk-session-bus-holder", head), self.probed)
        # The entry itself is never written.
        with component_store.leased(self.store, production_build_inputs.cache_key(self.KEY)) as entry:
            self.assertEqual(entry.read("production", "seeddesk-desktop"), built[("production", "seeddesk-desktop")])

    def test_the_command_reports_beside_the_runs_log_only_when_it_took_the_outputs(self) -> None:
        """Whoever ran the job measures a run that took another checkout's
        outputs as the restoration it was (`reused`), never as the
        compilation the next checkout without an entry runs."""

        output = self.directory / "run"
        output.mkdir()
        environment = {**self.environment, runtime_components.OUTPUT_ENVIRONMENT: os.fspath(output)}
        command = ["--root", os.fspath(self.taker.root), "reuse", DESKTOP]
        with self.keys(self.KEY), mock.patch.dict(os.environ, environment), capture_streams():
            self.assertEqual(runtime_components.main(command), 1)
            self.assertFalse(runtime_components.reused(output), "a run that builds is measured as the build")
            self.build_desktop()
            self.assertEqual(runtime_components.main(command), 0)
        self.assertTrue(runtime_components.reused(output))
        self.assertFalse(runtime_components.reused(None))
        self.assertFalse(runtime_components.reused(self.directory / "another run"))
        write_file(output / runtime_components.REUSE_REPORT, "{")
        self.assertFalse(runtime_components.reused(output), "a report that cannot be read says nothing")

    def test_a_different_key_builds_and_leaves_the_checkouts_outputs_alone(self) -> None:
        self.build_desktop()
        earlier = executable(self.taken("production", "seeddesk-desktop"), b"an earlier build")
        self.assert_not_reused("has no usable entry in the store", key="b" * 64)
        self.assertEqual(self.taken("production", "seeddesk-desktop").read_bytes(), earlier)
        self.assertFalse(self.taken("fault", "seeddesk-desktop").exists())

    def test_a_corrupt_output_is_a_miss_and_a_later_gate_replaces_it(self) -> None:
        self.build_desktop()
        corrupt = self.entry() / "seeddesk-session-bus-holder"
        corrupt.chmod(0o700)
        write_file(corrupt, corrupt.read_bytes() + b"tampered")
        self.assert_not_reused("does not match its recorded digest")
        # Every output is checked before any is placed.
        self.assertFalse(self.taken("production", "seeddesk-desktop").exists())
        self.build_desktop()
        self.reuse()
        self.assertTrue(self.taken("production", "seeddesk-session-bus-holder").exists())
        with component_store.leased(self.store, production_build_inputs.cache_key(self.KEY)) as entry:
            entry.verify()

    def test_a_deposit_after_reuse_does_not_hash_the_store_again(self) -> None:
        self.build_desktop()
        self.reuse()
        with mock.patch.object(component_store.Entry, "verify", side_effect=AssertionError("hashed twice")):
            words = self.deposit(checkout=self.taker, built=False)
        self.assertEqual(words, "; its outputs were already kept for other checkouts")

    def test_a_partial_or_unreadable_entry_is_a_miss_and_a_later_gate_replaces_it(self) -> None:
        self.build_desktop()
        record = self.entry() / component_store.RECORD
        for damage, reason in (
            (lambda: None, "record cannot be read"),
            (lambda: write_file(record, "{"), "record cannot be read"),
            (lambda: write_json(record, {"schema": 1}), "not an entry record"),
        ):
            with self.subTest(reason=reason):
                record.unlink(missing_ok=True)
                damage()
                self.assert_not_reused(reason)
        self.assertFalse(self.taken("production", "seeddesk-desktop").exists())
        # A publication still being assembled is never an entry at all.
        write_file(self.store / component_store.INCOMING / "assembling" / component_store.RECORD, "{}")
        self.assert_not_reused("holds no entry for its key", key="c" * 64)
        # The next gate that builds the key retires the unusable entry and
        # keeps a whole one in its place.
        self.build_desktop()
        self.reuse()
        self.assertTrue(self.taken("production", "seeddesk-session-bus-holder").exists())

    def test_a_key_another_gate_kept_first_stays_as_it_is(self) -> None:
        self.build_desktop()
        before = (self.entry() / "seeddesk-desktop").stat().st_ino
        self.assertEqual(self.deposit(), "; its outputs were already kept for other checkouts")
        self.assertEqual((self.entry() / "seeddesk-desktop").stat().st_ino, before)

    def test_an_entry_kept_for_another_job_or_other_outputs_is_not_used(self) -> None:
        self.build_desktop()
        self.assert_not_reused("for build-runtime-desktop, not", MUTATOR)

    def test_an_entry_kept_with_fault_outputs_is_not_used(self) -> None:
        """A component job built its fault variant too before the checked
        builds took the fault executables over; an entry it kept then is no
        output of a component job any more."""

        head = self.builder.head
        outputs = [(variant, name, runtime_components.stamped(
            elf_image(f"{variant} {name}".encode()), head if variant == "production" else f"{head}-fault", name))
            for variant in ("production", "fault")
            for name in ("seeddesk-desktop", "seeddesk-session-bus-holder")]
        component_store.publish(self.store, job=DESKTOP, key=production_build_inputs.cache_key(self.KEY), outputs=outputs)
        self.assert_not_reused("other outputs of build-runtime-desktop")
        self.assertFalse(self.taken("production", "seeddesk-desktop").exists())

    def test_only_outputs_of_the_gated_commits_own_build_are_kept(self) -> None:
        outputs_of(self.builder.root, f"{self.builder.head}-dirty", DESKTOP_PAYLOADS)
        with self.assertRaisesRegex(ComponentError, "carries build identity"):
            self.deposit()
        self.assertFalse(self.entry().exists())

    def test_deposit_rechecks_source_after_reading_the_outputs(self) -> None:
        outputs_of(self.builder.root, self.builder.head, DESKTOP_PAYLOADS)
        read = runtime_components.executable_identities
        def edit_after_read(descriptor, path):
            image = read(descriptor, path)
            self.builder.write("README.md", "edited during publication\n")
            return image
        with mock.patch.object(runtime_components, 'executable_identities', side_effect=edit_after_read), \
                self.assertRaisesRegex(ComponentError, 'restore the clean committed revision'):
            self.deposit()
        self.assertFalse(self.entry().exists())
        self.builder.commit('moved')
        with self.assertRaisesRegex(ComponentError, 'sources changed'):
            # Clean but at another HEAD, with perfectly stamped old outputs.
            self.deposit(head=runtime_components.carried_identity(
                (self.builder.root / 'target/release/seeddesk-desktop').read_bytes(), 'desktop'))

    def test_uncommitted_changes_never_reuse(self) -> None:
        self.build_desktop()
        self.taker.write("README.md", "edited\n")
        self.assert_not_reused("uncommitted changes")

    def test_without_a_store_or_a_component_job_every_component_builds(self) -> None:
        self.assert_not_reused("no runtime component store", environment={})
        self.assert_not_reused("must name an absolute directory",
                               environment={component_store.STORE_ENVIRONMENT: "relative"})
        self.assert_not_reused("holds no entry for its key")
        self.assert_not_reused("no runtime component job", "tests-something")

    def notepad_app(self, shared: str | None = None) -> Path:
        app = SimpleNamespace(identifier="notepad", binary="notepad")
        executable(self.builder.root / "target/seeddesk-app-targets/notepad/release/notepad",
                   b"notepad", self.builder.head, shared=shared)
        enter_patches(self, runtime_components, load_apps=lambda _root: (app,))
        return self.taker.root / "target/seeddesk-app-targets/notepad/release/notepad"

    def test_an_app_payload_lands_in_its_own_target_and_the_x_server_unstamped(self) -> None:
        taken = self.notepad_app()
        write_file(runtime_components.runtime_location(self.builder.root, "production", "Xwayland"),
                   b"#!/bin/sh\nexit 0\n", executable=True)
        keys = {"build-app-notepad": "d" * 64, "build-xserver": "e" * 64}
        for job, key in keys.items():
            self.deposit(job, key)
            self.reuse(job, key=keys)
        self.assertEqual(runtime_components.carried_identity(taken.read_bytes(), "notepad"), self.taker.head)
        self.assertEqual(self.taken("production", "Xwayland").read_bytes(), b"#!/bin/sh\nexit 0\n")

    def test_an_app_payload_takes_this_checkouts_commit_as_its_shared_build_identity(self) -> None:
        """A payload kept at one commit names that commit as the source of its
        shared crates; the checkout taking it names its own, and an app of an
        asset repository keeps its repository's revision as its build identity."""
        taken = self.notepad_app(shared=self.builder.head)
        repository = "f" * 40
        self.deposit("build-app-notepad", "d" * 64)
        self.reuse("build-app-notepad", key="d" * 64)
        image = taken.read_bytes()
        self.assertEqual(runtime_components.carried_identity(image, "notepad"), self.taker.head)
        self.assertEqual(runtime_components.carried_shared_identity(image, "notepad"), self.taker.head)

        with mock.patch.object(runtime_components, "identity_head",
                               side_effect=lambda root, item, head: repository):
            self.reuse("build-app-notepad", key="d" * 64)
        image = taken.read_bytes()
        self.assertEqual(runtime_components.carried_identity(image, "notepad"), repository)
        self.assertEqual(runtime_components.carried_shared_identity(image, "notepad"), self.taker.head)
        self.assertEqual(image, runtime_components.stamped(
            elf_image(b"notepad", shared_slot=True), repository, "notepad", self.taker.head))

    def test_a_payload_whose_shared_crates_name_another_build_is_not_kept(self) -> None:
        self.notepad_app(shared=self.taker.head)
        with self.assertRaisesRegex(ComponentError, "carries shared build identity"):
            self.deposit("build-app-notepad", "d" * 64)
        self.assertFalse((self.store / component_store.ENTRIES / ("d" * 64)).exists())

    def test_the_command_says_why_it_builds_and_exits_one(self) -> None:
        self.build_desktop()
        command = ["--root", os.fspath(self.taker.root), "reuse", DESKTOP]
        for key, expected_status, snippet in (
            ("b" * 64, 1, "build-runtime-desktop builds here: its key at HEAD, bbbbbbbbbbbb, has no usable entry"),
            (self.KEY, 0, "took its outputs from the runtime component store"),
        ):
            with mock.patch.dict(os.environ, self.environment), self.keys(key), capture_streams() as (printed, _):
                self.assertEqual(runtime_components.main(command), expected_status)
            self.assertIn(snippet, printed.getvalue())

    def test_focused_reuse_reads_readonly_store_stamps_dirty_build_id_and_checks_witness(self) -> None:
        self.build_desktop()
        output = self.directory / "run-out"
        output.mkdir()
        # Dirty unrelated file: root workspace component carries a compiler-input
        # witness (`.gitignore`), so focused reuse succeeds and stamps the dirty ID.
        self.taker.write("README.md", "unrelated dirty edit\n")
        dirty_id = f"{self.taker.head}-dirty"
        env = {
            component_store.READ_ONLY_STORE_ENVIRONMENT: os.fspath(self.store),
            runtime_components.GIVEN_KEYS_ENVIRONMENT: json.dumps({DESKTOP: self.KEY}),
            runtime_components.OUTPUT_ENVIRONMENT: os.fspath(output),
        }
        key = runtime_components.reuse_for_focused(self.taker.root, DESKTOP, env, build_id=dirty_id)
        self.assertEqual(key, self.KEY)
        self.assertEqual(
            runtime_components.carried_identity(
                self.taken("production", "seeddesk-desktop").read_bytes(), "seeddesk-desktop",
            ),
            dirty_id,
        )
        self.assertFalse(runtime_components.reused(output), "focused reuse never writes a gate reuse receipt")
        self.taker.write(".gitignore", "/target/\n/.artifacts/\n/extra/\n")
        with self.assertRaisesRegex(NotReused, "gitignore differs"):
            runtime_components.reuse_for_focused(self.taker.root, DESKTOP, env, build_id=dirty_id)

    def test_focused_reuse_non_witnessed_component_reuses_untouched_dirty_and_refuses_touched(self) -> None:
        write_file(runtime_components.runtime_location(self.builder.root, "production", "Xwayland"),
                   b"#!/bin/sh\nexit 0\n", executable=True)
        self.deposit(X_SERVER, self.KEY)
        write_job_definitions(self.taker.root, [
            job_def(X_SERVER, "true", kind="build", description="The X server fixture.", skip_hashing=True),
        ])
        self.taker.write_files({
            "xwayland/source.c": "int main(void) { return 0; }\n",
            "xwayland/tjm.json": {"source.c": {"jobs": [X_SERVER]}},
            "unrelated/note.txt": "hello\n",
            "unrelated/tjm.json": {"note.txt": {"jobs": []}},
            "tjm.json": {"README.md": {"jobs": []}, ".gitignore": {"jobs": []}},
        })
        self.taker.commit("add xserver mapping")
        env = {
            component_store.READ_ONLY_STORE_ENVIRONMENT: os.fspath(self.store),
            runtime_components.GIVEN_KEYS_ENVIRONMENT: json.dumps({X_SERVER: self.KEY}),
        }
        # Unrelated dirty tracked and untracked files still allow focused reuse.
        self.taker.write("unrelated/note.txt", "dirty unrelated\n")
        self.taker.write("unrelated/extra.txt", "untracked unrelated\n")
        self.assertEqual(runtime_components.reuse_for_focused(self.taker.root, X_SERVER, env), self.KEY)
        self.assertEqual(self.taken("production", "Xwayland").read_bytes(), b"#!/bin/sh\nexit 0\n")
        # Untracked file inside a watched directory of the job fails closed.
        self.taker.write("xwayland/new_header.h", "#define X 1\n")
        with self.assertRaisesRegex(NotReused, "uncommitted changes touch inputs"):
            runtime_components.reuse_for_focused(self.taker.root, X_SERVER, env)
        (self.taker.root / "xwayland/new_header.h").unlink()
        # Tracked modification to a mapped input fails closed.
        self.taker.write("xwayland/source.c", "int main(void) { return 1; }\n")
        with self.assertRaisesRegex(NotReused, "uncommitted changes touch inputs"):
            runtime_components.reuse_for_focused(self.taker.root, X_SERVER, env)


class SharedObjectReadTests(unittest.TestCase):
    """Guards component_store.same_bytes and chunks against concurrent hard-link and unlink races
    between a reader's first and second look at a shared object.
    """

    def setUp(self) -> None:
        root = temp_dir(self)
        self.object = write_file(root / "objects/shared-object", b"shared object bytes")
        self.entry = root / "another-entry"
        self.entry.mkdir()

    def read_while(self, neighbour) -> bytes:
        read = component_store.chunks(self.object)
        first = bytes(next(read))
        neighbour()
        return first + b"".join(bytes(block) for block in read)

    def test_another_entry_sharing_or_retiring_the_object_while_it_is_read_changes_no_byte(self) -> None:
        self.assertEqual(self.read_while(lambda: os.link(self.object, self.entry / "output")), b"shared object bytes")
        self.assertEqual(self.read_while(lambda: (self.entry / "output").unlink()), b"shared object bytes")

    def test_bytes_written_while_the_object_is_read_are_still_refused(self) -> None:
        def grow() -> None:
            with self.object.open("ab") as stream:  # atomic-write: exempt the fixture's in-place writer is the subject
                stream.write(b" and more")
        with self.assertRaisesRegex(component_store.StoreError, "changed while reading"):
            self.read_while(grow)

    def test_two_looks_are_judged_by_the_files_identity_size_and_modification_time_alone(self) -> None:
        """The link tests discriminate only where a link moves the change time, which depends on the kernel's
        timestamp granularity; this holds the judgement itself, which also stands for the component store's
        entry read (`Entry.iter_output`), whose files nothing links."""
        positions = {"st_ino": 1, "st_dev": 2, "st_nlink": 3, "st_size": 6, "st_mtime_ns": 14, "st_ctime_ns": 15}
        def look(**changed: int) -> os.stat_result:
            fields = [0o100755, 42, 7, 1, 1000, 1000, 20, 1, 2, 3, 1.0, 2.0, 3.0, 1_000, 2_000, 3_000, 4096, 8, 0]
            for name, value in changed.items():
                fields[positions[name]] = value
            return os.stat_result(fields)
        before = look()
        self.assertTrue(component_store.same_bytes(before, look()))
        self.assertTrue(component_store.same_bytes(before, look(st_nlink=2, st_ctime_ns=3_001)),
                        "a neighbour's link moved the link count and the change time, and no byte")
        for changed in ({"st_mtime_ns": 2_001}, {"st_size": 21}, {"st_ino": 43}, {"st_dev": 8}):
            with self.subTest(**changed):
                self.assertFalse(component_store.same_bytes(before, look(**changed)))


class ReleaseOutputReadTests(unittest.TestCase):
    """Guards write_fault_copy against concurrent VM runs hard-linking and unlinking the same
    release-directory inodes into staging snapshots mid-read.
    """

    def setUp(self) -> None:
        root = temp_dir(self)
        self.path = root / "target/release/seeddesk-example"
        self.image = executable(self.path, b"production executable")
        self.staging = root / "target/seeddesk-vm-staging/vm-run"
        self.staging.mkdir(parents=True)

    def read_while(self, neighbour) -> bytes:
        with runtime_components.executable_descriptor(self.path) as (descriptor, metadata):
            read = runtime_components.executable_chunks(descriptor, metadata, self.path)
            first = bytes(next(read))
            neighbour()
            return first + b"".join(bytes(block) for block in read)

    def test_a_vm_run_linking_or_unlinking_an_executable_while_it_is_read_changes_no_byte(self) -> None:
        self.assertEqual(self.read_while(lambda: os.link(self.path, self.staging / self.path.name)), self.image)
        self.assertEqual(self.read_while(lambda: (self.staging / self.path.name).unlink()), self.image)

    def test_bytes_written_while_an_executable_is_read_are_still_refused(self) -> None:
        def grow() -> None:
            with self.path.open("ab") as stream:  # atomic-write: exempt the fixture's in-place writer is the subject
                stream.write(b" and more")
        with self.assertRaisesRegex(runtime_components.ComponentError, "changed while its output was read"):
            self.read_while(grow)


class CollectionTests(StoreTestCase):

    def keep(self, key: str, payload, *, inputs=None) -> None:
        component_store.publish(self.store, job=X_SERVER, key=key,
                                outputs=[("production", "Xwayland", payload)], inputs=inputs)

    def stored(self, key: str) -> Path:
        return self.store / component_store.ENTRIES / key

    def entries(self) -> list[str]:
        return sorted(os.listdir(self.store / component_store.ENTRIES))

    def test_streamed_component_publication_verifies_source_before_rename(self):
        def failed():
            yield b"image prefix"
            raise ValueError("source verification failed")
        with self.assertRaisesRegex(ValueError, "source verification failed"):
            self.keep(self.KEY, failed())
        self.assertFalse(self.stored(self.KEY).exists())
        self.assertEqual(list((self.store / component_store.INCOMING).iterdir()), [])
        self.keep(self.KEY, iter((b"first", b"last")))
        with component_store.leased(self.store, self.KEY) as entry:
            self.assertEqual(b"".join(entry.iter_output("production", "Xwayland")), b"firstlast")
            with self.assertRaises(component_store.Miss):
                list(entry.iter_output("production", "not-listed"))

    @mock.patch.object(component_store, "memory_available", new=lambda: 8 * 1024 ** 3)
    def test_sparse_component_output_and_witness_exceed_former_byte_limits(self):
        source = self.store.parent / "large-component"
        size = 256 * 1024 ** 2 + 1
        with source.open("wb") as stream:  # atomic-write: exempt owned sparse fixture
            stream.truncate(size)
        witness = {"compiler-inputs": "x" * (8 * 1024 ** 2 + 1)}
        self.keep(self.KEY, source, inputs=witness)
        with component_store.leased(self.store, self.KEY) as entry:
            self.assertEqual(entry.input_snapshot(), witness)
            with mock.patch.object(component_store, "memory_available", return_value=1):
                with self.assertRaisesRegex(component_store.Miss, "available memory"):
                    entry.read("production", "Xwayland")
                self.assertEqual(sum(map(len, entry.iter_output("production", "Xwayland"))), size)
        self.assertLess((self.stored(self.KEY) / "Xwayland").stat().st_blocks * 512, size // 100)

    def test_component_output_record_and_namespace_exceed_former_counts(self):
        with mock.patch.object(component_store.os, "fsync", lambda descriptor: None):
            component_store.publish(self.store, job=X_SERVER, key=self.KEY,
                                    outputs=(("production", f"output-{index:05d}", b"") for index in range(900)))
        self.assertGreater((self.stored(self.KEY) / component_store.RECORD).stat().st_size, 64 * 1024)
        with component_store.leased(self.store, self.KEY) as entry:
            self.assertEqual(len(entry.outputs["production"]), 900)
            entry.verify()
        directory = self.store / "large-namespace"
        directory.mkdir()
        for index in range(4097):
            (directory / str(index)).touch()
        self.assertEqual(len(component_store._names(directory)), 4097)

    def test_newest_component_may_exceed_lru_target_and_pressure_collection_still_works(self):
        self.keep("1" * 64, b"old")
        self.keep("2" * 64, b"new" * 4096)
        os.utime(self.stored("1" * 64), (1, 1))
        os.utime(self.stored("2" * 64), (2, 2))
        with mock.patch.object(component_store, "BUDGET_BYTES", 1):
            component_store.collect(self.store)
        self.assertEqual(self.entries(), ["2" * 64])
        component_store.collect(self.store, budget=0)
        self.assertEqual(self.entries(), [])

    def test_capacity_refuses_optional_publication_beside_a_live_reader_then_recovers(self):
        self.keep("1" * 64, b"a" * 8192)
        with component_store.leased(self.store, "1" * 64):
            with mock.patch.object(component_store.os, "statvfs", return_value=SimpleNamespace(
                    f_frsize=4096, f_bsize=4096, f_bavail=0, f_files=1, f_favail=0)), \
                    self.assertRaises(component_store.StoreError):
                self.keep("2" * 64, b"b" * 65536)
            self.assertEqual(self.entries(), ["1" * 64])
        self.keep("2" * 64, b"b" * 65536)
        self.assertIn("2" * 64, self.entries())
        self.assertEqual(list((self.store / component_store.INCOMING).iterdir()), [])

    def test_the_least_recently_used_entries_go_first(self) -> None:
        for index, key in enumerate(("1" * 64, "2" * 64, "3" * 64)):
            self.keep(key, bytes([index]) * 8192)
            os.utime(self.stored(key), (1000 + index, 1000 + index))
        # Reusing the oldest makes it the most recently used.
        with component_store.leased(self.store, "1" * 64):
            pass
        sizes = sum(component_store._allocated(self.stored(key)) for key in self.entries())
        result = component_store.collect(self.store, budget=sizes * 2 // 3)
        self.assertEqual(result.retired, 1)
        self.assertEqual(self.entries(), ["1" * 64, "3" * 64])
        self.assertEqual(os.listdir(self.store / component_store.RETIRED), [])

    def test_an_entry_being_reused_is_never_collected(self) -> None:
        self.keep("1" * 64, b"held")
        self.keep("2" * 64, b"idle")
        with component_store.leased(self.store, "1" * 64) as entry:
            result = component_store.collect(self.store, budget=0)
            self.assertEqual((result.retired, result.in_use), (1, 1))
            self.assertEqual(self.entries(), ["1" * 64])
            self.assertEqual(entry.read("production", "Xwayland"), b"held")
        self.assertEqual(component_store.collect(self.store, budget=0).retired, 1)
        self.assertEqual(self.entries(), [])

    def test_a_reuse_that_waited_on_a_retired_entry_misses_instead_of_reading_it(self) -> None:
        self.keep("1" * 64, b"retired")
        path = self.stored("1" * 64)
        retired = self.store / component_store.RETIRED / "gone"
        retired.parent.mkdir()
        real_open = component_store._open_directory

        def retire_after_opening(directory: Path) -> int:
            # The collector retires the entry between this reuse opening it
            # and holding it.
            descriptor = real_open(directory)
            if directory == path:
                os.rename(path, retired)
            return descriptor

        with mock.patch.object(component_store, "_open_directory", side_effect=retire_after_opening), \
                self.assertRaisesRegex(component_store.Miss, "retired while this reuse waited"):
            with component_store.leased(self.store, "1" * 64):
                self.fail("a retired entry was leased")

    def test_an_abandoned_publication_and_a_retirement_left_halfway_are_cleared(self) -> None:
        self.keep("1" * 64, b"kept")
        incoming = self.store / component_store.INCOMING
        abandoned = incoming / "abandoned"
        write_file(abandoned / "Xwayland", b"half")
        old = time.time() - component_store.ABANDONED_PUBLICATION_SECONDS - 60
        os.utime(abandoned, (old, old))
        # One just made is its publisher's, which locks it a moment later.
        fresh = incoming / "just-made"
        fresh.mkdir()
        halfway = self.store / component_store.RETIRED / "halfway"
        halfway.mkdir(parents=True)
        component_store.collect(self.store)
        self.assertEqual(os.listdir(incoming), ["just-made"])
        self.assertEqual(os.listdir(self.store / component_store.RETIRED), [])
        self.assertEqual(self.entries(), ["1" * 64])

    def test_a_publication_in_progress_is_left_to_its_publisher(self) -> None:
        incoming = self.store / component_store.INCOMING / "in-progress"
        incoming.mkdir(parents=True)
        old = time.time() - component_store.ABANDONED_PUBLICATION_SECONDS - 60
        os.utime(incoming, (old, old))
        descriptor = os.open(incoming, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, descriptor)
        import fcntl
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        component_store.collect(self.store)
        self.assertTrue(incoming.is_dir())


class KeyTests(unittest.TestCase):

    def setUp(self) -> None:
        self.checkout = _checkout(temp_dir(self))
        root = self.checkout.root
        # A guest booting the runtime, as every real tree has: its key covers
        # the provisioned image, which no component job's key does.
        write_job_definitions(root, [
            job_def(DESKTOP, "true", kind="build", description="The desktop fixture.", skip_hashing=True),
            job_def("vm-desk", "true", kind="vm", description="A guest booting the desktop fixture.",
                    depends_on=[DESKTOP]),
        ])
        self.checkout.write_files({
            "desk.rs": "fn main() {}\n",
            "notes.txt": "unrelated\n",
            "tjm.json": {"desk.rs": {"jobs": [DESKTOP, "vm-desk"]}, "notes.txt": {"jobs": []},
                         "README.md": {"jobs": []}, ".gitignore": {"jobs": []}},
        })
        self.checkout.commit("definitions")
        from pool_host_stand_in import StandInSDScheduler

        self.scheduler = StandInSDScheduler()
        self.enterContext(self.scheduler.install())
        # The fixture names no asset repository of the enclosing gate's.
        enter_clean_environ(self, drop_names=("SEEDDESK_APP_REPOSITORIES",))

    def key(self, environment: dict[str, str] | None = None) -> str:
        return runtime_components.head_keys(self.checkout.root, self.checkout.head, (DESKTOP,),
                                            {} if environment is None else environment)[DESKTOP]

    def test_a_components_key_is_the_one_sdscheduler_gives_the_gate(self) -> None:
        recorded = self.key()
        planned = self.scheduler.plan(self.checkout.root, ignore_proofs=True, select_all=True,
                                      key_jobs=[DESKTOP, "vm-desk"])
        self.assertEqual(recorded, planned["named_keys"][DESKTOP],
                         "the key reuse looks up is the one the gate's SDScheduler gives the job")

    def test_a_run_uses_the_key_sdscheduler_handed_it_and_keys_nothing_else(self) -> None:
        handed = {"SEEDDESK_JOB_ID": DESKTOP, "SEEDDESK_JOB_KEY": "f" * 64}
        self.assertEqual(self.key(handed), "f" * 64)
        with self.assertRaisesRegex(ComponentError, "only a clean run of a job has its own key"):
            runtime_components.head_keys(self.checkout.root, self.checkout.head, ("vm-desk",),
                                         {**handed, "SEEDDESK_TEST_WORKER_CPUS": "2"})

    def test_a_key_changes_exactly_when_a_file_that_names_the_job_does(self) -> None:
        recorded = self.key()
        self.checkout.commit_file("notes.txt", "still unrelated\n", "unrelated")
        self.assertEqual(self.key(), recorded, "a change no entry ties to the job keeps its key")
        self.checkout.commit_file("desk.rs", "fn main() { changed(); }\n", "desktop source")
        self.assertNotEqual(self.key(), recorded, "a change to a named source gives the job a new key")


class DependencyMappingKeyTests(unittest.TestCase):
    """Real dependency mappings must reach every payload compiling them: a file a job's key covers is one whose
    entry names the job (`test_job_model.files_by_job`), which SDScheduler keys."""

    def named(self, source: str) -> set[str]:
        import host_requirements

        mapping = os.fspath(Path(source).parent / "tjm.json")
        contents = {
            "TestJobDefinitions.json": json.dumps(test_job_model.definitions_document(ROOT)).encode(),
            host_requirements.REQUIREMENTS_FILE: (ROOT / host_requirements.REQUIREMENTS_FILE).read_bytes(),
            mapping: (ROOT / mapping).read_bytes(),
            source: b"source",
        }

        class Tree(test_job_model.Tree):
            def files(self):
                return {path: digest(data) for path, data in contents.items()}

            def input_identities(self):
                return {path: ('100644', oid) for path, oid in self.files().items()}

            def read_many(self, paths):
                return {path: contents[path] for path in paths}

        snapshot = test_job_model.read_snapshot(Tree())
        self.assertEqual(snapshot.problems, ())
        return {job for job, files in test_job_model.files_by_job(snapshot).items() if source in files}

    def test_wait_source_and_manifest_reach_all_three_runtime_components(self) -> None:
        for source in ("crates/seeddesk-wait/src/lib.rs", "crates/seeddesk-wait/Cargo.toml"):
            with self.subTest(source=source):
                reached = self.named(source)
                for job in (ROOT_JOB, DESKTOP, MUTATOR):
                    self.assertIn(job, reached, f"{source} is compiled into {job}")

    def test_removable_protocol_reaches_every_payload_using_app_commons(self) -> None:
        source = "crates/seeddesk-service-wire/src/removable_devices_protocol.rs"
        reached = self.named(source)
        payloads = [job for job in reached if job.startswith("build-app-")]
        self.assertTrue(payloads, "the fixture must exercise real application payload mappings")
        definitions = test_job_model.read_snapshot(test_job_model.WorkingTree(ROOT)).definitions
        for job in definitions.groups["app-payloads-using-seeddesk-app-commons"]:
            if job.startswith("build-app-"):
                self.assertIn(job, reached, f"{source} is compiled into {job}")


class RuntimeAssetTests(unittest.TestCase):
    def test_real_font_identity_staging_and_missing_corrupt_or_link_refusals(self):
        asset, = (asset for asset in runtime_assets.ASSETS if not asset.generated)
        image = runtime_assets.read(asset, ROOT / asset.source)
        self.assertEqual(len(image), 16_437_364)
        root = temp_dir(self)
        source = write_file(root / asset.source, image)
        release = root / "release"
        release.mkdir()
        runtime_assets.stage(root, release)
        target = release / asset.name
        self.assertEqual(target.read_bytes(), image)
        self.assertEqual(target.stat().st_mode & 0o777, 0o555)
        catalogs = release / runtime_assets.CATALOGS
        self.assertEqual(runtime_assets.present(release), {asset.name: target, catalogs.name: catalogs})
        self.assertEqual(localization_catalogs.shared_sections(catalogs.read_bytes()), {},
                         "a tree without shared catalogs stages none")
        self.assertEqual(runtime_assets.names((asset.name, "seeddesk-mutator")), (asset.name,))
        changed = bytearray(image)
        changed[len(changed) // 2] ^= 1
        write_file(source, bytes(changed))
        with self.assertRaisesRegex(runtime_assets.AssetError, "content differs"):
            runtime_assets.stage(root, release)
        self.assertEqual(target.read_bytes(), image, "a refused update preserves the settled asset")
        write_file(source, image[:-1])
        with self.assertRaises(runtime_assets.AssetError):
            runtime_assets.read(asset, source)
        source.unlink()
        source.symlink_to(target)
        with self.assertRaises(runtime_assets.AssetError):
            runtime_assets.read(asset, source)
        source.unlink()
        with self.assertRaises(runtime_assets.AssetError):
            runtime_assets.read(asset, source)

    def test_shared_catalogs_are_built_from_their_declarations_and_refused_when_damaged(self):
        root = temp_dir(self)
        component = root / "crates" / "toolkit"
        write_files(component, {
            "en.json": '{"open": "Open"}', "de.json": '{"open": "Öffnen"}', "fr.json": '{"open": "Ouvrir"}',
            "own-en.json": '{"a": "A"}', "own-de.json": '{"a": "A"}', "own-fr.json": '{"a": "A"}',
            "lib.rs": (
                'static A: Catalog = Catalog::new("toolkit", include_str!("en.json"), include_str!("de.json"))'
                '.with_translations(&[("fr", seeddesk_locale::shared_translation!(include_str!("fr.json")))]);\n'
                'static B: Catalog = Catalog::new("own", include_str!("own-en.json"), include_str!("own-de.json"))'
                '.with_translations(&[("fr", include_str!("own-fr.json"))]);\n'),
        })
        font, = (asset for asset in runtime_assets.ASSETS if not asset.generated)
        write_file(root / font.source, runtime_assets.read(font, ROOT / font.source))
        release = root / "release"
        release.mkdir()
        runtime_assets.stage(root, release)
        catalogs = release / runtime_assets.CATALOGS
        # Only the shared declaration is installed; the embedded one is not.
        self.assertEqual(localization_catalogs.shared_sections(catalogs.read_bytes()),
                         {"fr": {"toolkit": '{"open": "Ouvrir"}'}})
        self.assertEqual(catalogs.stat().st_mode & 0o777, 0o555)
        write_file(component / "fr.json", json.dumps({"open": "Ouvrir {x}"}))
        with self.assertRaises(runtime_assets.AssetError):
            runtime_assets.stage(root, release)
        catalogs.chmod(0o644)
        image = catalogs.read_bytes()
        index_end = image.index(b"\n", len(localization_catalogs.SHARED_FORMAT))
        for damaged in (b"[]", b"not json", b'{"toolkit": {"fr": "{}"}}',
                        localization_catalogs.SHARED_FORMAT + b'{"fr":[0,1]}\n{}',
                        localization_catalogs.SHARED_FORMAT + b'{"xx":[0,2]}\n{}',
                        localization_catalogs.SHARED_FORMAT + b'{"fr":[0,2]}\n[]',
                        localization_catalogs.SHARED_FORMAT + b'{"fr":[0,13]}\n{"toolkit":1}',
                        image + b" ", image[:index_end] + image[index_end + 1:]):
            write_file(catalogs, damaged)
            with self.assertRaises(runtime_assets.AssetError):
                runtime_assets.present(release)


class CompositionTests(unittest.TestCase):

    def setUp(self) -> None:
        self.checkout = _checkout(temp_dir(self))
        self.root = self.checkout.root
        # A tiny declared data asset exercises the real composer, snapshot and
        # export transport without copying the full font into every fixture.
        self.checkout.commit_file("font.fixture", b"fixture\n", "font source")
        asset = runtime_assets.Asset("seeddesk-font-cjk", "font.fixture", 8, digest(b"fixture\n"))
        enter_patches(self, runtime_assets, ASSETS=(asset,))
        self.app = SimpleNamespace(identifier="notepad", binary="notepad")
        self.head = self.checkout.head
        self.images: dict[tuple[str, str], bytes] = {}
        for variant, identity, builds in (
            ("production", self.head, runtime_components.ROOT_WORKSPACE_COMPONENTS.values()),
            ("fault", f"{self.head}-fault", (item.names for item in runtime_components.FAULT_EXECUTABLES.values())),
        ):
            for names in builds:
                for name in names:
                    self.images[(variant, name)] = executable(self.location(variant, name),
                                                              f"{variant} {name}".encode(), identity)
        for name, payload in (("Xwayland", b"x server"), ("sdscheduler", b"sdscheduler")):
            write_file(self.location("production", name), payload, executable=True)
            self.images[("production", name)] = payload
        self.notepad = self.root / "target/seeddesk-app-targets/notepad/release/notepad"
        self.images[("production", "seeddesk-app-notepad")] = executable(self.notepad, b"notepad", self.head)
        self.catalogs: list[str] = []
        enter_patches(
            self, runtime_components,
            load_apps=lambda _root: (self.app,),
            build_catalog=lambda root, build_id, _apps: self._record_catalog(root, "production", build_id),
            build_fault_catalog=lambda root, build_id, _apps: self._record_catalog(root, "fault", f"{build_id}-fault"),
        )

    def location(self, variant: str, name: str) -> Path:
        return runtime_components.runtime_location(self.root, variant, name)

    def _record_catalog(self, root: Path, variant: str, identity: str) -> None:
        self.catalogs.append(identity)
        executable(runtime_components.runtime_location(root, variant, "seeddesk-app-catalog"), b"catalog", identity)

    def compose(self, **kwargs):
        return runtime_components.compose(self.root, report=lambda text: None, **kwargs)

    def compose_fault(self, **kwargs):
        return runtime_components.compose_fault(self.root, report=lambda text: None, **kwargs)

    @contextmanager
    def standin(self, identity: str | None = None):
        import app_standin

        path = self.root / "target/standin"
        if identity is None:
            write_file(path, b"refusing stand-in", executable=True)
        else:
            executable(path, b"refusing stand-in", identity)
        with mock.patch.object(app_standin, "ensure_standin", return_value=path) as ensure:
            yield path, ensure

    def published(self) -> Path:
        return self.root / "target" / runtime_snapshots.SNAPSHOTS / runtime_snapshots.CURRENT

    def test_shared_font_is_carried_once_and_corruption_is_refused(self):
        self.compose()
        self.compose_fault()
        name = runtime_assets.ASSETS[0].name
        self.assertEqual((self.published() / "production" / name).read_bytes(), b"fixture\n")
        self.assertFalse((self.published() / "fault" / name).exists())
        self.assertNotIn(name, [app.binary for app in runtime_components.load_apps(self.root)])
        # The immutable published snapshot survives later whole-file replacement.
        asset = self.root / runtime_components.PRODUCTION_RELEASE / name
        write_file(asset, b"corrupt\n")
        with self.assertRaisesRegex(ComponentError, "runtime asset content differs"):
            self.compose_fault()
        self.assertEqual((self.published() / "production" / name).read_bytes(), b"fixture\n")

    def test_a_build_that_composes_nothing_places_the_shared_font(self):
        """Guards scripts/canonical-runtime.sh (make build, make run-fast, Restart SeedDesk), which
        composes nothing: fresh checkouts lacked the staged font, failing runtime keep/install.
        """
        name = runtime_assets.ASSETS[0].name
        release = self.root / runtime_components.PRODUCTION_RELEASE
        self.assertFalse(os.path.lexists(release / name))
        with capture_streams():
            self.assertEqual(runtime_components.main(["--root", str(self.root), "stage-assets"]), 0)
        self.assertEqual(runtime_assets.present(release), {name: release / name})
        bare = temp_dir(self)
        write_file(bare / "font.fixture", b"fixture\n")
        runtime_components.stage_assets(bare, report=lambda text: None)
        bare_release = bare / runtime_components.PRODUCTION_RELEASE
        self.assertEqual(runtime_assets.present(bare_release), {name: bare_release / name},
                         "a checkout that has built nothing yet still receives the data")
        missing = runtime_assets.Asset(name, "missing", 8, digest(b"fixture\n"))
        with mock.patch.object(runtime_assets, "ASSETS", (missing,)), capture_streams() as (_, errors):
            self.assertEqual(runtime_components.main(["--root", str(self.root), "stage-assets"]), 1)
        self.assertIn("cannot read required runtime asset", errors.getvalue())

    def test_missing_font_source_refuses_composition(self):
        missing = runtime_assets.Asset("seeddesk-font-cjk", "missing", 8, digest(b"fixture\n"))
        with mock.patch.object(runtime_assets, "ASSETS", (missing,)), \
                self.assertRaisesRegex(ComponentError, "cannot read required runtime asset"):
            self.compose()

    def test_export_production_needs_no_fault_snapshot_and_freezes_exact_outputs(self):
        self.compose()
        destination = self.root.parent / "export"
        with mock.patch.object(runtime_components, "require_catalog"):
            runtime_components.export_production(self.root, self.head, destination)
        expected = {runtime_components.CATALOG_OUTPUT, *(name for _, _, _, name in
            runtime_components._release_outputs(runtime_components.runtime_components((self.app,))))}
        self.assertEqual({p.name for p in destination.iterdir()}, expected)
        self.assertFalse(self.published().exists())
        saved = (destination / "seeddesk").read_bytes()
        self.assertTrue((destination / "seeddesk").stat().st_mode & 0o111)
        write_file(self.root / "target/release/seeddesk", b"later build")
        self.assertEqual((destination / "seeddesk").read_bytes(), saved)

    def test_export_refuses_incomplete_symlink_and_foreign_outputs_without_publication(self):
        self.compose()
        source = self.root / "target/release/seeddesk"
        image = source.read_bytes()
        for defect in ("missing", "symlink", "foreign", "catalog", "commit"):
            with self.subTest(defect=defect):
                source.unlink(missing_ok=True)
                executable(source, b"seeddesk", self.head)
                if defect == "missing": source.unlink()
                elif defect == "symlink":
                    source.unlink()
                    source.symlink_to(self.root / "target/release/seeddesk-mutator")
                elif defect == "foreign": executable(source, b"foreign", "a" * 40)
                destination = self.root.parent / ("export-" + defect)
                probe = mock.Mock(side_effect=ComponentError("foreign catalog")) if defect == "catalog" else mock.Mock()
                with mock.patch.object(runtime_components, "require_catalog", probe), self.assertRaises(ComponentError):
                    runtime_components.export_production(self.root, "b" * 40 if defect == "commit" else self.head,
                                                         destination)
                self.assertFalse(destination.exists())
        source.unlink()
        write_file(source, image, executable=True)

    def test_diagnostic_composition_replaces_a_failed_payload_instead_of_using_stale_bytes(self):
        with self.standin() as (standin, ensure):
            self.compose(failed_apps={"notepad": "build-app-notepad"})
        ensure.assert_called_once_with(self.root, self.root / "target", self.head)
        staged = self.location("production", "seeddesk-app-notepad")
        self.assertEqual(staged.read_bytes(), standin.read_bytes())
        # The successful app's target stays intact, ready for strict composition.
        self.assertEqual(self.notepad.read_bytes(), self.images[("production", "seeddesk-app-notepad")])
        self.compose()
        self.assertEqual(staged.read_bytes(), self.images[("production", "seeddesk-app-notepad")])

    def test_diagnostic_composition_can_stage_a_missing_failed_payload(self):
        self.notepad.unlink()
        with self.standin():
            self.compose(failed_apps={"notepad": "build-app-notepad"})
        with self.assertRaises(runtime_components.ComponentError):
            self.compose()

    def test_unknown_failed_application_is_refused(self):
        with self.assertRaisesRegex(runtime_components.ComponentError, "unknown apps"):
            runtime_components.compose(self.root, failed_apps={"unknown": "build-app-unknown"})

    def test_the_fault_composition_publishes_a_failed_apps_stand_in_unchecked(self):
        failed = {"notepad": "build-app-notepad"}
        with self.standin() as (standin, _):
            self.compose(failed_apps=failed)
        # Without the same map the stand-in fails the identity check.
        with self.assertRaises(runtime_components.ComponentError):
            self.compose_fault()
        self.compose_fault(failed_apps=failed)
        published = self.published().resolve() / "production" / "seeddesk-app-notepad"
        self.assertEqual(published.read_bytes(), standin.read_bytes())

    def test_a_clean_checkout_composes_its_components_and_the_catalog(self) -> None:
        self.assertEqual(self.compose(), self.head)
        self.assertEqual(self.location("production", "seeddesk-app-notepad").read_bytes(),
                         self.images[("production", "seeddesk-app-notepad")])
        self.assertEqual(self.catalogs, [self.head])

    def test_an_output_another_checkout_state_left_is_refused(self) -> None:
        self.compose()
        self.compose_fault()
        executable(self.location("fault", "seeddesk-mutator"), b"stale", f"{'e' * 40}-fault")
        with self.assertRaisesRegex(ComponentError,
                                    "seeddesk-mutator carries build identity .*build-rust-mutator-fault left"):
            self.compose_fault()
        executable(self.location("production", "seeddesk-mutator"), b"stale", "e" * 40)
        with self.assertRaisesRegex(ComponentError,
                                    "seeddesk-mutator carries build identity .*build-runtime-mutator left"):
            self.compose()

    def test_the_release_runtime_needs_no_fault_executable(self) -> None:
        # What a gate hands over: Try freezes target/release and a landing
        # keeps it, so composing it reads no fault executable, and a checkout
        # whose fault directory is stale or empty still composes it.
        shutil.rmtree(self.root / runtime_components.FAULT_RELEASE)
        self.assertEqual(self.compose(), self.head)
        self.assertEqual(self.catalogs, [self.head])
        self.assertFalse((self.root / runtime_components.FAULT_RELEASE).exists())
        self.assertFalse(os.path.lexists(self.published()), "only the VM runtime is published for VM runs")

    def test_a_base_composition_needs_no_fault_mutator_and_preserves_the_complete_snapshot(self):
        self.compose()
        self.compose_fault()
        pointers = self.published().parent
        complete = (pointers / runtime_snapshots.MUTATOR_CURRENT).resolve()
        real = (complete / "fault" / "seeddesk-mutator").read_bytes()
        twin = self.location("fault", "seeddesk-mutator")
        # A missing twin and a foreign twin both must be ignored by the base.
        with self.standin(f"{self.head}-fault") as (standin, ensure):
            for stale in (None, "e" * 40):
                if stale is None:
                    twin.unlink()
                else:
                    executable(twin, b"foreign", f"{stale}-fault")
                self.compose_fault(include_mutator=False)
                self.assertEqual((self.published() / "fault" / "seeddesk-mutator").read_bytes(), standin.read_bytes())
                self.assertEqual((pointers / runtime_snapshots.MUTATOR_CURRENT).resolve(), complete)
                self.assertEqual((complete / "fault" / "seeddesk-mutator").read_bytes(), real)
                self.assertFalse(runtime_snapshots.read_record(self.published())["fault_mutator"])
            ensure.assert_called_with(self.root, self.root / "target" / "fault-mutator-standin", f"{self.head}-fault")
        with self.assertRaisesRegex(ComponentError, "seeddesk-mutator carries build identity"):
            self.compose_fault()

    def test_the_base_mutator_standin_answers_the_identity_and_refuses_a_launch(self):
        import app_standin

        standin = app_standin.ensure_standin(ROOT, self.root / "standin-target", f"{self.head}-fault")
        selected = self.root / "seeddesk-mutator-fault"
        os.link(standin, selected)
        identity = subprocess.run([str(selected), "--seeddesk-build-id"], capture_output=True, text=True, check=True)
        self.assertEqual(identity.stdout.strip(), f"{self.head}-fault")
        launched = subprocess.run([str(selected)], capture_output=True, text=True, check=False)
        self.assertEqual(launched.returncode, 2)
        self.assertIn("depend on build-runtime-fault-mutator", launched.stderr)

    def test_a_missing_fault_executable_is_refused_for_the_vm_runtime(self) -> None:
        self.compose()
        self.location("fault", "seeddesk-desktop").unlink()
        with self.assertRaisesRegex(ComponentError, "seeddesk-desktop cannot be opened"):
            self.compose_fault()

    def test_an_app_whose_shared_crates_name_another_build_is_refused(self) -> None:
        executable(self.notepad, b"notepad", self.head, shared=self.head)
        self.assertEqual(self.compose(), self.head)
        executable(self.notepad, b"notepad", self.head, shared="e" * 40)
        with self.assertRaisesRegex(ComponentError, "seeddesk-app-notepad carries shared build identity"):
            self.compose()

    def test_uncommitted_changes_compose_with_the_dirty_identity(self) -> None:
        self.checkout.write("README.md", "edited\n")
        dirty = f"{self.head}-dirty"
        for (variant, name), _image in list(self.images.items()):
            if name == "Xwayland":
                continue
            identity = dirty if variant == "production" else f"{dirty}-fault"
            path = self.notepad if name == "seeddesk-app-notepad" else self.location(variant, name)
            executable(path, f"{variant} {name}".encode(), identity)
        self.assertEqual(self.compose(), dirty)
        self.assertEqual(self.catalogs[-1], dirty)
        self.assertEqual(self.compose_fault(), dirty)
        self.assertEqual(self.catalogs[-1], f"{dirty}-fault")

    def test_the_fault_composition_publishes_the_runtime_vm_runs_stage(self) -> None:
        self.compose()
        published = self.published()
        self.assertFalse(os.path.lexists(published))
        self.compose_fault()
        self.assertTrue(published.is_symlink())
        expected = {variant: {"seeddesk-app-catalog"} for variant in runtime_snapshots.VARIANTS}
        expected["production"].update(asset.name for asset in runtime_assets.ASSETS)
        expected["fault"].update(runtime_components.PRODUCTION_FAULT_COPIES)
        for variant, name in self.images:
            expected[variant].add(name)
        for variant in runtime_snapshots.VARIANTS:
            self.assertEqual({path.name for path in (published / variant).iterdir()}, expected[variant])
        desktop = published.resolve() / "production" / "seeddesk-desktop"
        self.assertEqual(desktop.read_bytes(), self.images[("production", "seeddesk-desktop")])
        # A later build replaces the release file, as every writer of one
        # does; the published one keeps the composed bytes.
        release = self.location("production", "seeddesk-desktop")
        executable(release.with_name(".rebuilt"), b"rebuilt", f"{self.head}-dirty")
        release.with_name(".rebuilt").replace(release)
        self.assertEqual(desktop.read_bytes(), self.images[("production", "seeddesk-desktop")])

    def test_a_refused_composition_leaves_the_published_runtime_current(self) -> None:
        self.compose()
        self.compose_fault()
        current = self.published()
        before = os.readlink(current)
        # A release file another build replaced after `compose`: the VM
        # runtime publishes one build or none.
        release = self.location("production", "seeddesk-desktop")
        executable(release.with_name(".half"), b"half", f"{'e' * 40}")
        release.with_name(".half").replace(release)
        with self.assertRaises(ComponentError):
            self.compose_fault()
        self.assertEqual(os.readlink(current), before)


class FaultOutputsInPlaceTests(unittest.TestCase):
    """Ensures cross-machine `build-runtime-fault` outputs include `.artifacts/fault-target/release`
    fault executables rather than only Cargo step-1 outputs.
    """

    def setUp(self) -> None:
        directory = temp_dir(self)
        self.builder = _checkout(directory / "builder")
        self.reader = directory / "reader" / "checkout"
        self.reader.parent.mkdir()
        git(directory, "clone", "-q", os.fspath(self.builder.root), os.fspath(self.reader))
        self.head = self.builder.head
        _install_probes(self)

    def cargo_outputs(self, root: Path, job: str) -> None:
        """What the build's first step leaves, and what its checked store entry holds and restores: the
        executables Cargo linked into the checked target's `release`, and the build record naming that target."""
        item = runtime_components.FAULT_EXECUTABLES[job]
        target = root / "target/seeddesk-checked-tests" / item.record
        for name in item.names:
            _write_fault_source(target, name)
        _write_rust_record(root, item.record, target)

    def test_the_witness_of_a_fault_build_requires_its_stamped_fault_executables(self):
        job = "build-rust-desktop-all-features"
        self.cargo_outputs(self.reader, job)
        with self.assertRaisesRegex(ComponentError, "seeddesk-desktop"):
            runtime_components.fault_outputs_witness(self.reader, job)  # Only the Cargo outputs: a miss.
        runtime_components.publish_fault(self.reader, job, report=lambda _line: None)
        witnessed = runtime_components.fault_outputs_witness(self.reader, job)
        self.assertEqual(set(witnessed), {f".artifacts/fault-target/release/{name}"
                                          for name in runtime_components.FAULT_EXECUTABLES[job].names})
        stale = runtime_components.runtime_location(self.reader, "fault", "seeddesk-session-bus-holder")
        executable(stale, b"another commit's", f"{'e' * 40}-fault")
        with self.assertRaisesRegex(ComponentError, "seeddesk-session-bus-holder"):
            runtime_components.fault_outputs_witness(self.reader, job)

    def test_every_later_step_of_a_build_is_one_a_received_copy_reproduces_or_one_that_only_checks(self):
        """Store entries omit post-&& writes across machines, so every post-build step must be fault
        publication (reproduced on reader start) or a read-only check; new writing steps fail until
        reproduced.
        """
        import re
        checks = (re.compile(r"python3 -B scripts/desktop_test_registration\.py --record \S+"),
                  re.compile(r"python3 -B scripts/test_job_apps\.py (?:probe|workloads) .+"),
                  re.compile(r"python3 -B scripts/runtime_components\.py deposit --if-built \S+"))
        definitions = test_job_model.definitions_document(ROOT)
        commands = {job["id"]: job["command"] for job in definitions["jobs"] if job["kind"] == "build"}
        commands.update({job["id"]: job["command"] for job in definitions.get("app_job_template", ()) if job["kind"] == "build"})
        for path in sorted((ROOT / "apps").glob("*/TestJobDefinitions.json")):
            commands.update({job["id"]: job["command"] for job in read_json(path).get("jobs", ()) if job["kind"] == "build"})
        for job, command in sorted(commands.items()):
            # A component's `reuse || build`: either way its store entry is its whole output; what follows
            # the build applies to both.
            steps = re.split(r"\s*&&\s*", command.split(" || ")[-1])
            for step in steps[1:]:
                with self.subTest(job=job, step=step):
                    fault = re.fullmatch(r"python3 -B scripts/runtime_components\.py fault (\S+)", step)
                    if fault is not None:
                        self.assertEqual(fault.group(1), job)
                        self.assertIn(job, runtime_components.FAULT_EXECUTABLES)
                        continue
                    self.assertTrue(any(pattern.fullmatch(step) for pattern in checks),
                                    f"{job} runs a later step a received copy does not reproduce: {step}")


class FaultPublicationTests(unittest.TestCase):

    JOB = "build-rust-desktop-all-features"

    def setUp(self) -> None:
        self.checkout = _checkout(temp_dir(self))
        self.root = self.checkout.root
        self.build = runtime_components.FAULT_EXECUTABLES[self.JOB]
        self.target = self.root / "target/seeddesk-checked-tests/root-desktop-all-features"
        self.record_path = _write_rust_record(self.root, self.build.record, self.target)
        self.sources = {name: self.linked(name) for name in self.build.names}
        self.probed = _install_probes(self)

    def linked(self, name: str, features: tuple[str, ...] | None = None) -> bytes:
        return _write_fault_source(self.target, name, features)

    def publish(self, job: str | None = None) -> str:
        return runtime_components.publish_fault(self.root, job or self.JOB, report=lambda _line: None)

    def published(self, name: str) -> Path:
        return runtime_components.runtime_location(self.root, "fault", name)

    def test_the_checked_builds_executables_become_the_fault_executables(self) -> None:
        identity = self.publish()
        self.assertEqual(identity, f"{self.checkout.head}-fault")
        for name, source in self.sources.items():
            with self.subTest(name=name):
                image = self.published(name).read_bytes()
                self.assertEqual(image, runtime_components.stamped(source, identity, name))
                self.assertEqual((self.target / "release" / name).read_bytes(), source)
                self.assertTrue(os.access(self.published(name), os.X_OK))
                self.assertIn((name, identity), self.probed)
        self.assertIn(("seeddesk-desktop --seeddesk-manifest", identity), self.probed)
        self.assertFalse(runtime_components.runtime_location(self.root, "production", "seeddesk-desktop").exists())

    def test_fault_publication_streams_pinned_sparse_images_and_never_hydrates(self):
        source = self.target / "release/seeddesk-desktop"
        size = 256 * 1024 ** 2 + 1
        with source.open("r+b") as stream:  # atomic-write: exempt extend owned sparse fault fixture
            stream.truncate(size)
        def identity(path, expected):
            self.assertEqual(build_identity.read_build_id(path), expected)
        with mock.patch.object(runtime_components, "read_executable", side_effect=AssertionError("all images hydrated")), \
                mock.patch.object(Path, "read_bytes", side_effect=AssertionError("whole image hydration")), \
                mock.patch.object(runtime_components, "require_identity", side_effect=identity):
            result = self.publish()
        output = self.published("seeddesk-desktop")
        self.assertEqual(output.stat().st_size, size)
        self.assertLess(output.stat().st_blocks * 512, size // 100)
        digest = hashlib.sha256()
        with source.open("rb") as stream:
            for block in build_identity.stamped_chunks(stream.fileno(), source, component_store.chunks(source), result):
                digest.update(block)
        self.assertEqual(build_inputs.file_digest(output), digest.hexdigest())
        cache = output.parent / build_identity.STAMPED_DIRECTORY
        self.assertFalse(cache.exists(), "private temporary names must not accumulate remembered stamps")

    def test_late_fault_stamp_failure_preserves_all_published_executables(self):
        self.publish()
        before = {name: self.published(name).read_bytes() for name in self.build.names}
        for name in self.build.names:
            self.linked(name)
        bad = self.target / "release/seeddesk-session-bus-holder"
        image = bad.read_bytes().replace(build_identity.MARKER, b"!" * build_identity.MARKER_BYTES)
        write_file(bad, image)
        with self.assertRaises(ComponentError):
            self.publish()
        self.assertEqual({name: self.published(name).read_bytes() for name in self.build.names}, before)
        self.assertFalse(list(self.published("seeddesk-desktop").parent.glob(".*.reuse-*")))

    def test_a_dirty_checkout_publishes_its_dirty_fault_identity(self) -> None:
        self.checkout.write("README.md", "edited\n")
        identity = self.publish()
        self.assertEqual(identity, f"{self.checkout.head}-dirty-fault")
        self.assertEqual(runtime_components.carried_identity(self.published("seeddesk-desktop").read_bytes(),
                                                             "seeddesk-desktop"), identity)

    def test_a_build_lacking_a_marker_publishes_nothing(self) -> None:
        features = runtime_components.FAULT_TEST_ONLY_FEATURES["seeddesk-session-bus-holder"]
        self.linked("seeddesk-session-bus-holder", features[1:])
        with self.assertRaisesRegex(ComponentError,
                                    f"fault executable seeddesk-session-bus-holder lacks the marker of the "
                                    f"test-only feature {features[0]}"):
            self.publish()
        for name in self.build.names:
            self.assertFalse(self.published(name).exists())

    def test_a_build_without_its_record_or_its_executables_is_refused(self) -> None:
        (self.target / "release" / "seeddesk-desktop").unlink()
        with self.assertRaisesRegex(ComponentError, "seeddesk-desktop cannot be opened"):
            self.publish()
        self.record_path.unlink()
        with self.assertRaisesRegex(ComponentError, "left no readable build record"):
            self.publish()
        with self.assertRaisesRegex(ComponentError, "builds no fault executables"):
            self.publish("build-runtime-desktop")

    def test_the_command_publishes_or_says_why_not(self) -> None:
        command = ["--root", os.fspath(self.root), "fault", self.JOB]
        with capture_streams() as (printed, _):
            self.assertEqual(runtime_components.main(command), 0)
        self.assertIn(f"Published the fault executables seeddesk-desktop, seeddesk-session-bus-holder of "
                      f"{self.JOB}", printed.getvalue())
        self.record_path.unlink()
        with capture_streams() as (_, errors):
            self.assertEqual(runtime_components.main(command), 1)
        self.assertIn(f"The fault executables of {self.JOB} cannot be published", errors.getvalue())

    def test_publish_fault_accepts_an_alternate_record_name(self) -> None:
        alt_target = self.root / "target/alt-fault"
        _write_rust_record(self.root, "alt-fault-record", alt_target)
        for name in self.build.names:
            _write_fault_source(alt_target, name)
        self.record_path.unlink()
        identity = runtime_components.publish_fault(
            self.root, self.JOB, report=lambda _line: None, record="alt-fault-record",
        )
        self.assertEqual(identity, f"{self.checkout.head}-fault")
        for name in self.build.names:
            self.assertEqual(
                runtime_components.carried_identity(self.published(name).read_bytes(), name),
                identity,
            )

    def test_a_focused_runtimes_catalog_twin_is_the_production_catalog_with_the_fault_identity(self) -> None:
        head = self.checkout.head
        production = runtime_components.runtime_location(self.root, "production", "seeddesk-app-catalog")
        for name in runtime_components.PRODUCTION_FAULT_COPIES:
            executable(runtime_components.runtime_location(self.root, "production", name), b"history helper", head)
        image = executable(production, b"catalog", head)
        self.assertEqual(fault_runtime.publish_fault_catalog(self.root, head, report=lambda _line: None),
                         f"{head}-fault")
        twin = self.published("seeddesk-app-catalog")
        self.assertEqual(twin.read_bytes(), runtime_components.stamped(image, f"{head}-fault", "seeddesk-app-catalog"))
        for stale in (None, "e" * 40):
            with self.subTest(identity=stale):
                executable(production, b"catalog", stale)
                with self.assertRaisesRegex(ComponentError, "seeddesk-app-catalog carries build identity"):
                    fault_runtime.publish_fault_catalog(self.root, head, report=lambda _line: None)

    def test_a_focused_runtime_refuses_fault_executables_of_another_identity(self) -> None:
        head = self.checkout.head
        for build in runtime_components.FAULT_EXECUTABLES.values():
            for name in build.names:
                executable(self.published(name), name.encode(), f"{head}-fault")
        fault_runtime.require_fault_identities(self.root, head)
        executable(self.published("seeddesk-mutator"), b"stale", f"{'e' * 40}-fault")
        with self.assertRaisesRegex(ComponentError, "seeddesk-mutator carries build identity"):
            fault_runtime.require_fault_identities(self.root, head)
        with self.assertRaisesRegex(ComponentError, "carries build identity"):
            fault_runtime.require_fault_identities(self.root, f"{head}-dirty")


class FaultBuildCommandTests(unittest.TestCase):

    def setUp(self) -> None:
        self.root = temp_dir(self)

    def define(self, commands: dict[str, str]) -> None:
        write_job_definitions(self.root, [job_def(job, command, kind="build") for job, command in commands.items()])

    def run_builds(self, *, include_mutator: bool = True) -> int:
        with capture_streams():
            return fault_runtime.run_fault_builds(self.root, include_mutator=include_mutator)

    def test_every_fault_build_runs_serially_from_the_checkout(self) -> None:
        commands = {}
        for job in runtime_components.FAULT_EXECUTABLES:
            commands[job] = (
                "if [ -e active.lock ]; then exit 91; fi; "
                "touch active.lock; "
                f"printf '%s\\n' {shlex.quote(job)} >> order.log; "  # atomic-write: exempt fixture log read only after serial builds finish
                "rm -f active.lock; "
                f"touch {shlex.quote(job)}.done"
            )
        self.define(commands)
        self.assertEqual(self.run_builds(), 0)
        for job in runtime_components.FAULT_EXECUTABLES:
            self.assertTrue((self.root / f"{job}.done").is_file(), job)
        self.assertEqual(
            (self.root / "order.log").read_text(encoding="utf-8").splitlines(),
            list(runtime_components.FAULT_EXECUTABLES),
        )

    def test_without_mutator_skips_mutator_fault_build_and_identity_check(self) -> None:
        self.define({job: f"touch {job}.done" for job in runtime_components.FAULT_EXECUTABLES})
        self.assertEqual(self.run_builds(include_mutator=False), 0)
        for job in runtime_components.FAULT_EXECUTABLES:
            expected = job != runtime_components.MUTATOR_FAULT_BUILD
            self.assertEqual((self.root / f"{job}.done").is_file(), expected, job)

        head = "a" * 40
        for job, item in runtime_components.FAULT_EXECUTABLES.items():
            if job == runtime_components.MUTATOR_FAULT_BUILD:
                continue
            for name in item.names:
                executable(runtime_components.runtime_location(self.root, "fault", name), name.encode(), f"{head}-fault")
        fault_runtime.require_fault_identities(self.root, head, include_mutator=False)
        with self.assertRaises(ComponentError):
            fault_runtime.require_fault_identities(self.root, head, include_mutator=True)

    def test_restore_first_skips_compile_on_hit_and_compiles_on_miss(self) -> None:
        commands = {}
        for job in runtime_components.FAULT_EXECUTABLES:
            if job == "build-rust-desktop-all-features":
                commands[job] = (
                    "if [ \"${SEEDDESK_CHECKED_TEST_ADMISSION:-}\" = restore ]; then "
                    "touch desktop.restored; exit 0; fi; touch desktop.compiled"
                )
            else:
                # Simulate a store miss (exit 86), then a clean compile without admission set.
                commands[job] = (
                    "if [ \"${SEEDDESK_CHECKED_TEST_ADMISSION:-}\" = restore ]; then "
                    f"touch {job}.tried_restore; exit 86; fi; touch {job}.compiled"
                )
        self.define(commands)
        env = {
            "SEEDDESK_COMPONENT_STORE_READ_ONLY": os.fspath(self.root / "ro-store"),
            fault_runtime.GIVEN_ENVIRONMENTS: json.dumps({
                job: {"os": "linux"} for job in runtime_components.FAULT_EXECUTABLES
            }),
        }
        with mock.patch.dict(os.environ, env, clear=False):
            self.assertEqual(self.run_builds(include_mutator=False), 0)
        self.assertTrue((self.root / "desktop.restored").is_file())
        self.assertFalse((self.root / "desktop.compiled").exists())
        self.assertTrue((self.root / "build-rust-root-all-features.tried_restore").is_file())
        self.assertTrue((self.root / "build-rust-root-all-features.compiled").is_file())
        self.assertTrue((self.root / "build-rust-merge-manager-fault.tried_restore").is_file())
        self.assertTrue((self.root / "build-rust-merge-manager-fault.compiled").is_file())

    def test_focused_compile_command_narrows_real_root_fault_build_only(self) -> None:
        real_commands = fault_runtime.fault_build_commands(ROOT)
        narrowed = fault_runtime.focused_compile_command(
            fault_runtime.ROOT_FAULT_JOB, real_commands[fault_runtime.ROOT_FAULT_JOB],
        )
        self.assertIn("--record root-fault-focused", narrowed)
        self.assertIn("--target-name root-fault-focused", narrowed)
        self.assertIn("--build-invocation='-p seeddesk --all-features", narrowed)
        for name in runtime_components.ROOT_WORKSPACE_COMPONENTS["build-runtime-root"]:
            self.assertIn(f"--bin {name}", narrowed)
        self.assertTrue(narrowed.endswith(
            f"&& python3 -B scripts/runtime_components.py fault {fault_runtime.ROOT_FAULT_JOB} "
            f"--record {fault_runtime.ROOT_FOCUSED_RECORD}"
        ))
        self.assertEqual(
            fault_runtime.focused_compile_command(
                "build-rust-desktop-all-features", real_commands["build-rust-desktop-all-features"],
            ),
            real_commands["build-rust-desktop-all-features"],
        )
        self.assertEqual(
            fault_runtime.focused_compile_command(fault_runtime.ROOT_FAULT_JOB, "touch fixture.done"),
            "touch fixture.done",
        )

    def test_a_failing_build_fails_the_command_with_its_status(self) -> None:
        commands = {job: "true" for job in runtime_components.FAULT_EXECUTABLES}
        commands["build-rust-mutator-fault"] = "exit 7"
        self.define(commands)
        self.assertEqual(self.run_builds(), 7)

    def test_a_definition_without_a_fault_build_is_refused(self) -> None:
        self.define({"build-rust-root-all-features": "true"})
        with self.assertRaisesRegex(ComponentError, "declares no job build-rust-desktop-all-features"):
            fault_runtime.run_fault_builds(self.root)


class RuntimeSnapshotTests(unittest.TestCase):

    HEAD = "c" * 40

    def setUp(self) -> None:
        directory = temp_dir(self)
        self.target = directory / "target"
        self.production = self.target / "release"
        self.fault = directory / "fault-target" / "release"
        self.root = self.target / runtime_snapshots.SNAPSHOTS
        for name in ("seeddesk", "seeddesk-desktop", "seeddesk-renderer", "seeddesk-app-notepad"):
            executable(self.production / name, name.encode(), self.HEAD)
        for name in ("seeddesk", "seeddesk-desktop", "seeddesk-renderer"):
            executable(self.fault / name, name.encode(), f"{self.HEAD}-fault")
        write_file(self.production / "Xwayland", b"x server", executable=True)

    def replace(self, name: str, payload: bytes, identity: str | None) -> None:
        """Rebuild one release executable as every writer does: a new file
        renamed over the old one."""
        executable(self.production / f".{name}.new", payload, identity)
        (self.production / f".{name}.new").replace(self.production / name)

    def publish(self, build_id: str | None = None, **kwargs) -> Path:
        return runtime_snapshots.publish(
            self.production, self.fault, build_id,
            runtime_snapshots.run_inputs(self.production, self.fault), report=lambda _text: None, **kwargs)

    def published(self) -> set[str]:
        return {path.name for path in self.root.iterdir() if not path.name.startswith(".")} - {
            runtime_snapshots.CURRENT}

    def pin(self, *command: str, production: Path | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["/usr/bin/python3", "-B", os.fspath(SCRIPTS / "runtime_snapshots.py"), "pin", "--", *command,
             "--production-release-directory", os.fspath(production or self.production),
             "--fault-release-directory", os.fspath(self.fault)],
            env=clean_environ(drop_names=(runtime_snapshots.ENVIRONMENT,)), capture_output=True, text=True, timeout=60,
        )

    def test_the_run_inputs_are_what_the_layer_script_stages(self) -> None:
        self.assertEqual(runtime_snapshots.run_inputs(self.production, self.fault), {
            "production": ("seeddesk", "seeddesk-desktop", "seeddesk-renderer", "Xwayland", "seeddesk-app-notepad"),
            "fault": ("seeddesk", "seeddesk-desktop", "seeddesk-renderer"),
        })
        # A stale fault-directory data leaf never becomes a fault executable.
        name = runtime_assets.ASSETS[0].name
        executable(self.production / name, b"font data")
        executable(self.fault / name, b"stale font data")
        inputs = runtime_snapshots.run_inputs(self.production, self.fault)
        self.assertIn(name, inputs["production"])
        self.assertNotIn(name, inputs["fault"])

    def test_launch_and_staging_take_only_declared_generation_executables(self) -> None:
        names = ("seeddesk-app-catalog", "seeddesk-mutator", "seeddesk-recorder",
                 "seeddesk-merge-manager", "seeddesk-session-bus-holder")
        for name in (*names, "seeddesk-theme-check", "seeddesk-debug-helper",
                     *(asset.name for asset in runtime_assets.ASSETS)):
            executable(self.production / name, name.encode(), self.HEAD)
        expected = {"seeddesk-app-notepad", *names}
        self.assertEqual(set(runtime_snapshots.application_names(self.production)), expected)
        fixture = self.target.parent
        (fixture / "scripts").symlink_to(SCRIPTS, target_is_directory=True)
        for script, end in (("check.sh", "    STAGE_OUTPUT="),
                            ("run.sh", "LAUNCH_HANDED_OVER=1")):
            with self.subTest(script=script):
                source = (SCRIPTS / script).read_text(encoding="utf-8")
                start = source.index("RUNTIME_APPLICATIONS=")
                body = source[start:source.index(end, start)]
                command = ('set -eu\nROOT=$1\nDESKTOP=$2/seeddesk-desktop\n'
                           'RENDERER=$2/seeddesk-renderer\nLAUNCH_DESKTOP=$DESKTOP\n'
                           'LAUNCH_RENDERER=$RENDERER\nCONTROLLER=controller\n'
                           'as_user() { "$@"; }\nset -- controller launch\n' + body +
                           '\nprintf "%s\\n" "$@"\n')
                completed = subprocess.run(
                    ["/bin/sh", "-c", command, "sh", str(fixture), str(self.production)],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(completed.returncode, 0, completed.stderr)
                arguments = completed.stdout.splitlines()
                applications = {arguments[index + 1] for index, argument in enumerate(arguments)
                                if argument == "--application"}
                self.assertEqual(applications, {
                    f"{name.removeprefix('seeddesk-')}={self.production / name}" for name in expected})

    def test_a_runtime_whose_executables_name_two_builds_is_never_published(self) -> None:
        first = self.publish()
        self.replace("seeddesk-desktop", b"newer", f"{self.HEAD}-dirty")
        with self.assertRaisesRegex(runtime_snapshots.SnapshotError, "is not one finished build"):
            self.publish()
        self.replace("seeddesk-desktop", b"linked", None)
        with self.assertRaisesRegex(runtime_snapshots.SnapshotError, "never stamped"):
            self.publish()
        self.assertEqual(os.readlink(self.root / runtime_snapshots.CURRENT), first.name)
        self.assertEqual(self.published(), {first.name})
        self.assertFalse([path for path in self.root.iterdir() if path.name.startswith(".")])

    def test_an_unchanged_runtime_stays_the_one_runs_stage(self) -> None:
        first = self.publish()
        self.assertEqual(self.publish(), first)
        self.replace("seeddesk", b"rebuilt", self.HEAD)
        second = self.publish()
        self.assertNotEqual(second, first)
        self.assertEqual(self.published(), {second.name})

    def test_the_identity_the_runtime_agrees_on_is_the_one_it_must_carry(self) -> None:
        self.assertTrue(self.publish().name.startswith(f"{self.HEAD}-"))
        with self.assertRaisesRegex(runtime_snapshots.SnapshotError, "not one finished build"):
            self.publish("d" * 40)

    def test_a_run_holds_its_runtime_and_publication_retires_only_the_unheld(self) -> None:
        held = self.publish()
        descriptor = os.open(held / runtime_snapshots.PIN, os.O_RDONLY)
        try:
            import fcntl
            fcntl.flock(descriptor, fcntl.LOCK_SH)
            self.replace("seeddesk", b"second", self.HEAD)
            unheld = self.publish()
            self.replace("seeddesk", b"third", self.HEAD)
            current = self.publish()
            self.assertEqual(self.published(), {held.name, current.name})
            self.assertFalse(unheld.exists())
        finally:
            os.close(descriptor)
        self.replace("seeddesk", b"fourth", self.HEAD)
        self.publish()
        self.assertNotIn(held.name, self.published())

    def test_pin_hands_the_command_its_runtime_and_the_lock_lasts_as_long_as_it(self) -> None:
        published = self.publish()
        probe = ("import fcntl, os\n"
                 "runtime = os.environ['SEEDDESK_VM_RUNTIME']\n"
                 "descriptor = os.open(os.path.join(runtime, 'pin'), os.O_RDONLY)\n"
                 "try:\n"
                 "    fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
                 "    print(runtime, 'free')\n"
                 "except BlockingIOError:\n"
                 "    print(runtime, 'held')\n")
        completed = self.pin("/usr/bin/python3", "-c", probe)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(completed.stdout.split()[-2:], [os.fspath(published), "held"])
        # Once the run has ended, a publication retires what it held.
        self.replace("seeddesk", b"rebuilt", self.HEAD)
        self.publish()
        self.assertNotIn(published.name, self.published())

    def test_pin_refuses_without_a_runtime_or_for_other_release_directories(self) -> None:
        missing = self.pin("/bin/true")
        self.assertEqual(missing.returncode, 1)
        self.assertIn("no finished runtime has been published", missing.stderr)
        self.publish()
        other = self.target / "other"
        other.mkdir()
        refused = self.pin("/bin/true", production=other)
        self.assertEqual(refused.returncode, 1)
        self.assertIn("not the release directories this run names", refused.stderr)

    def test_fault_consumers_pin_the_complete_runtime_after_a_base_publication(self):
        for variant, identity in (("production", self.HEAD), ("fault", f"{self.HEAD}-fault")):
            executable((self.production if variant == "production" else self.fault) / "seeddesk-mutator",
                       variant.encode(), identity)
        complete = self.publish()
        standin = self.target / "standin"
        executable(standin, b"refuses", f"{self.HEAD}-fault")
        base = self.publish(self.HEAD, fault_overrides={"seeddesk-mutator": standin})
        probe = "import os; print(os.environ['SEEDDESK_VM_RUNTIME'])"
        def pinned(*args: str) -> str:
            result = self.pin("/usr/bin/python3", "-c", probe, *args)
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout.splitlines()[-1]
        for cases in ((), ("--case", "lifecycle"), ("--case", "window-control-cancellation")):
            self.assertEqual(pinned("--mode", "mutator", *cases), str(complete))
        for mode, case in (("desktop", "reload"), ("full", "mutator-shell"),
                           ("vkms", "rendering"), ("mutator", "interactive-exchange"),
                           ("mutator", "window-control"), ("mutator", "window-control-toolkits"),
                           ("mutator", "transcript-stress"), ("mutator", "selection-drag"),
                           ("mutator", "takeover-latency")):
            self.assertEqual(pinned("--mode", mode, "--case", case), str(base))
        # Reusing the complete snapshot must not collect either current one.
        self.assertEqual(self.publish(), complete)
        self.assertTrue(base.exists())
        (self.root / runtime_snapshots.MUTATOR_CURRENT).unlink()
        refused = self.pin("/bin/true", "--mode", "mutator", "--case", "lifecycle")
        self.assertEqual(refused.returncode, 1)
        self.assertIn("make job ID=build-runtime-fault-mutator", refused.stderr)


class DefinitionTests(unittest.TestCase):

    def test_the_composition_depends_on_every_component_job(self) -> None:
        definitions = test_job_model.definitions_document(ROOT)
        jobs = {job["id"]: job for job in definitions["jobs"]}
        composition = jobs[runtime_components.RUNTIME_JOB]
        self.assertEqual(composition["command"], "python3 -B scripts/runtime_components.py compose")
        apps = sorted(path.name for path in (ROOT / "apps").iterdir()
                      if (path / "seeddesk-app.toml").is_file())
        components = {*runtime_components.ROOT_WORKSPACE_COMPONENTS, "build-xserver", "build-sdscheduler",
                      *(f"build-app-{app}" for app in apps)}
        # The release runtime a gate hands over: no fault build is part of it.
        self.assertEqual(set(composition["depends_on"]), components)
        import vm_maintenance
        # The base runtime never builds or waits for the unused fault Mutator.
        fault = jobs[runtime_components.FAULT_RUNTIME_JOB]
        self.assertEqual(fault["command"], "python3 -B scripts/runtime_components.py compose-fault --without-mutator")
        self.assertEqual(set(fault["depends_on"]),
                         {runtime_components.RUNTIME_JOB, vm_maintenance.JOB,
                          *set(runtime_components.FAULT_EXECUTABLES) - {runtime_components.MUTATOR_FAULT_BUILD}})
        complete = jobs[runtime_components.MUTATOR_FAULT_RUNTIME_JOB]
        self.assertEqual(complete["command"], "python3 -B scripts/runtime_components.py compose-fault")
        self.assertEqual(set(complete["depends_on"]),
                         {runtime_components.FAULT_RUNTIME_JOB, runtime_components.MUTATOR_FAULT_BUILD})
        from vm_acceptance import file_ops_probe
        for job in definitions["jobs"]:
            if job["kind"] == "vm":
                with self.subTest(job=job["id"]):
                    needs_mutator = job["id"] in ("vm-mutator-conversation-chain", "vm-mutator-window-control-cancellation")
                    expected = [runtime_components.MUTATOR_FAULT_RUNTIME_JOB
                                if needs_mutator else runtime_components.FAULT_RUNTIME_JOB]
                    # A case that runs the file-operations probe also waits for
                    # the checked test build the probe is staged from.
                    arguments = shlex.split(job["command"])
                    case = arguments[arguments.index("--case") + 1]
                    if file_ops_probe.required((case,)):
                        expected.append(file_ops_probe.BUILD_JOB)
                    self.assertEqual(job["depends_on"], expected)
        import test_job_gate
        definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        self.assertEqual(test_job_gate.runtime_composition(definitions, vm_lab=True),
                         runtime_components.MUTATOR_FAULT_RUNTIME_JOB)
        for job in components:
            with self.subTest(job=job):
                self.assertTrue(jobs[job]["command"].startswith(
                    f"python3 -B scripts/runtime_components.py reuse {job} || "))
                self.assertNotIn("fault", jobs[job]["command"])

    def test_every_fault_build_compiles_checked_fault_executables_and_publishes_its_own(self) -> None:
        definitions = test_job_model.definitions_document(ROOT)
        jobs = {job["id"]: job for job in definitions["jobs"]}
        for job, build in runtime_components.FAULT_EXECUTABLES.items():
            with self.subTest(job=job):
                command = jobs[job]["command"]
                self.assertTrue(command.startswith(
                    f"python3 -B scripts/test_job_rust.py build --record {build.record} "), command)
                self.assertIn(" --fault-executables ", command)
                self.assertTrue(command.endswith(f" && python3 -B scripts/runtime_components.py fault {job}"),
                                command)
        # Every root workspace executable of the runtime has its fault twin,
        # from exactly one build.
        names = [name for build in runtime_components.FAULT_EXECUTABLES.values() for name in build.names]
        self.assertEqual(sorted(names), sorted(
            name for names in runtime_components.ROOT_WORKSPACE_COMPONENTS.values() for name in names
            if name not in runtime_components.PRODUCTION_FAULT_COPIES))
        self.assertEqual(set(names), set(runtime_components.FAULT_TEST_ONLY_FEATURES))
        # The tests that start a fault executable depend on the build that
        # publishes it, never on a release runtime component.
        for test, build in (("tests-root-headless-session", "build-rust-desktop-all-features"),
                            ("tests-root-actual-clients", "build-rust-desktop-all-features"),
                            ("tests-mutator-merge-manager-daemon", "build-rust-merge-manager-fault")):
            with self.subTest(test=test):
                self.assertIn(build, jobs[test]["depends_on"])
                self.assertFalse(set(jobs[test]["depends_on"]) & set(runtime_components.ROOT_WORKSPACE_COMPONENTS))

    def test_the_composition_proves_every_output_a_kept_build_requires_of_itself(self) -> None:
        # A running merge manager older than the commit it lands takes that
        # commit's own composition as the proof its runtime is complete.
        # Data assets are named by constants and are held by their own tests.
        source = (SCRIPTS.parent / "crates/seeddesk-core/src/canonical_build.rs").read_text(encoding="utf-8")
        declared = source.partition("pub const REQUIRED_CANONICAL_BUILD_OUTPUTS: &[&str] = &[")[2].partition("];")[0]
        required = {name.strip()[1:-1] for name in declared.split(",") if name.strip().startswith('"')}
        self.assertIn("seeddeskctl", required)
        composed = {name for _job, _stamped, _variant, name in
                    runtime_components._release_outputs(runtime_components.runtime_components(()))}
        self.assertLessEqual(required, composed | {runtime_components.CATALOG_OUTPUT})

    def test_the_release_builder_names_the_same_component_executables(self) -> None:
        module = load_script_module("seeddesk_release_builds_components", SCRIPTS / "release-builds.py")
        self.assertEqual(
            {f"build-runtime-{component}": names for component, names in module.COMPONENT_ARTIFACTS.items()},
            dict(runtime_components.ROOT_WORKSPACE_COMPONENTS))
        self.assertEqual(
            set(module.RELEASE_ARTIFACTS) - {runtime_components.CATALOG_OUTPUT},
            {name for names in module.COMPONENT_ARTIFACTS.values() for name in names},
            "every release executable but the catalog belongs to exactly one component")

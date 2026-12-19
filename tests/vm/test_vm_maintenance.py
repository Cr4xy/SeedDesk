"""Prebuild, component-store reuse, and witness verification for VM maintenance binaries."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))

import atomic_file  # noqa: E402
import build_identity  # noqa: E402
import component_store  # noqa: E402
import maintenance_controller  # noqa: E402
import production_build_inputs  # noqa: E402
import runtime_components  # noqa: E402
import test_job_model  # noqa: E402
import vm_maintenance  # noqa: E402
from test_build_identity import image_with_slots  # noqa: E402
from vm_acceptance import maintenance_fixture  # noqa: E402


FAKE_CARGO_SCRIPT = """#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

root = Path(os.getcwd()).resolve()
args = sys.argv[1:]
manifest = root / "Cargo.toml"
target_dir = root / "target"
build_id = None
binary = None
i = 0
while i < len(args):
    if args[i] == "--manifest-path":
        manifest = Path(args[i + 1]).resolve()
        i += 2
    elif args[i] == "--target-dir":
        target_dir = Path(args[i + 1]).resolve()
        i += 2
    elif args[i] == "--build-id":
        build_id = args[i + 1]
        i += 2
    elif args[i] == "--bin":
        binary = args[i + 1]
        i += 2
    else:
        i += 1

log_path = root / ".fake-cargo-invocations.jsonl"
with log_path.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps({"manifest": str(manifest), "target_dir": str(target_dir),
                             "build_id": build_id, "binary": binary, "args": args}) + "\\n")

release = target_dir / "release"
release.mkdir(parents=True, exist_ok=True)
output = release / binary
sys.dont_write_bytecode = True
sys.path.insert(0, str(root / "scripts"))
sys.path.insert(0, str(root / "tests/vm"))
import build_identity

def write_atomically(path: Path, data: bytes) -> None:
    tmp = path.with_name(path.name + ".new")
    tmp.write_bytes(data)
    tmp.replace(path)

if binary == "seeddeskctl-root":
    extra_marker = os.environ.get("FAKE_CONTROLLER_MARKER", "")
    write_atomically(
        output,
        (
            "#!/bin/sh\\n"
            f"# {extra_marker}\\n"
            'if [ "${1:-}" = "--seeddesk-root-controller-kind" ]; then\\n'
            '    printf "seeddesk-root-controller-v1\\\\n"\\n'
            "    exit 0\\n"
            "fi\\n"
            "exit 0\\n"
        ).encode("utf-8"),
    )
    output.chmod(0o755)
    dep = release / "seeddeskctl-root.d"
    extra_dep = os.environ.get("FAKE_CONTROLLER_EXTRA_DEP", "")
    extra_env = os.environ.get("FAKE_CONTROLLER_EXTRA_ENV", "")
    lines = [
        f"{output}: {root / 'root/controller/main.rs'} {root / 'root/support/atomic-file/src/lib.rs'}"
        + (f" {extra_dep}" if extra_dep else ""),
        f"# env-dep:SEEDDESK_BUILD_ID={build_id or 'head'}",
    ]
    if extra_env:
        lines.append(f"# env-dep:{extra_env}")
    write_atomically(dep, ("\\n".join(lines) + "\\n").encode("utf-8"))
    package_id = f"path+file://{manifest.parent}#seeddesk-root-controller@0.1.0"
else:
    template = (root / ".fake-bridge-template.bin").read_bytes()
    extra_marker = os.environ.get("FAKE_BRIDGE_MARKER", "").encode("ascii")
    write_atomically(output, template + extra_marker)
    output.chmod(0o755)
    if build_id:
        build_identity.stamp_build_id(output, build_id)
    dep = release / "seeddeskctl.d"
    extra_dep = os.environ.get("FAKE_BRIDGE_EXTRA_DEP", "")
    extra_env = os.environ.get("FAKE_BRIDGE_EXTRA_ENV", "")
    lines = [
        f"{output}: {root / 'src/bin/seeddeskctl.rs'} {root / 'crates/seeddesk-core/src/lib.rs'}"
        + (f" {extra_dep}" if extra_dep else ""),
    ]
    if extra_env:
        lines.append(f"# env-dep:{extra_env}")
    write_atomically(dep, ("\\n".join(lines) + "\\n").encode("utf-8"))
    package_id = f"path+file://{manifest.parent}#seeddesk@0.1.0"

artifact = {
    "reason": "compiler-artifact",
    "package_id": package_id,
    "manifest_path": str(manifest),
    "target": {"name": binary, "kind": ["bin"]},
    "profile": {"opt_level": "3"},
    "features": [],
    "filenames": [str(output)],
    "executable": str(output),
}
print(json.dumps(artifact), flush=True)
print(json.dumps({"reason": "build-finished", "success": True}), flush=True)
"""


def _git(cwd: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", *args],
        cwd=cwd,
        text=True,
        env={
            **os.environ,
            "GIT_AUTHOR_NAME": "SeedDesk Test",
            "GIT_AUTHOR_EMAIL": "test@seeddesk.invalid",
            "GIT_COMMITTER_NAME": "SeedDesk Test",
            "GIT_COMMITTER_EMAIL": "test@seeddesk.invalid",
        },
    ).strip()


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, text)


class VmMaintenanceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.base = Path(self.scratch.name)
        self.store = self.base / "component-store"
        self.store.mkdir()

    def _make_checkout(self, name: str = "checkout") -> Path:
        root = self.base / name
        root.mkdir(parents=True)
        _git(root, "init", "-q")
        _write(root / ".gitignore", "target/\n.artifacts/\n__pycache__/\n*.pyc\n.fake-cargo-invocations.jsonl\n.fake-bridge-template.bin\n")
        _write(
            root / "Cargo.toml",
            '[package]\nname = "seeddesk"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[[bin]]\nname = "seeddeskctl"\npath = "src/bin/seeddeskctl.rs"\n\n'
            '[dependencies]\nseeddesk-core = { path = "crates/seeddesk-core" }\n'
            'seeddesk-gpu = { path = "crates/seeddesk-gpu", optional = true }\n',
        )
        _write(root / "Cargo.lock", "version = 4\n")
        _write(root / "rust-toolchain.toml", '[toolchain]\nchannel = "1.95.0"\n')
        _write(root / "build.rs", "fn main() {}\n")
        _write(root / "src/bin/seeddeskctl.rs", "fn main() {}\n")
        _write(root / "crates/seeddesk-core/Cargo.toml", '[package]\nname = "seeddesk-core"\nversion = "0.1.0"\n')
        _write(root / "crates/seeddesk-core/src/lib.rs", "pub fn core() -> u32 { 1 }\n")
        _write(root / "crates/seeddesk-gpu/Cargo.toml", '[package]\nname = "seeddesk-gpu"\nversion = "0.1.0"\n')
        _write(root / "crates/seeddesk-gpu/src/lib.rs", "pub fn gpu() -> u32 { 1 }\n")
        _write(root / "protocols/demo.xml", "<protocol/>\n")
        _write(root / "config/locations.conf", "HOME=/tmp\n")
        _write(
            root / "config/programs.json",
            json.dumps({
                "version": 1,
                "programs": [{
                    "id": "maintenance",
                    "manifest": "root/Cargo.toml",
                    "source": "root/controller/main.rs",
                    "binary": "seeddeskctl-root",
                    "root": True,
                    "compiler_recipe": "root/scripts/maintenance_program.py",
                }],
            }) + "\n",
        )
        _write(root / "root/scripts/maintenance_program.py", "# recipe\n")
        _write(
            root / "root/Cargo.toml",
            '[package]\nname = "seeddesk-root-controller"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[[bin]]\nname = "seeddeskctl-root"\npath = "controller/main.rs"\n\n'
            '[dependencies]\nseeddesk-root-atomic-file = { path = "support/atomic-file" }\n',
        )
        _write(root / "root/Cargo.lock", "version = 4\n")
        _write(root / "root/rust-toolchain.toml", '[toolchain]\nchannel = "1.95.0"\n')
        _write(root / "root/controller/main.rs", "fn main() {}\n")
        _write(root / "root/config/locations.conf", "ROOT=/var/lib/seeddesk\n")
        _write(
            root / "root/support/atomic-file/Cargo.toml",
            '[package]\nname = "seeddesk-root-atomic-file"\nversion = "0.1.0"\n',
        )
        _write(root / "root/support/atomic-file/src/lib.rs", "pub fn write() {}\n")
        _write(root / "docs/note.md", "initial\n")
        _write(root / "scripts/third_party_notices.py", "# notices\n")
        _write(root / "scripts/native_programs.py", (ROOT / "scripts/native_programs.py").read_text(encoding="utf-8"))
        _write(
            root / "scripts/maintenance_controller.py",
            (ROOT / "scripts/maintenance_controller.py").read_text(encoding="utf-8"),
        )
        _write(root / "scripts/vm_maintenance.py", (ROOT / "scripts/vm_maintenance.py").read_text(encoding="utf-8"))
        _write(root / "scripts/atomic_file.py", (ROOT / "scripts/atomic_file.py").read_text(encoding="utf-8"))
        _write(root / "scripts/build_identity.py", (ROOT / "scripts/build_identity.py").read_text(encoding="utf-8"))
        _write(root / "scripts/component_store.py", (ROOT / "scripts/component_store.py").read_text(encoding="utf-8"))
        _write(root / "scripts/lock_context.py", (ROOT / "scripts/lock_context.py").read_text(encoding="utf-8"))
        _write(root / "scripts/root_work_status.py", "STATUS = 1\n")
        _write(root / "scripts/seeddesk_locations.py", "LOCATIONS = 1\n")
        _write(root / "scripts/cargo.sh", FAKE_CARGO_SCRIPT)
        (root / "scripts/cargo.sh").chmod(0o755)
        atomic_file.write_bytes(root / ".fake-bridge-template.bin", image_with_slots(1))
        _git(root, "add", ".")
        _git(root, "commit", "-q", "-m", "fixture")
        return root

    def _invocations(self, root: Path) -> list[dict]:
        path = root / ".fake-cargo-invocations.jsonl"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]

    def _clear_invocations(self, root: Path) -> None:
        (root / ".fake-cargo-invocations.jsonl").unlink(missing_ok=True)

    def _check_identity_stub(self, path: Path, expected: str) -> None:
        self.assertEqual(build_identity.read_build_id(path), expected)

    def test_clean_prepare_deposits_and_reuses_across_commits_with_zero_cargo(self) -> None:
        first = self._make_checkout("first")
        head_one = _git(first, "rev-parse", "HEAD")
        out_one = self.base / "job-out-1"
        out_one.mkdir()
        env_one = {
            component_store.STORE_ENVIRONMENT: str(self.store),
            runtime_components.OUTPUT_ENVIRONMENT: str(out_one),
        }

        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            prepared = vm_maintenance.prepare(first, environment=env_one, report=lambda _line: None)

        self.assertEqual(prepared.controller.outcome, "built")
        self.assertEqual(prepared.bridge.outcome, "built")
        self.assertFalse(runtime_components.reused(out_one), "a run that compiled must not record reuse")
        self.assertEqual(len(self._invocations(first)), 2)
        self.assertEqual(
            maintenance_controller.retained_controller(first, head_one),
            prepared.bridge.path,
            "account-install and setup must hit the retained bridge without compiling",
        )
        self.assertEqual(
            vm_maintenance.retained_controller(first, vm_maintenance.maintenance_program(first), head_one),
            prepared.controller.path,
        )

        # Wave-1 VM guest staging immediately reuses both retained outputs without running Cargo.
        self._clear_invocations(first)
        staged_dir = self.base / "staged-1"
        staged_dir.mkdir()
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            staged = maintenance_fixture.stage(first, staged_dir, lambda src, dst: os.link(src, dst))
        self.assertEqual(self._invocations(first), [])
        self.assertEqual(
            set(staged),
            {"maintenance-controller", "maintenance-account-bridge", "operational-scripts.tar.gz"},
        )
        self.assertEqual(build_identity.read_build_id(staged["maintenance-account-bridge"]), head_one)

        # A second clean checkout at another commit touching unrelated files restores both binaries
        # from SEEDDESK_COMPONENT_STORE, restamps the bridge to HEAD2, and records component-reuse.json.
        second = self.base / "second"
        shutil.copytree(first, second, ignore=shutil.ignore_patterns("target", ".artifacts", ".fake-cargo-invocations.jsonl"))
        _write(second / "docs/note.md", "second commit\n")
        _write(second / "crates/seeddesk-gpu/src/lib.rs", "pub fn gpu() -> u32 { 2 }\n")
        _git(second, "add", ".")
        _git(second, "commit", "-q", "-m", "unrelated and optional-only change")
        head_two = _git(second, "rev-parse", "HEAD")
        self.assertNotEqual(head_one, head_two)

        out_two = self.base / "job-out-2"
        out_two.mkdir()
        env_two = {
            component_store.STORE_ENVIRONMENT: str(self.store),
            runtime_components.OUTPUT_ENVIRONMENT: str(out_two),
        }
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            reused = vm_maintenance.prepare(second, environment=env_two, report=lambda _line: None)

        self.assertEqual(reused.controller.outcome, "reused")
        self.assertEqual(reused.bridge.outcome, "reused")
        self.assertEqual(self._invocations(second), [], "restored binaries must never invoke Cargo")
        self.assertTrue(runtime_components.reused(out_two), "full restoration must record component-reuse.json")
        self.assertEqual(build_identity.read_build_id(reused.bridge.path), head_two)
        self.assertEqual(maintenance_controller.retained_controller(second, head_two), reused.bridge.path)

    def test_independent_keys_recompile_only_the_changed_binary(self) -> None:
        checkout = self._make_checkout("independent")
        env = {component_store.STORE_ENVIRONMENT: str(self.store)}
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            initial = vm_maintenance.prepare(checkout, environment=env, report=lambda _line: None)

        # Changing src/ changes bridge_store_key only: controller restores from store.
        _write(checkout / "src/bin/seeddeskctl.rs", "fn main() { let _ = 2; }\n")
        _git(checkout, "add", ".")
        _git(checkout, "commit", "-q", "-m", "change bridge source")
        shutil.rmtree(checkout / "target")
        self._clear_invocations(checkout)
        out = self.base / "job-out-partial"
        out.mkdir()
        env_partial = {**env, runtime_components.OUTPUT_ENVIRONMENT: str(out)}
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            after_src = vm_maintenance.prepare(checkout, environment=env_partial, report=lambda _line: None)

        self.assertEqual(after_src.controller.store_key, initial.controller.store_key)
        self.assertNotEqual(after_src.bridge.store_key, initial.bridge.store_key)
        self.assertEqual(after_src.controller.outcome, "reused")
        self.assertEqual(after_src.bridge.outcome, "built")
        self.assertEqual([item["binary"] for item in self._invocations(checkout)], ["seeddeskctl"])
        self.assertFalse(runtime_components.reused(out), "partial rebuild must not claim full reuse")

        # Changing root/ changes controller_store_key only: bridge restores from store.
        _write(checkout / "root/controller/main.rs", "fn main() { let _ = 2; }\n")
        _git(checkout, "add", ".")
        _git(checkout, "commit", "-q", "-m", "change root controller source")
        shutil.rmtree(checkout / "target")
        self._clear_invocations(checkout)
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            after_root = vm_maintenance.prepare(checkout, environment=env, report=lambda _line: None)

        self.assertNotEqual(after_root.controller.store_key, after_src.controller.store_key)
        self.assertEqual(after_root.bridge.store_key, after_src.bridge.store_key)
        self.assertEqual(after_root.controller.outcome, "built")
        self.assertEqual(after_root.bridge.outcome, "reused")
        self.assertEqual([item["binary"] for item in self._invocations(checkout)], ["seeddeskctl-root"])

    def test_witness_mismatch_refuses_store_reuse_and_varying_env_refuses_deposit(self) -> None:
        checkout = self._make_checkout("witness")
        extra = checkout / "extra-witness-input.txt"
        _write(extra, "v1\n")
        _git(checkout, "add", ".")
        _git(checkout, "commit", "-q", "-m", "add extra witness input")
        env = {component_store.STORE_ENVIRONMENT: str(self.store)}

        with patch.dict(os.environ, {"FAKE_BRIDGE_EXTRA_DEP": str(extra)}), \
                patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            first = vm_maintenance.prepare(checkout, environment=env, report=lambda _line: None)
        self.assertEqual(first.bridge.outcome, "built")

        # Mutate the extra file outside bridge_store_key's walked dirs: store key stays equal,
        # but production_build_inputs.compare catches the changed dep-info file and forces rebuild.
        _write(extra, "v2\n")
        _git(checkout, "add", ".")
        _git(checkout, "commit", "-q", "-m", "mutate extra witness input")
        shutil.rmtree(checkout / "target")
        self._clear_invocations(checkout)
        with patch.dict(os.environ, {"FAKE_BRIDGE_EXTRA_DEP": str(extra)}), \
                patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            second = vm_maintenance.prepare(checkout, environment=env, report=lambda _line: None)
        self.assertEqual(second.bridge.store_key, first.bridge.store_key)
        self.assertEqual(second.bridge.outcome, "built")
        self.assertEqual([item["binary"] for item in self._invocations(checkout)], ["seeddeskctl"])

        # A disallowed varying environment variable (SEEDDESK_BUILD_ID on bridge or
        # SEEDDESK_APP_BUILD_ID on controller) prevents depositing into the store.
        fresh_store = self.base / "fresh-store"
        fresh_store.mkdir()
        shutil.rmtree(checkout / "target")
        with patch.dict(
            os.environ,
            {"FAKE_BRIDGE_EXTRA_ENV": "SEEDDESK_BUILD_ID=abc", "FAKE_CONTROLLER_EXTRA_ENV": "SEEDDESK_APP_BUILD_ID=abc"},
        ), patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            vm_maintenance.prepare(
                checkout,
                environment={component_store.STORE_ENVIRONMENT: str(fresh_store)},
                report=lambda _line: None,
            )
        self.assertFalse((fresh_store / component_store.ENTRIES).exists())

    def test_dirty_checkout_restores_from_read_only_store_without_writing_clean_receipt_or_depositing(self) -> None:
        clean = self._make_checkout("clean-source")
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            vm_maintenance.prepare(
                clean,
                environment={component_store.STORE_ENVIRONMENT: str(self.store)},
                report=lambda _line: None,
            )

        dirty = self.base / "dirty-checkout"
        shutil.copytree(clean, dirty, ignore=shutil.ignore_patterns("target", ".artifacts", ".fake-cargo-invocations.jsonl"))
        _write(dirty / "docs/note.md", "uncommitted change\n")
        head = _git(dirty, "rev-parse", "HEAD")

        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            prepared = vm_maintenance.prepare(
                dirty,
                environment={component_store.READ_ONLY_STORE_ENVIRONMENT: str(self.store)},
                report=lambda _line: None,
            )
        self.assertEqual(prepared.controller.outcome, "reused")
        self.assertEqual(prepared.bridge.outcome, "reused")
        self.assertEqual(self._invocations(dirty), [])
        self.assertEqual(build_identity.read_build_id(prepared.bridge.path), f"{head}-dirty")
        self.assertFalse((dirty / maintenance_controller.RETAINED_DIRECTORY / maintenance_controller.RETAINED_RECEIPT).exists())
        self.assertFalse((dirty / vm_maintenance.CONTROLLER_RETAINED_DIRECTORY / vm_maintenance.CONTROLLER_RECEIPT).exists())

        # Follow-up staging in the same dirty workspace reuses the dirty witness receipt without Cargo.
        staged_dir = self.base / "dirty-staged"
        staged_dir.mkdir()
        with patch.dict(os.environ, {}, clear=False), \
                patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            os.environ.pop(component_store.STORE_ENVIRONMENT, None)
            os.environ.pop(component_store.READ_ONLY_STORE_ENVIRONMENT, None)
            staged = maintenance_fixture.stage(dirty, staged_dir, lambda src, dst: os.link(src, dst))
        self.assertEqual(self._invocations(dirty), [])
        self.assertEqual(build_identity.read_build_id(staged["maintenance-account-bridge"]), f"{head}-dirty")

        # Editing bridge source in the dirty checkout invalidates the dirty receipt and recompiles bridge only.
        _write(dirty / "src/bin/seeddeskctl.rs", "fn main() { let _ = 99; }\n")
        staged_dir_2 = self.base / "dirty-staged-2"
        staged_dir_2.mkdir()
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            maintenance_fixture.stage(dirty, staged_dir_2, lambda src, dst: os.link(src, dst))
        self.assertEqual([item["binary"] for item in self._invocations(dirty)], ["seeddeskctl"])

        # A dirty checkout never deposits to a writable store.
        empty_store = self.base / "dirty-must-not-deposit"
        empty_store.mkdir()
        shutil.rmtree(dirty / "target")
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            vm_maintenance.prepare(
                dirty,
                environment={component_store.STORE_ENVIRONMENT: str(empty_store)},
                report=lambda _line: None,
            )
        self.assertFalse((empty_store / component_store.ENTRIES).exists())

    def test_corrupt_retained_controller_and_test_only_features_are_refused(self) -> None:
        checkout = self._make_checkout("verify")
        head = _git(checkout, "rev-parse", "HEAD")
        program = vm_maintenance.maintenance_program(checkout)
        with patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            prepared = vm_maintenance.prepare(checkout, environment={}, report=lambda _line: None)
        self.assertEqual(vm_maintenance.retained_controller(checkout, program, head), prepared.controller.path)

        receipt_path = checkout / vm_maintenance.CONTROLLER_RETAINED_DIRECTORY / vm_maintenance.CONTROLLER_RECEIPT
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
        receipt["sha256"] = "0" * 64
        atomic_file.write_text(receipt_path, json.dumps(receipt))
        self.assertIsNone(vm_maintenance.retained_controller(checkout, program, head))

        shutil.rmtree(checkout / "target")
        marker = runtime_components.TEST_ONLY_MARKER.decode("ascii") + "fault-injection;"
        with patch.dict(os.environ, {"FAKE_CONTROLLER_MARKER": marker}):
            with self.assertRaisesRegex(vm_maintenance.MaintenanceBuildError, "test-only features"):
                vm_maintenance.prepare(checkout, environment={}, report=lambda _line: None)

        shutil.rmtree(checkout / "target")
        with patch.dict(os.environ, {"FAKE_BRIDGE_MARKER": marker}), \
                patch.object(runtime_components, "require_identity", side_effect=self._check_identity_stub):
            with self.assertRaisesRegex(vm_maintenance.MaintenanceBuildError, "test-only features"):
                vm_maintenance.prepare(checkout, environment={}, report=lambda _line: None)

    def test_committed_job_definitions_wire_build_vm_maintenance_into_vm_runtime_only(self) -> None:
        definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        self.assertIn(vm_maintenance.JOB, definitions.by_id)
        job = definitions.by_id[vm_maintenance.JOB]
        self.assertEqual(job.kind, "build")
        self.assertTrue(job.skip_hashing)
        self.assertEqual(job.depends_on, ())
        self.assertNotIn(
            vm_maintenance.JOB,
            definitions.dependency_closure(runtime_components.RUNTIME_JOB),
            "build-runtime must never pull VM maintenance binaries into hand-over or landings",
        )
        self.assertIn(vm_maintenance.JOB, definitions.by_id[runtime_components.FAULT_RUNTIME_JOB].depends_on)
        for item in definitions.jobs:
            if item.kind == "vm":
                with self.subTest(job=item.id):
                    self.assertIn(vm_maintenance.JOB, definitions.dependency_closure(item.id))


if __name__ == "__main__":
    unittest.main()

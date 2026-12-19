"""Fixture checkouts follow new script modules and retain useful failures."""
from __future__ import annotations

import ast
import json
from dataclasses import replace
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import gate_script_fixture as fixture
import atomic_file


class GateScriptFixtureTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)
        self.source = self.base / "source"
        self.destination = self.base / "checkout"
        (self.source / "scripts").mkdir(parents=True)

    def write(self, name, text):
        path = self.source / name
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, text)
        return path

    def copy(self, *entries, **options):
        return fixture.copy_gate_scripts(self.destination, *entries,
                                         source_root=self.source, fixture="example fixture", **options)

    def test_transitive_lazy_package_imports_cycles_and_shell_targets(self):
        self.write("scripts/start.sh", '#!/bin/sh\npython3 "$ROOT/scripts/main.py"\n')
        self.write("scripts/main.py", 'from local import child\nimport shared\n'
                   'def lazy():\n    import later\n')
        self.write("scripts/local/__init__.py", 'import shared\n')
        self.write("scripts/local/child.py", 'from . import sibling\n')
        self.write("scripts/local/sibling.py", 'import shared\n')
        self.write("scripts/shared.py", 'import main\nimport os\n')
        self.write("scripts/later.py", 'import json\n')
        self.write("scripts/unrelated.py", 'raise AssertionError("never imported")\n')
        copied = self.copy("start.sh")
        self.assertEqual(set(copied), {"scripts/" + name for name in (
            "start.sh", "main.py", "shared.py", "later.py", "local/__init__.py",
            "local/child.py", "local/sibling.py")})

    def test_python_subprocess_targets_and_declared_data_travel_together(self):
        self.write("scripts/start.py", 'from pathlib import Path\n'
                   'command = Path("scripts") / "worker.py"\n')
        self.write("scripts/worker.py", '# fixture-dependency: src/table.conf\n'
                   '# fixture-dependency: payload\nimport reader\n')
        self.write("scripts/reader.py", '# fixture-dependency: src/table.conf\n')
        self.write("src/table.conf", "setting=value\n")
        self.write("payload/one", "one\n")
        self.write("payload/two", "two\n")
        self.assertIn("src/table.conf", self.copy("start.py"))
        self.assertEqual((self.destination / "src/table.conf").read_text(), "setting=value\n")
        self.assertEqual((self.destination / "payload/two").read_text(), "two\n")
        atomic_file.write_text(self.destination / "src/table.conf", "fixture-specific=value\n")
        self.assertEqual(self.copy("start.py"), ())
        self.assertEqual((self.destination / "src/table.conf").read_text(), "fixture-specific=value\n")

    def test_declared_python_payload_preserves_its_source_and_import_closure(self):
        self.write("scripts/start.py", '# fixture-dependency: scripts/payload.py\nimport payload\n')
        payload = self.write("scripts/payload.py", 'import payload_helper\n')
        self.write("scripts/payload_helper.py", 'answer = 42\n')
        self.copy("start.py")
        self.assertEqual((self.destination / "scripts/payload.py").read_bytes(), payload.read_bytes())
        self.assertTrue((self.destination / "scripts/payload_helper.py").exists())
        atomic_file.write_text(self.destination / "scripts/payload.py", "# fixture-specific payload\n")
        self.assertEqual(self.copy("start.py"), ())

    def test_host_package_payload_matches_the_source_checkout(self):
        from host_dependency_packages import claims
        from host_requirements import load
        from root_package_client import decode

        fixture.copy_gate_scripts(self.destination, "host_dependency_packages.py")
        requirements = load(fixture.ROOT, profile="ubuntu-24.04")
        # Package the two source trees independently and cross their process
        # interface, just as the account client in a real checkout does.
        shutil.copytree(fixture.ROOT / "root", self.destination / "root",
                        ignore=shutil.ignore_patterns("__pycache__", "target"))
        program = """
import json, sys
from pathlib import Path
checkout = Path(sys.argv[1])
sys.path.insert(0, str(checkout / 'scripts'))
from host_dependency_packages import claims
from host_requirements import load
from root_package_client import encode
print(json.dumps(encode(claims(load(checkout, profile='ubuntu-24.04'),
                             'development', root=checkout))))
"""
        answer = subprocess.run([sys.executable, "-I", "-B", "-c", program, str(self.destination)],
                                capture_output=True, text=True, check=False)
        self.assertEqual(answer.returncode, 0, answer.stderr)
        copied = decode(json.loads(answer.stdout))
        source = claims(requirements, "development", root=fixture.ROOT)
        # Assembly locates the native binary in the checkout being packaged;
        # every installed byte and package identity must still match.
        expected = tuple(replace(claim, native_root=self.destination)
                         if claim.native_root is not None else claim for claim in source)
        self.assertEqual(copied, expected)
        self.assertEqual(tuple(claim.version for claim in copied),
                         tuple(claim.version for claim in source))
        self.assertEqual(tuple(claim.control for claim in copied),
                         tuple(claim.control for claim in source))

    def test_stand_ins_stop_only_the_branch_the_fixture_replaces(self):
        self.write("scripts/start.py", "import recorder\nimport real\n")
        self.write("scripts/recorder.py", 'import expensive\n')
        self.write("scripts/expensive.py", '# fixture-dependency: missing.data\n')
        self.write("scripts/real.py", "import shared\n")
        self.write("scripts/shared.py", "")
        self.destination.mkdir()
        (self.destination / "scripts").mkdir()
        atomic_file.write_text(self.destination / "scripts/recorder.py", "# stand-in\n")
        self.copy("start.py", stand_ins=("recorder.py",))
        self.assertFalse((self.destination / "scripts/expensive.py").exists())
        self.assertTrue((self.destination / "scripts/shared.py").exists())
        self.assertEqual((self.destination / "scripts/recorder.py").read_text(), "# stand-in\n")

    def test_missing_inputs_name_the_fixture_and_dependency(self):
        self.write("scripts/start.py", '# fixture-dependency: src/absent.conf\n')
        with self.assertRaisesRegex(fixture.GateFixtureError, "example fixture.*src/absent.conf"):
            self.copy("start.py")
        self.assertFalse(self.destination.exists(), "resolve the closure before writing files")

    def test_import_failure_is_reported_from_isolated_python_with_its_fixture(self):
        path = self.write("scripts/start.py", '#!/usr/bin/env python3\n'
                          '"""Preserve the module docstring."""\n'
                          'from __future__ import annotations\n'
                          'import fixture_missing_module\n')
        path.chmod(0o755)
        self.copy("start.py")
        copied = self.destination / "scripts/start.py"
        result = subprocess.run([sys.executable, "-I", "-B", str(copied)],
                                capture_output=True, text=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Gate fixture example fixture: scripts/start.py cannot import module 'fixture_missing_module'", result.stderr)
        self.assertIn("ModuleNotFoundError", result.stderr)
        self.assertEqual(copied.stat().st_mode & 0o777, 0o755)
        self.assertEqual(ast.get_docstring(ast.parse(copied.read_text())),
                         "Preserve the module docstring.")

    def extended_source(self):
        shutil.copytree(fixture.ROOT / "scripts", self.source / "scripts", dirs_exist_ok=True,
                        ignore=shutil.ignore_patterns("__pycache__"))
        for directory in ("src", "config", "supply-chain"):
            shutil.copytree(fixture.ROOT / directory, self.source / directory)
        shutil.copy2(fixture.ROOT / "rust-toolchain.toml", self.source / "rust-toolchain.toml")
        # Style gallery declares shared contract data below crates/. Carry
        # its real dependency closure into this source before adding the new import.
        fixture.copy_gate_scripts(self.source, "style_gallery.py", source_root=fixture.ROOT)
        slots = self.source / "scripts/atomic_file.py"
        atomic_file.write_text(slots, slots.read_text() + "\nimport fixture_added_dependency\n")
        self.write("scripts/fixture_added_dependency.py", "# new local module\n")

    def test_actual_cargo_release_and_focused_vm_fixtures_carry_the_new_module(self):
        from test_dependency_security import write_attempt_project
        from test_feature_coverage import CargoCoverageBoundaryTests
        from test_focused_vm_revision import FocusedRevisionTests
        from test_mutator_lane import FocusedVmCommandTests, JobGateEntryTests
        from test_release_builds import ReleaseBuildChainTests
        from test_rust_formatting import _fleet_checkout

        self.extended_source()
        checkouts = []
        with mock.patch.object(fixture, "ROOT", self.source):
            checkout, _ = _fleet_checkout(self.base / "fleet")
            checkouts.append(checkout)
            checkout = self.base / "attempt"
            write_attempt_project(checkout)
            checkouts.append(checkout)
            for case_type in (CargoCoverageBoundaryTests, FocusedRevisionTests, ReleaseBuildChainTests):
                case = case_type()
                self.addCleanup(case.doCleanups)
                case.setUp()
                checkouts.append(case.root)
            focused = FocusedVmCommandTests()
            self.addCleanup(focused.doCleanups)
            checkouts.append(focused.focused_checkout()[0])
            gate = JobGateEntryTests()
            self.addCleanup(gate.doCleanups)
            checkouts.append(gate.gate().root)
        for checkout in checkouts:
            with self.subTest(checkout=checkout.name):
                if (checkout / "scripts/atomic_file.py").exists():
                    self.assertTrue((checkout / "scripts/fixture_added_dependency.py").exists())

    def test_every_converted_call_carries_a_new_atomic_file_import(self):
        # Also cover every declaration, including fixtures whose builders run
        # Cargo or package tools, without adding those workloads to this test.
        self.extended_source()
        calls = []
        paths = sorted(
            {
                path
                for pattern in ("test_*.py", "*_test_support.py")
                for path in (fixture.ROOT / "tests/vm").glob(pattern)
            }
        )
        for path in paths:
            for node in ast.walk(ast.parse(path.read_text())):
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "copy_gate_scripts":
                    entries = tuple(ast.literal_eval(arg) for arg in node.args[1:])
                    stand_ins = next((tuple(ast.literal_eval(element) for element in keyword.value.elts
                                             if isinstance(element, ast.Constant))
                                      for keyword in node.keywords if keyword.arg == "stand_ins"), ())
                    calls.append((f"{path.name}:{node.lineno}", entries, stand_ins))
        self.assertGreaterEqual(len(calls), 15)
        reached_slots = 0
        for index, (label, entries, stand_ins) in enumerate(calls):
            with self.subTest(fixture=label):
                checkout = self.base / f"fixture-{index}"
                copied = fixture.copy_gate_scripts(checkout, *entries, source_root=self.source,
                                                   stand_ins=stand_ins, fixture=label)
                if "scripts/atomic_file.py" in copied:
                    reached_slots += 1
                    self.assertIn("scripts/fixture_added_dependency.py", copied)
                    self.assertTrue((checkout / "scripts/fixture_added_dependency.py").exists())
        self.assertGreaterEqual(reached_slots, 8)

    def test_no_vm_test_keeps_the_old_gate_dependency_tuple(self):
        offenders = []
        required = {"gate_slots.py", "lock_context.py"}
        for path in (fixture.ROOT / "tests/vm").rglob("*.py"):
            for node in ast.walk(ast.parse(path.read_text())):
                if isinstance(node, (ast.Tuple, ast.List)):
                    literals = {element.value for element in node.elts
                                if isinstance(element, ast.Constant) and isinstance(element.value, str)}
                    if required <= literals:
                        offenders.append(f"{path.relative_to(fixture.ROOT)}:{node.lineno}")
        self.assertEqual(offenders, [], "use copy_gate_scripts with the fixture's entry points")

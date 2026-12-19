import json
import io
import hashlib
import os
import shlex
from pathlib import Path
import tempfile
import sys
import unittest
from unittest.mock import patch

import atomic_file
import native_programs
import dependency_security_attempt as attempts
import rust_formatting
import third_party_notices
import types
import test_job_coverage
import build_cache
import test_job_rust




class NativeProgramTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        directory = self.root / "host/fixture-native"
        directory.mkdir(parents=True)
        atomic_file.write_text(directory / "Cargo.toml", '[package]\nname="fixture-native"\nversion="0.1.0"\n[workspace]\n[[bin]]\nname="fixture-native"\npath="main.rs"\n')
        atomic_file.write_text(directory / "main.rs", "fn main() {}\n")
        scripts = self.root / "scripts"
        scripts.mkdir()
        atomic_file.write_text(scripts / "fixture-native.py", "# account compiler recipe\n")
        self.recipe = dict(id="fixture-native", manifest="host/fixture-native/Cargo.toml",
            source="host/fixture-native/main.rs", binary="fixture-native", root=True,
            compiler_recipe="scripts/fixture-native.py")
        self.publish()

    def publish(self, recipe=None):
        (self.root / "config").mkdir(exist_ok=True)
        atomic_file.write_text(self.root / "config/programs.json", json.dumps(dict(version=1,
            programs=[self.recipe if recipe is None else recipe])))

    def test_manifest_admission_is_derived_from_the_real_program_recipe(self):
        program, = native_programs.load(self.root)
        self.assertEqual(program.id, "fixture-native")
        manifest = self.root / program.manifest
        self.assertEqual(native_programs.for_manifest(self.root, manifest), program)
        self.assertIsNone(native_programs.for_manifest(self.root, self.root / "host/other/Cargo.toml"))
        # The trusted attempt reader loads the exact candidate module. Its
        # fixtures copy that reader, while only the declared manifest varies.
        scripts = self.root / "scripts"
        scripts.mkdir(exist_ok=True)
        reader = Path(native_programs.__file__)
        atomic_file.write_bytes(scripts / reader.name, reader.read_bytes())
        self.assertEqual(attempts._manifest_identity(self.root, manifest), ("native", program.id, manifest))
        identity, checked = attempts._manifest_for_request(self.root, "native", program.id)
        self.assertEqual(identity, ("native", program.id))
        self.assertEqual(checked, manifest)
        with self.assertRaises(attempts.AttemptError):
            attempts._manifest_for_request(self.root, "native", "undeclared")

    def test_paths_roles_unknown_fields_and_links_refuse(self):
        for fields in [dict(manifest="../escape/Cargo.toml"), dict(source="/outside.rs"),
                       dict(root=1), dict(id="../escape"), dict(binary="../shell"), dict(extra=True)]:
            with self.subTest(fields=fields):
                self.publish({**self.recipe, **fields})
                with self.assertRaises(ValueError):
                    native_programs.load(self.root)
        self.publish()
        directory = self.root / "host/fixture-native"
        original = directory / "main.rs"
        original.rename(directory / "actual.rs")
        original.symlink_to("actual.rs")
        with self.assertRaises(ValueError):
            native_programs.load(self.root)

    def test_formatting_includes_every_declared_standalone_program(self):
        with patch.object(rust_formatting, "application_units", return_value=()):
            units = rust_formatting.units_to_write(self.root, self.root / "target")
        native = [unit for unit in units if unit.manifest.parent == self.root / "host/fixture-native"]
        self.assertEqual(len(native), 1)
        self.assertEqual(native[0].packages, ("fixture-native",))
        self.assertEqual(native[0].target_directory, self.root / "target/native/fixture-native")

    def test_older_trees_have_no_native_manifests(self):
        (self.root / "config/programs.json").unlink()
        self.assertEqual(native_programs.load(self.root), ())

    def test_checked_jobs_have_separate_targets_from_each_other_and_production(self):
        targets = {}
        for operation in ("check", "clippy", "tests", "fixture"):
            with self.subTest(operation=operation), patch.object(native_programs.subprocess, "run") as run:
                run.return_value.returncode = 0
                self.assertEqual(native_programs.job(self.root, "fixture-native", operation), 0)
                command = run.call_args.args[0]
                target = Path(command[command.index("--target-dir") + 1])
                targets[operation] = target
                if operation != "fixture":
                    self.assertEqual(target.parent, self.root / "target/seeddesk-checked-tests")
                    self.assertEqual(build_cache.target_kind(self.root, target),
                                     target.relative_to(self.root).as_posix())
        self.assertEqual(targets["fixture"], self.root / "target/native/fixture-native")
        self.assertEqual(len(set(targets.values())), len(targets))

    def test_native_test_build_uses_its_declared_manifest_and_the_existing_runner(self):
        definitions = json.loads((Path(__file__).resolve().parents[2] / "TestJobDefinitions.json").read_text())
        command = next(job["command"] for job in definitions["jobs"] if job["id"] == "build-rust-root-controller")
        command = command.replace("--native maintenance", "--native fixture-native")
        request = test_job_rust.request_for_command(self.root, command)
        self.assertEqual(request.manifests, (self.root / self.recipe["manifest"],))
        self.assertEqual(request.document["manifest"], self.recipe["manifest"])
        self.assertEqual(request.target, self.root / "target/seeddesk-checked-tests/root-native-maintenance-tests")
        wrapper = test_job_rust.wrapper_for(self.root, request.target, request.manifests[0], None)
        with patch.object(test_job_rust, "supervise", return_value=types.SimpleNamespace(exit_code=0)) as run:
            test_job_rust.compile_tests(self.root, wrapper, request.target,
                                       shlex.split(request.document["invocations"][0]), {},
                                       workspace=request.manifests[0].parent)
        cargo = run.call_args.args[0]
        self.assertEqual(cargo.count("--release"), 1)
        self.assertIn("--workspace", cargo)
        self.assertIn("--all-targets", cargo)
        self.assertIn("--no-run", cargo)
        self.assertEqual(cargo[cargo.index("--manifest-path") + 1], str(request.manifests[0]))
        with self.assertRaises(test_job_rust.RustJobError):
            test_job_rust.request_for_command(self.root, command.replace("--native fixture-native", "--native undeclared"))
        with self.assertRaises(test_job_rust.RustJobError):
            test_job_rust.request_for_command(self.root, command + " --app fixture-app")

    def test_source_entry_and_cargo_target_must_agree(self):
        self.publish({**self.recipe, "binary": "undeclared-target"})
        with self.assertRaises(ValueError):
            native_programs.load(self.root)

    def test_standalone_program_owns_notices_and_joins_rust_coverage(self):
        self.assertIn("host/fixture-native", third_party_notices.scopes(self.root, repositories=False))
        self.assertEqual(third_party_notices.scope_directory(self.root, "host/fixture-native"), self.root / "host/fixture-native")
        # WorkingTree normally discovers Git files. This scratch tree exposes
        # exactly the fixture's declared manifests and source files.
        files = {path.relative_to(self.root).as_posix(): None for path in self.root.rglob("*") if path.is_file()}
        tree = types.SimpleNamespace(files=lambda: files, read_many=lambda names: {name: (self.root / name).read_bytes() for name in names})
        packages, errors = test_job_coverage.rust_packages(tree)
        self.assertEqual(errors, [])
        self.assertEqual([(package.name, package.manifest) for package in packages],
                         [("fixture-native", "host/fixture-native/Cargo.toml")])

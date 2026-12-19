"""Gate planning keeps checkout inputs separate from relocated machinery."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest

import atomic_file
import gate_machinery
from gate_script_fixture import copy_gate_scripts
from test_app_catalog import _AppCatalogFixture
from test_test_job_gate import Checkout, OUTER, job


class RelocatedMachineryTests(_AppCatalogFixture, unittest.TestCase):
    def test_planning_reads_the_explicit_checkout_from_external_scripts(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            checkout = Checkout(directory, [job("branch-check", "cat branch-source")],
                                {"branch-source": ["branch-check"]})
            app = self.make_app(checkout.root)
            atomic_file.write_text(app / "TestJobDefinitions.json", json.dumps({
                "jobs": [job("check-app-focus-timer", "cat apps/focus-timer/seeddesk-app.toml")],
                "groups": {}}))
            atomic_file.write_text(app / "tjm.json", json.dumps({
                path.name: {"jobs": ["check-app-focus-timer"]}
                for path in app.iterdir() if path.name != "TestJobDefinitions.json"}))
            definitions = checkout.root / "TestJobDefinitions.json"
            document = json.loads(definitions.read_text())
            document["app_job_slots"] = {"check-app-": "branch-check"}
            atomic_file.write_text(definitions, json.dumps(document))
            base = checkout.commit("base with app")
            manifest = app / "seeddesk-app.toml"
            atomic_file.write_text(manifest, manifest.read_text() + "# changed app source\n")
            checkout.change("branch-source")
            machinery = directory / "machinery"
            copy_gate_scripts(machinery, "test_job_gate.py", "test_job_apps.py")
            # Leave no definitions, mappings, apps or sources at the machinery
            # root. Its own configuration remains available as in production.
            environment = {name: value for name, value in os.environ.items() if name not in OUTER}
            environment.pop("SEEDDESK_APP_REPOSITORIES", None)
            environment["SEEDDESK_GATE_BASE_OID"] = base
            program = textwrap.dedent('''
                import json, os, subprocess, sys
                from pathlib import Path
                from unittest import mock
                machinery, root = map(Path, sys.argv[1:3])
                sys.path.insert(0, str(machinery / "scripts"))
                # Exactly the configuration a copy of the machinery carries.
                allowed = {machinery / relative for relative in json.loads(sys.argv[3])}
                reads = []
                def audit(event, args):
                    if event not in {"open", "os.listdir", "os.scandir"}:
                        return
                    if not isinstance(args[0], (str, bytes, os.PathLike)):
                        return
                    path = Path(os.fsdecode(args[0])).absolute()
                    if path.is_relative_to(machinery) and not path.is_relative_to(machinery / "scripts"):
                        assert path in allowed, (event, str(path))
                    if path.is_relative_to(root):
                        reads.append(str(path.relative_to(root)))
                sys.addaudithook(audit)
                original_run = subprocess.run
                def checked_run(command, *args, **kwargs):
                    # Git snapshots and the shell fingerprint helper also read
                    # checkout content; neither may discover it beside scripts.
                    if command[0] in {"git", "/usr/bin/git", "sh"}:
                        if "-C" in command:
                            assert Path(command[command.index("-C") + 1]) == root, command
                        else:
                            assert Path(kwargs["cwd"]) == root, command
                    return original_run(command, *args, **kwargs)
                subprocess.run = checked_run
                original_stat, original_lstat = Path.stat, Path.lstat
                def check_path(path):
                    path = path.absolute()
                    if path.is_relative_to(machinery) and not path.is_relative_to(machinery / "scripts"):
                        assert path in allowed or path in {machinery, machinery / "src", machinery / "config"}, str(path)
                def guarded_stat(path, *args, **kwargs):
                    check_path(path)
                    return original_stat(path, *args, **kwargs)
                def guarded_lstat(path, *args, **kwargs):
                    check_path(path)
                    return original_lstat(path, *args, **kwargs)
                Path.stat, Path.lstat = guarded_stat, guarded_lstat
                import test_job_gate as gate
                import test_job_apps as apps
                import app_catalog
                import atomic_file
                # SDScheduler selects and keys through the program the test's checkout built; checkout
                # discovery, Git reads, definitions, mappings and fingerprinting remain real.
                sys.path.append(sys.argv[4])
                from pool_host_stand_in import StandInSDScheduler
                with StandInSDScheduler().install():
                    plan = gate.plan_gate(root, full_repository=False, store=None, failed=())
                    diagnostic = gate.plan_gate(root, full_repository=True, store=None, failed=())
                assert [item.job.id for item in diagnostic.jobs] == ["branch-check", "check-app-focus-timer"]
                assert [item.job.id for item in plan.jobs] == ["branch-check", "check-app-focus-timer"]
                assert plan.jobs[0].job.command == "cat branch-source"
                assert plan.base == os.environ["SEEDDESK_GATE_BASE_OID"]
                assert plan.fingerprints[root]
                catalog = json.loads(app_catalog._catalog_document(app_catalog.load_catalog(root), None, root=root))
                assert catalog["applications"][0]["id"] == "focus-timer"
                atomic_file.write_text(root / "apps/focus-timer/TestJobDefinitions.json", json.dumps({
                    "standard_jobs": {"unit": ["--bin focus-timer"]}}))
                assert apps.main(["unit", "apps/focus-timer", "--root", str(root)]) == 0
                assert "TestJobDefinitions.json" in reads
                assert "apps/focus-timer/seeddesk-app.toml" in reads
                assert "apps/focus-timer/TestJobDefinitions.json" in reads
                print("explicit checkout planning passed")
            ''')
            result = subprocess.run([sys.executable, "-I", "-B", "-c", program,
                                     str(machinery), str(checkout.root),
                                     json.dumps(gate_machinery.CONFIGURATION), str(Path(__file__).resolve().parent)],
                                    cwd=directory,
                                    env=environment, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("explicit checkout planning passed", result.stdout)


def _git(root: Path, *arguments: str) -> str:
    return subprocess.run(["git", "-C", os.fspath(root), *arguments], check=True,
                          capture_output=True, text=True).stdout.strip()


class MachinerySelectionTests(unittest.TestCase):

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.root = self.directory / "checkout"
        (self.root / "scripts/helpers").mkdir(parents=True)
        _git(self.root, "init", "-q", "-b", "main")
        _git(self.root, "config", "user.email", "tests@example.invalid")
        _git(self.root, "config", "user.name", "Gate Machinery")
        real = Path(gate_machinery.__file__)
        atomic_file.write_text(self.root / "scripts/gate_machinery.py", real.read_text())
        atomic_file.write_text(self.root / "scripts/test_job_gate.py", 'print("canonical planner ran")\n')
        atomic_file.write_text(self.root / "scripts/helpers/runner.sh", "#!/bin/sh\nexit 0\n")
        (self.root / "scripts/helpers/runner.sh").chmod(0o755)
        for relative in gate_machinery.CONFIGURATION:
            (self.root / relative).parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(self.root / relative, f"machinery configuration {relative}\n")
        atomic_file.write_text(self.root / "branch.txt", "base\n")
        atomic_file.write_text(self.root / ".gitignore", "/target/\n__pycache__/\n")
        self.canonical = self.commit("canonical")
        self.copy = self.publish(self.directory / "commits" / self.canonical)
        _git(self.root, "checkout", "-q", "-b", "chat")
        atomic_file.write_text(self.root / "branch.txt", "the chat's own work\n")
        self.commit("chat work outside scripts")

    def commit(self, message: str) -> str:
        _git(self.root, "add", "-A")
        _git(self.root, "commit", "-q", "-m", message)
        return _git(self.root, "rev-parse", "HEAD")

    def publish(self, destination: Path) -> Path:
        """A read-only tracked tree, as canonical_source.rs publishes one."""
        shutil.copytree(self.root, destination, ignore=shutil.ignore_patterns(".git"))
        self.addCleanup(self.writable, destination)
        for path in destination.rglob("*"):
            if path.is_file():
                path.chmod(path.stat().st_mode & 0o555)
        for path in sorted((path for path in destination.rglob("*") if path.is_dir()), reverse=True):
            path.chmod(0o555)
        destination.chmod(0o555)
        return destination

    @staticmethod
    def writable(tree: Path) -> None:
        if tree.exists():
            tree.chmod(0o755)
            for path in tree.rglob("*"):
                if not path.is_symlink():
                    path.chmod(path.stat().st_mode | 0o700)

    def offer(self, copy: Path | None = None, commit: str | None = None) -> dict[str, str]:
        return {gate_machinery.MACHINERY_ENVIRONMENT: os.fspath(copy or self.copy),
                gate_machinery.MACHINERY_COMMIT_ENVIRONMENT: commit or self.canonical}

    def test_canonical_machinery_runs_from_its_own_copy_in_target(self):
        stale = self.root / gate_machinery.COPIES / ("0" * 40)
        stale.mkdir(parents=True)
        result = subprocess.run([sys.executable, "-I", "-B", gate_machinery.__file__, "select",
                                 "--root", os.fspath(self.root)],
                                env=dict(os.environ, **self.offer()), capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        destination = self.root / gate_machinery.COPIES / self.canonical
        self.assertEqual(Path(result.stdout.strip()), destination)
        self.assertEqual(result.stderr.strip(), (
            f"This gate runs canonical's gate machinery from {self.canonical[:10]}, copied to "
            f"target/gate-machinery/{self.canonical}: this branch changed nothing under scripts/ since "
            f"{self.canonical[:10]}, and both declare recipe interface {gate_machinery.RECIPE_INTERFACE}."))
        self.assertFalse(stale.exists())
        for relative in ("scripts/test_job_gate.py", "scripts/helpers/runner.sh", *gate_machinery.CONFIGURATION):
            self.assertEqual((destination / relative).read_bytes(), (self.copy / relative).read_bytes())
            # An ordinary tree the checkout can replace and remove, not the
            # read-only copy's modes.
            self.assertTrue((destination / relative).stat().st_mode & 0o200, relative)
        self.assertTrue(os.access(destination / "scripts/helpers/runner.sh", os.X_OK))
        self.assertFalse(os.access(destination / "scripts/test_job_gate.py", os.X_OK))
        self.assertNotIn("branch.txt", os.listdir(destination))
        self.assertEqual(_git(self.root, "status", "--porcelain"), "")
        # A complete copy of the same commit is kept, not copied again.
        marker = destination / "scripts/kept"
        atomic_file.write_text(marker, "the earlier copy\n")
        self.assertEqual(gate_machinery.select(self.root, self.offer()).root, destination)
        self.assertTrue(marker.exists())
        # The gate goes on from its copy after the bound copy is retired.
        self.writable(self.copy)
        shutil.rmtree(self.copy)
        planner = subprocess.run([sys.executable, "-I", "-B", destination / "scripts/test_job_gate.py"],
                                 capture_output=True, text=True, check=True)
        self.assertEqual(planner.stdout, "canonical planner ran\n")

    def test_the_branch_runs_its_own_machinery_whenever_canonicals_does_not_fit(self):
        mismatched = self.directory / "mismatched"
        shutil.copytree(self.copy, mismatched)
        self.writable(mismatched)
        source = (mismatched / "scripts/gate_machinery.py").read_text()
        # Read, never imported: an import that would fail changes nothing.
        atomic_file.write_text(mismatched / "scripts/gate_machinery.py", "import no_such_module\n" + source.replace(
            f"RECIPE_INTERFACE = {gate_machinery.RECIPE_INTERFACE}\n",
            f"RECIPE_INTERFACE = {gate_machinery.RECIPE_INTERFACE + 1}\n"))
        self.assertEqual(gate_machinery.declared_interface(mismatched / "scripts"),
                         gate_machinery.RECIPE_INTERFACE + 1)
        cases = [
            ({}, "no copy of canonical's machinery was offered to it"),
            ({gate_machinery.MACHINERY_ENVIRONMENT: os.fspath(self.copy)},
             "canonical's machinery was offered without a commit ('')"),
            (self.offer(self.directory / "retired"), f"canonical's copy at {self.directory / 'retired'} cannot be read"),
            (self.offer(commit="1" * 40), f"it shares no history with canonical's {'1' * 10}"),
            (self.offer(mismatched), f"canonical's {self.canonical[:10]} declares recipe interface "
                                     f"{gate_machinery.RECIPE_INTERFACE + 1}, and this branch {gate_machinery.RECIPE_INTERFACE}"),
        ]
        for environment, why in cases:
            with self.subTest(why=why):
                self.assertEqual(gate_machinery.select(self.root, environment), gate_machinery.Selection(
                    self.root, f"This gate runs this branch's own gate machinery: {why}."))
        atomic_file.write_text(self.root / "scripts/helpers/new.py", "untracked\n")
        self.assertEqual(gate_machinery.select(self.root, self.offer()).reason,
                         "This gate runs this branch's own gate machinery: "
                         "it holds files under scripts/ that Git does not track.")
        self.commit("the chat changes its machinery")
        self.assertEqual(gate_machinery.select(self.root, self.offer()).reason,
                         "This gate runs this branch's own gate machinery: "
                         f"it changed scripts/ since it last met canonical, at {self.canonical[:10]}.")
        self.assertFalse((self.root / gate_machinery.COPIES).exists())

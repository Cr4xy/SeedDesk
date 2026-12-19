"""Tests checked test-build reuse across checkouts of different path lengths using real
scripts/test_job_rust.py and Rust test runtime with only the host probe stubbed and a stand-in
scripts/cargo.sh emitting Cargo JSON, dep-info, build-script outputs, and executables.
"""
from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

from contextlib import ExitStack
import hashlib
import inspect
import itertools
import io
import mmap
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from process_scope import descendant_scope, subreaper  # noqa: E402
import atomic_file  # noqa: E402
import checked_test_reuse as reuse  # noqa: E402
import checked_test_store as store  # noqa: E402
import component_store  # noqa: E402
import build_inputs  # noqa: E402
import host_storage  # noqa: E402
import test_job_rust  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    clean_environ,
    git as _git,
    init_git_repo,
    temp_dir,
    write_file,
    write_files,
    write_job_definitions,
)

SCRIPTS = ROOT / "scripts"
HOST = {"host_packages": {"libdemo-dev": "1.0"}, "rustc": "rustc 1.0.0 (fixture)"}
#: What SDScheduler keyed the fixture's checked build with, as a gate's plan names it per job.
KEYED = {"build-rust-demo": HOST}

# The real runner with only the host probe stubbed: dpkg and rustup answer
# for the machine, not for this fixture.
RUNNER = """
import json, os, sys
sys.path.insert(0, os.environ["FIXTURE_SCRIPTS"])
import checked_test_reuse
checked_test_reuse.environment_document = lambda root, request: json.loads(os.environ["FIXTURE_HOST"])
if "FIXTURE_BEGAN" in os.environ:
    original_run = checked_test_reuse.Session.run
    checked_test_reuse.Session.run = lambda self, compile: original_run(
        self, compile, began=int(os.environ["FIXTURE_BEGAN"]))
if "FIXTURE_STORE_ERROR" in os.environ:
    import component_store
    def failed_collect(*args, **kwargs):
        raise component_store.StoreError("fixture retention failure")
    checked_test_reuse.store.collect = failed_collect
import test_job_rust
from process_scope import command_main
raise SystemExit(command_main(test_job_rust.main, sys.argv[1:]))
"""

TEST_EXECUTABLE = '''#!/usr/bin/python3
import pathlib, subprocess, sys
MANIFEST_DIR = "{manifest_dir}"
TOOL = "{tool}"
if "--list" in sys.argv:
    print("demo::reads_its_fixture: test")
    raise SystemExit(0)
fixture = pathlib.Path(MANIFEST_DIR, "fixture.txt").read_text()
tool = subprocess.run([TOOL], capture_output=True, text=True, check=True).stdout
# What it read, said in its output: the checkout is read-only to a test.
print("observed " + repr(fixture + tool))
print("demo::reads_its_fixture ... ok")
'''

FAKE_CARGO = '''#!/usr/bin/python3
import hashlib
import io
import mmap, json, os, sys, time
from pathlib import Path

root = Path(__file__).resolve().parents[1]
arguments = sys.argv[1:]
options = {}
while arguments and arguments[0] in ("--manifest-path", "--target-dir", "--relocatable-root",
                                     "--fault-executables"):
    if arguments[0] == "--fault-executables":
        options[arguments[0]] = True
        arguments = arguments[1:]
        continue
    options[arguments[0]] = arguments[1]
    arguments = arguments[2:]
# A build of fault executables links the package's binary and no test.
building = arguments[:1] == ["build"]
if building:
    assert arguments[:4] == ["build", "--release", "--locked", "--message-format=json-render-diagnostics"]
    selection = arguments[4:]
else:
    assert arguments[:5] == ["test", "--release", "--locked", "--no-run", "--message-format=json-render-diagnostics"]
    selection = arguments[5:]
with open(root / "compilations.log", "a") as log:  # atomic-write: exempt appended by every invocation
    log.write(json.dumps({"options": options, "selection": selection}) + "\\n")
(root / "compiling").touch()
while (root / "hold").exists():
    time.sleep(0.02)
if (root / "fail").exists():
    sys.exit(101)
relocatable = "--relocatable-root" in options
alias = options.get("--relocatable-root", str(root))
target = options["--target-dir"]
cargo_target = alias + target[len(str(root)):] if relocatable else target
real_release = Path(target) / "release"
if (root / "native-version").exists():
    fingerprint = real_release / ".fingerprint/native"
    if not fingerprint.exists():
        fingerprint.parent.mkdir(parents=True, exist_ok=True)
        fingerprint.touch()
        with open(root / "native-builds", "a") as log:  # atomic-write: exempt fixture build-script execution log
            log.write((root / "native-version").read_text() + "\\n")
release = cargo_target + "/release"
digest = hashlib.sha256(json.dumps(selection).encode()).hexdigest()[:16]
package = "path+file://" + alias + "/crates/demo#0.1.0"
manifest = alias + "/crates/demo/Cargo.toml"

def write(relative, text, mode=0o644):
    path = real_release / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)  # atomic-write: exempt a fixture's stand-in compiler output
    path.chmod(mode)

def emit(**record):
    print(json.dumps(record), flush=True)

def artifact(kinds, name, filenames, executable=None, test=False, package_id=package, manifest_path=manifest):
    emit(reason="compiler-artifact", package_id=package_id, manifest_path=manifest_path,
         target={"kind": kinds, "name": name}, profile={"test": test, "opt_level": "3"}, features=[],
         filenames=filenames, executable=executable, fresh=False)

script = "build/demo-" + digest
write(script + "/build-script-build", "#!/bin/sh\\n", 0o755)
write(script + "/build_script_build-" + digest + ".d",
      release + "/" + script + "/build_script_build-" + digest + ": crates/demo/build.rs\\n\\ncrates/demo/build.rs:\\n")
artifact(["custom-build"], "build-script-build", [release + "/" + script + "/build-script-build"])
run = "build/demo-run-" + digest
# The build script writes its output directory; Cargo then writes what it said.
write(run + "/out/generated.txt", "generated\\n")
time.sleep(0.01)
write(run + "/output", "" if (root / "no-rerun").exists() else "cargo:rerun-if-changed=protocol.xml\\n")
emit(reason="build-script-executed", package_id=package, linked_libs=[], linked_paths=[], cfgs=[], env=[],
     out_dir=release + "/" + run + "/out")
registry = "/proc/self/fd/9/registry/src/index/foo-1.0.0"
write("deps/libfoo-" + digest + ".rlib", "rlib")
write("deps/foo-" + digest + ".d", release + "/deps/libfoo-" + digest + ".rlib: " + registry + "/src/lib.rs\\n")
artifact(["lib"], "foo", [release + "/deps/libfoo-" + digest + ".rlib"],
         package_id="registry+https://example.invalid/index#foo@1.0.0", manifest_path=registry + "/Cargo.toml")
write("deps/libdemo-" + digest + ".rlib", "rlib")
write("deps/demo-" + digest + ".d", release + "/deps/libdemo-" + digest + ".rlib: crates/demo/src/lib.rs\\n")
artifact(["lib"], "demo", [release + "/deps/libdemo-" + digest + ".rlib"])
# Cargo links a binary below deps/, with its dep-info beside it, and uplifts
# a hard link of it to the profile directory, whose artifact names only the
# uplifted copy; a unit it finds fresh it leaves as it is.
unit = "deps/demo_tool-" + digest[:15] + "1"
uplifted = real_release / "demo-tool"
if not ((root / "fresh-tool").exists() and uplifted.exists()):
    write(unit, "#!/bin/sh\\necho tool\\n# from " + alias + "/crates/demo\\n", 0o755)
    write(unit + ".d", release + "/" + unit + ": crates/demo/src/main.rs\\n")
    uplifted.unlink(missing_ok=True)
    os.link(real_release / unit, uplifted)
artifact(["bin"], "demo-tool", [release + "/demo-tool"], executable=release + "/demo-tool")
if building:
    emit(reason="build-finished", success=True)
    sys.exit(0)
executable = "deps/demo-" + digest + "0"
text = TEST_EXECUTABLE.format(manifest_dir=alias + "/crates/demo", tool=release + "/demo-tool")
if (root / "embed-real").exists():
    text += "# compiled from " + str(root) + "/crates/demo\\n"
write(executable, text, 0o755)
environment = "# env-dep:CARGO_MANIFEST_DIR=" + alias + "/crates/demo\\n# env-dep:OUT_DIR=" + release + "/" + run + "/out\\n"
if (root / "varying").exists():
    environment += "# env-dep:SEEDDESK_BUILD_ID=fixture\\n"
write(executable + ".d", release + "/" + executable + ": crates/demo/src/lib.rs crates/demo/data.txt "
      + registry + "/src/lib.rs " + release + "/" + run + "/out/generated.txt\\n\\n" + environment)
artifact(["lib"], "demo", [release + "/" + executable], executable=release + "/" + executable, test=True)
emit(reason="build-finished", success=True)
'''


def git(root: Path, *arguments: str) -> str:
    return _git(root, *arguments)


class Checkout:

    def __init__(self, path: Path, fixture: str):
        cargo = FAKE_CARGO.replace("TEST_EXECUTABLE.format", "TEXT.format").replace(
            "from pathlib import Path\n", "from pathlib import Path\nTEXT = " + repr(TEST_EXECUTABLE) + "\n", 1)
        repo = FixtureRepo(
            path,
            user_name="Checked tests",
            files={
                "Cargo.toml": '[workspace]\nmembers = ["crates/demo"]\n',
                "Cargo.lock": "version = 4\n",
                "rust-toolchain.toml": (ROOT / "rust-toolchain.toml").read_text(),
                "crates/demo/Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\n',
                "crates/demo/src/lib.rs": "pub fn demo() {}\n",
                "crates/demo/src/main.rs": "fn main() {}\n",
                "crates/demo/build.rs": "fn main() {}\n",
                "crates/demo/data.txt": "data\n",
                "crates/demo/protocol.xml": "<protocol/>\n",
                "crates/demo/fixture.txt": fixture,
                ".gitignore": "/target/\n/compilations.log\n/compiling\n/hold\n/fail\n/embed-real\n/varying\n/no-rerun\n/fresh-tool\n",
            },
        )
        repo.write_script("scripts/cargo.sh", cargo)
        repo.commit("fixture", allow_empty=False)
        self.root = repo.root

    def compilations(self) -> int:
        log = self.root / "compilations.log"
        return len(log.read_text().splitlines()) if log.exists() else 0

    def record(self, name: str = "root-demo") -> dict:
        return test_job_rust.read_record(self.root, name)

    def touch(self, name: str) -> None:
        (self.root / name).touch()


class CheckedTestReuseTestCase(unittest.TestCase):
    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(subreaper())
        stack.enter_context(descendant_scope())
        self.directory = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.components = self.directory / "component-outputs"
        self.store = self.components / store.NAMESPACE
        self.a = Checkout(self.directory / "a", "fixture of a\n")
        self.b = Checkout(self.directory / "checkouts" / "a-longer-name" / "b", "fixture of b\n")
        self.outputs = self.directory / "outputs"
        self.outputs.mkdir()
        self.runs = 0

    def environment(self, **extra: str) -> dict[str, str]:
        return clean_environ(
            drop_prefixes=("SEEDDESK_",),
            extra={
                component_store.STORE_ENVIRONMENT: os.fspath(self.components),
                "FIXTURE_SCRIPTS": os.fspath(SCRIPTS),
                "FIXTURE_HOST": json.dumps(HOST),
                **extra,
            },
        )

    def command(self, checkout: Checkout, record: str, invocation: str) -> list[str]:
        return [sys.executable, "-B", "-c", RUNNER, "--root", os.fspath(checkout.root), "build",
                "--record", record, "--target-name", record, f"--invocation={invocation}"]

    def build(self, checkout: Checkout, *, record: str = "root-demo", invocation: str = "-p demo",
              **extra: str) -> tuple[subprocess.CompletedProcess, dict | None]:
        self.runs += 1
        output = self.outputs / str(self.runs)
        output.mkdir()
        completed = subprocess.run(
            self.command(checkout, record, invocation), capture_output=True, text=True, timeout=120,
            env=self.environment(**{reuse.OUTPUT_ENVIRONMENT: os.fspath(output), **extra}))
        return completed, reuse.read_report(output)

    def run_tests(self, checkout: Checkout, record: str = "root-demo") -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-B", os.fspath(SCRIPTS / "test_job_rust.py"), "--root", os.fspath(checkout.root),
             "run", "--record", record, "--package", "demo", "--target", "lib:demo"],
            capture_output=True, text=True, timeout=120,
            env={key: value for key, value in os.environ.items() if not key.startswith("SEEDDESK_")})

    def entries(self) -> list[str]:
        try:
            return sorted(os.listdir(self.store / store.ENTRIES))
        except FileNotFoundError:
            return []

    def build_ok(self, checkout: Checkout, *, record: str = "root-demo", invocation: str = "-p demo",
                 **extra: str) -> tuple[subprocess.CompletedProcess, dict | None]:
        completed, report = self.build(checkout, record=record, invocation=invocation, **extra)
        self.assertBuilt(completed)
        return completed, report

    def assertBuilt(self, completed: subprocess.CompletedProcess, status: int = 0) -> None:
        self.assertEqual(completed.returncode, status, completed.stdout + completed.stderr)


class GivenEnvironmentTests(unittest.TestCase):
    def test_a_read_only_run_takes_its_builds_environment_from_its_submitter(self) -> None:
        # An ad-hoc recording is no job of SDScheduler's own: its submitter
        # read each build's environment and names it, by job, to the run.
        job = SimpleNamespace(id="build-demo")
        given = {reuse.GIVEN_ENVIRONMENTS: json.dumps({"build-demo": {"compiler": "pinned"}, "other": {}})}
        with mock.patch("test_job_model.parse_tree_definitions", return_value=(SimpleNamespace(jobs=[job]), [])), \
                mock.patch.object(reuse, "job_for_request", return_value=job):
            self.assertEqual(reuse.given_environment(ROOT, None, given), {"compiler": "pinned"})
            for environment in ({}, {reuse.GIVEN_ENVIRONMENTS: json.dumps({"other": {}})},
                                {reuse.GIVEN_ENVIRONMENTS: "["}):
                with self.subTest(environment=environment), self.assertRaises(reuse.Ineligible):
                    reuse.given_environment(ROOT, None, environment)


class AcrossCheckoutsTests(CheckedTestReuseTestCase):
    def test_a_run_shown_the_store_read_only_restores_and_keeps_nothing(self) -> None:
        # SDScheduler shows the store read-only to an ad-hoc command (a footage
        # recording) and to a build of uncommitted changes: it may take an exact
        # entry but never plant one, take a producer lease or write an event.
        read_only = {component_store.STORE_ENVIRONMENT: "",
                     component_store.READ_ONLY_STORE_ENVIRONMENT: os.fspath(self.components)}
        missed, report = self.build(self.b, **read_only, **{reuse.ADMISSION_ENVIRONMENT: reuse.RESTORE_ADMISSION})
        self.assertBuilt(missed, reuse.RESTORE_MISSED_STATUS)
        self.assertEqual(self.b.compilations(), 0)

        self.build_ok(self.a)
        kept = self.entries()
        self.assertEqual(len(kept), 1)
        writable = []
        for directory, _names, _files in os.walk(self.components):
            mode = os.stat(directory).st_mode
            os.chmod(directory, mode & ~0o222)
            writable.append((directory, mode))
        try:
            restored, report = self.build_ok(self.b, **read_only,
                                             **{reuse.ADMISSION_ENVIRONMENT: reuse.RESTORE_ADMISSION})
        finally:
            for directory, mode in reversed(writable):
                os.chmod(directory, mode)
        self.assertEqual(report["outcome"], "restored", restored.stdout + restored.stderr)
        self.assertEqual(self.b.compilations(), 0)

        atomic_file.write_text(self.b.root / "crates/demo/data.txt", "changed\n")
        compiled, report = self.build_ok(self.b, **read_only)
        self.assertEqual(report["outcome"], "compiled")
        self.assertIn("may only read the store", compiled.stdout)
        self.assertEqual(self.entries(), kept, "a read-only run keeps nothing")

    def test_a_build_one_checkout_compiled_is_restored_in_another_and_names_that_checkout(self) -> None:
        produced, report = self.build_ok(self.a)
        self.assertEqual((report["outcome"], report["admission"]), ("compiled", "compile"), produced.stdout)
        self.assertIn("Kept these test executables for other checkouts", produced.stdout)
        self.assertEqual(len(self.entries()), 1)
        self.assertEqual(self.a.compilations(), 1)

        restored, report = self.build_ok(self.b)
        self.assertEqual(report["outcome"], "restored", restored.stdout)
        self.assertEqual(self.b.compilations(), 0, "the receiving checkout compiled nothing")
        self.assertIn("Restored the", restored.stdout)
        self.assertGreater(report["restored_files"], 0)
        self.assertIn("restore", report["seconds"])

        record = self.b.record()
        executable = Path(record["executables"][0]["executable"])
        self.assertTrue(executable.is_relative_to(self.b.root), record)
        self.assertEqual(record["target_directory"],
                         os.fspath(test_job_rust.target_directory(self.b.root, None, "root-demo")))
        self.assertEqual(Path(record["executables"][0]["manifest_path"]), self.b.root / "crates/demo/Cargo.toml")
        image = executable.read_bytes()
        self.assertNotIn(os.fsencode(self.a.root), image, "nothing names the producing checkout")
        self.assertNotIn(reuse.PLACEHOLDER, image)
        self.assertIn(reuse.relocation_for(self.b.root).localized + b"/crates/demo", image)
        self.assertTrue((self.b.root / "target/seeddesk-checked-tests/root-demo/release/demo-tool").is_file(),
                        "the executable the test runs beside it was restored where it names it")
        out = list((self.b.root / "target/seeddesk-checked-tests/root-demo/release/build").glob("demo-run-*/out"))
        self.assertEqual(len(out), 1)
        self.assertEqual((out[0] / "generated.txt").read_text(), "generated\n")

        tested = self.run_tests(self.b)
        self.assertEqual(tested.returncode, 0, tested.stdout + tested.stderr)
        self.assertIn("observed " + repr("fixture of b\ntool\n"), tested.stdout,
                      "the restored test read the receiving checkout's fixture and ran its own executable")
        self.assertNotIn("fixture of a", tested.stdout, "and nothing of the producer's")

    def kept(self, components: Path) -> tuple[str, list[str]]:
        entries = components / store.NAMESPACE / store.ENTRIES
        (name,) = os.listdir(entries)
        return name, sorted(item["path"] for item in json.loads((entries / name / "entry.json").read_text())["outputs"])

    def test_two_builds_of_the_same_inputs_keep_the_same_build_script_files(self) -> None:
        """Cargo never empties OUT_DIR and build scripts (e.g. root's third-party-inputs.txt) leave
        unchanged files untouched, so mtime-based collection picked up stale leftovers and diverged
        across machines; entries now keep only OUT_DIR files listed in compilation dep-info.
        """
        produced, _report = self.build(self.a, **{component_store.STORE_ENVIRONMENT: os.fspath(self.directory / "first")})
        self.assertBuilt(produced)
        (out,) = (self.a.root / "target/seeddesk-checked-tests/root-demo/release/build").glob("demo-run-*/out")
        recorded = (out.parent / "output").stat().st_mtime_ns
        leftover = out / "left-by-an-earlier-run.txt"
        atomic_file.write_text(leftover, "written for other inputs\n")
        os.utime(leftover, ns=(recorded - 1, recorded - 1))  # Older than the record, as an earlier run's file is.
        kept = {}
        for checkout in (self.a, self.b):
            components = self.directory / f"store-{checkout.root.name}"
            built, report = self.build(checkout, **{component_store.STORE_ENVIRONMENT: os.fspath(components)})
            self.assertBuilt(built)
            self.assertEqual(report["outcome"], "compiled", built.stdout)
            kept[checkout.root.name] = self.kept(components)
        self.assertEqual(kept["a"][0], kept["b"][0], "the same inputs name one entry")
        self.assertEqual(kept["a"][1], kept["b"][1], "and that entry keeps the same files")
        self.assertEqual([Path(path).name for path in kept["a"][1] if "/out/" in path], ["generated.txt"],
                         "what the compilation read from the build script's output, and nothing else of it")

    def test_the_producing_checkout_runs_its_own_build_by_its_own_name(self) -> None:
        produced, _report = self.build(self.a)
        self.assertBuilt(produced)
        options = json.loads((self.a.root / "compilations.log").read_text().splitlines()[0])["options"]
        alias = options["--relocatable-root"]
        self.assertEqual(len(os.fsencode(alias)), reuse.RELOCATION_LENGTH)
        self.assertTrue(Path(alias).is_symlink())
        self.assertEqual(os.path.realpath(alias), os.fspath(self.a.root))
        image = Path(self.a.record()["executables"][0]["executable"]).read_bytes()
        self.assertNotIn(os.fsencode(alias), image, "no executable keeps the link's name")
        tested = self.run_tests(self.a)
        self.assertEqual(tested.returncode, 0, tested.stdout + tested.stderr)
        self.assertIn("observed " + repr("fixture of a\ntool\n"), tested.stdout)

    def test_an_uplifted_executable_is_compared_by_the_sources_of_its_unit(self) -> None:
        produced, report = self.build(self.a)
        self.assertBuilt(produced)
        self.assertIn("kept", report["kept"])
        record = json.loads((self.store / store.ENTRIES / self.entries()[0] / store.RECORD).read_text())
        self.assertIn(["file", "crates/demo/src/main.rs", reuse.file_digest(self.a.root / "crates/demo/src/main.rs")],
                      record["inputs"], "the uplifted executable's unit's dep-info was read")
        tool = self.a.root / "target/seeddesk-checked-tests/root-demo/release/demo-tool"
        self.assertIn(reuse.relocation_for(self.a.root).localized, tool.read_bytes())
        # Cargo finds the unit fresh and leaves the uplifted copy this runner
        # rewrote: no longer a hard link, still recognized as that unit.
        self.a.touch("fresh-tool")
        atomic_file.write_text(self.a.root / "crates/demo/src/lib.rs", "pub fn changed() {}\n")
        changed, report = self.build(self.a)
        self.assertBuilt(changed)
        self.assertEqual(report["outcome"], "compiled")
        self.assertIn("kept", report["kept"], report)
        self.assertEqual(len(self.entries()), 2)

    def test_a_build_of_fault_executables_keeps_and_restores_the_binary_it_linked(self) -> None:
        """--fault-executables --build-invocation compiles with cargo build under the checked
        policy: records no test executable, and relocates the linked binary to another checkout like
        an uplifted one.
        """

        def build(checkout: Checkout) -> tuple[subprocess.CompletedProcess, dict | None]:
            self.runs += 1
            output = self.outputs / str(self.runs)
            output.mkdir()
            completed = subprocess.run(
                [sys.executable, "-B", "-c", RUNNER, "--root", os.fspath(checkout.root), "build",
                 "--record", "demo-fault", "--target-name", "root-demo-fault", "--fault-executables",
                 "--build-invocation=-p demo --bin demo-tool"],
                capture_output=True, text=True, timeout=120,
                env=self.environment(**{reuse.OUTPUT_ENVIRONMENT: os.fspath(output)}))
            return completed, reuse.read_report(output)

        produced, report = build(self.a)
        self.assertBuilt(produced)
        self.assertEqual(report["outcome"], "compiled", produced.stdout)
        self.assertEqual(len(self.entries()), 1)
        compiled = [json.loads(line) for line in (self.a.root / "compilations.log").read_text().splitlines()]
        self.assertEqual([entry["options"].get("--fault-executables") for entry in compiled], [True])
        self.assertEqual(compiled[0]["selection"], ["-p", "demo", "--bin", "demo-tool"])
        record = self.a.record("demo-fault")
        self.assertEqual((record["executables"], record["builds"]), ([], ["-p demo --bin demo-tool"]))
        tool = Path(record["target_directory"]) / "release/demo-tool"
        self.assertIn(os.fspath(self.a.root), tool.read_text())

        restored, report = build(self.b)
        self.assertBuilt(restored)
        self.assertEqual(report["outcome"], "restored")
        self.assertEqual(self.b.compilations(), 0)
        tool = Path(self.b.record("demo-fault")["target_directory"]) / "release/demo-tool"
        self.assertIn(os.fspath(self.b.root), tool.read_text())
        self.assertNotIn(os.fspath(self.a.root), tool.read_text())

        # The test build of the same target shares no entry with it.
        self.assertBuilt(self.build(self.b, record="root-demo-fault")[0])
        self.assertEqual(self.b.compilations(), 1)

    def test_a_build_invocation_compiles_fault_executables_only(self) -> None:
        refused = subprocess.run(
            [sys.executable, "-B", "-c", RUNNER, "--root", os.fspath(self.a.root), "build",
             "--record", "demo-fault", "--target-name", "root-demo-fault", "--build-invocation=-p demo"],
            capture_output=True, text=True, timeout=120, env=self.environment())
        self.assertEqual(refused.returncode, 2, refused.stderr)
        self.assertIn("a --build-invocation compiles fault executables, so it needs --fault-executables",
                      refused.stderr)
        self.assertEqual(self.a.compilations(), 0)

    def test_a_restored_entry_is_taken_again_and_kept_once(self) -> None:
        self.assertBuilt(self.build(self.a)[0])
        self.assertBuilt(self.build(self.b)[0])
        again, report = self.build(self.a)
        self.assertBuilt(again)
        self.assertEqual(report["outcome"], "restored", "a checkout may take back what it kept")
        self.assertEqual(self.a.compilations(), 1)
        self.assertEqual(len(self.entries()), 1)
        events = store.read_events(self.store)
        self.assertEqual([event["outcome"] for event in events], ["compiled", "restored", "restored"])
        self.assertTrue(all(event["label"] == "root-demo" and isinstance(event["seconds"], float)
                            for event in events), events)
        summary = store.summarize(events)
        self.assertEqual(len(summary), 1)
        self.assertIn("restored 2x", summary[0])
        self.assertIn("compiled 1x", summary[0])


class InvalidationTests(CheckedTestReuseTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.assertBuilt(self.build(self.a)[0])

    def assertCompiles(self, checkout: Checkout | None = None, **build: str) -> dict:
        checkout = checkout or self.b
        before = checkout.compilations()
        completed, report = self.build(checkout, **build)
        self.assertBuilt(completed)
        self.assertEqual(report["outcome"], "compiled", completed.stdout)
        self.assertEqual(checkout.compilations(), before + 1)
        return report

    def test_a_changed_source_the_compiler_read_compiles(self) -> None:
        atomic_file.write_text(self.b.root / "crates/demo/src/lib.rs", "pub fn changed() {}\n")
        report = self.assertCompiles()
        self.assertIn("crates/demo/src/lib.rs differs", report["reason"])
        self.assertEqual(len(self.entries()), 2, "the new inputs are kept beside the old")

    def test_a_changed_file_an_include_or_a_build_script_reads_compiles(self) -> None:
        for name in ("crates/demo/data.txt", "crates/demo/protocol.xml", "crates/demo/Cargo.toml", "Cargo.lock"):
            with self.subTest(name=name):
                try:
                    with (self.b.root / name).open("a") as stream:  # atomic-write: exempt a fixture source edited in place
                        stream.write("# changed\n")
                    report = self.assertCompiles()
                    self.assertIn(f"{name} differs", report["reason"])
                finally:
                    git(self.b.root, "checkout", "--", name)

    def test_a_file_only_tests_read_at_run_time_is_no_input(self) -> None:
        atomic_file.write_text(self.b.root / "crates/demo/fixture.txt", "another fixture\n")
        self.assertEqual(self.build(self.b)[1]["outcome"], "restored")

    def test_another_selection_target_or_host_never_shares_an_entry(self) -> None:
        self.assertCompiles(invocation="-p demo --all-features")
        self.assertCompiles(invocation="-p demo --no-default-features")
        self.assertCompiles(record="root-demo-other")
        host = {**HOST, "rustc": "rustc 2.0.0 (another compiler)"}
        self.assertCompiles(FIXTURE_HOST=json.dumps(host))
        packages = {**HOST, "host_packages": {"libdemo-dev": "2.0"}}
        self.assertCompiles(FIXTURE_HOST=json.dumps(packages))
        atomic_file.write_text(self.b.root / "rust-toolchain.toml", '[toolchain]\nchannel = "1.0.0"\n')
        self.assertCompiles()

    def test_recipes_tell_apart_the_shared_graphs_of_different_app_sets(self) -> None:
        def request(apps: list[str]) -> reuse.Request:
            target = self.a.root / "target/seeddesk-checked-tests/shared-demo"
            return reuse.Request("shared-demo", target, tuple(self.a.root / "apps" / app / "Cargo.toml"
                                                              for app in apps),
                                 {"kind": "shared", "record": "shared-demo", "package": "demo",
                                  "target": "target/seeddesk-checked-tests/shared-demo",
                                  "apps": [[app, f"apps/{app}/Cargo.toml"] for app in apps]})
        one = reuse.recipe(self.a.root, request(["calculator"]), HOST)[0]
        two = reuse.recipe(self.a.root, request(["calculator", "notepad"]), HOST)[0]
        self.assertNotEqual(one, two)
        self.assertEqual(one, reuse.recipe(self.b.root, request(["calculator"]), HOST)[0],
                         "the same selection in another checkout is the same recipe")


class PackageWideBuildScriptTests(CheckedTestReuseTestCase):
    def test_a_build_script_that_declares_nothing_watches_its_whole_package(self) -> None:
        # A package Cargo watches whole is read whole: its fixture too.
        atomic_file.write_text(self.b.root / "crates/demo/fixture.txt", "fixture of a\n")
        git(self.b.root, "commit", "-q", "-am", "the same fixture")
        for checkout in (self.a, self.b):
            checkout.touch("no-rerun")
        self.assertBuilt(self.build(self.a)[0])
        self.assertEqual(self.build(self.b)[1]["outcome"], "restored")
        atomic_file.write_text(self.b.root / "crates/demo/notes.txt", "a new file in the package\n")
        completed, report = self.build(self.b)
        self.assertBuilt(completed)
        self.assertEqual(report["outcome"], "compiled")
        self.assertIn("crates/demo differs", report["reason"])


class RefusalTests(CheckedTestReuseTestCase):
    def test_outputs_that_name_the_compiling_checkout_are_not_kept(self) -> None:
        self.a.touch("embed-real")
        completed, report = self.build(self.a)
        self.assertBuilt(completed)
        self.assertIn("names this checkout's own directory", report["kept"])
        self.assertEqual(self.entries(), [])
        self.assertEqual(os.listdir(self.store / store.INCOMING), [], "the publication left nothing behind")

    def test_an_output_naming_the_checkout_as_the_kernel_resolves_it_is_not_kept(self) -> None:
        # rustc records the kernel-resolved directory it compiles in regardless of symlink name;
        # merge manager names its worktree via a symlink, so kept fault executables leaked that
        # worktree's resolved name in their line tables.
        resolved = self.directory / "moved" / "integration"
        resolved.mkdir(parents=True)
        named = self.directory / "integration"
        named.symlink_to(resolved)
        relocation = reuse.relocation_for(named)
        assert relocation is not None
        with self.assertRaises(reuse.Ineligible):
            relocation.neutral(b"comp_dir\0" + os.fsencode(resolved) + b"\0", "app")
        self.assertEqual(relocation.neutral(relocation.localized + b"/app/src/main.rs\0", "app"),
                         reuse.PLACEHOLDER + b"/app/src/main.rs\0")

    def test_a_compilation_depending_on_a_value_that_differs_per_run_is_not_kept(self) -> None:
        self.a.touch("varying")
        completed, report = self.build(self.a)
        self.assertBuilt(completed)
        self.assertIn("SEEDDESK_BUILD_ID", report["kept"])
        self.assertEqual(self.entries(), [])

    def test_a_failed_compilation_keeps_nothing_and_fails(self) -> None:
        self.a.touch("fail")
        completed, report = self.build(self.a)
        self.assertBuilt(completed, 101)
        self.assertEqual(report["outcome"], "compiled")
        self.assertEqual(self.entries(), [])

    def test_a_run_admitted_only_to_restore_never_compiles(self) -> None:
        completed, report = self.build(self.a, **{reuse.ADMISSION_ENVIRONMENT: reuse.RESTORE_ADMISSION})
        self.assertBuilt(completed, reuse.RESTORE_MISSED_STATUS)
        self.assertEqual((report["outcome"], report["admission"]), ("restore-missed", "restore"))
        self.assertEqual(self.a.compilations(), 0)
        self.assertTrue(reuse.restore_missed(report, completed.returncode))
        with self.assertRaises(test_job_rust.RustJobError):
            self.a.record()

    def test_reuse_turned_off_compiles_by_the_checkouts_own_name_and_keeps_nothing(self) -> None:
        completed, report = self.build(self.a, **{reuse.REUSE_SWITCH_ENVIRONMENT: "off"})
        self.assertBuilt(completed)
        options = json.loads((self.a.root / "compilations.log").read_text().splitlines()[0])["options"]
        self.assertNotIn("--relocatable-root", options)
        self.assertEqual(self.entries(), [])

    def test_a_target_compiled_under_another_name_is_compiled_again_once(self) -> None:
        relocation = reuse.relocation_for(self.a.root)
        target = self.a.root / "target/seeddesk-checked-tests/root-demo"
        fingerprints = target / "release/.fingerprint"
        fingerprints.mkdir(parents=True)
        reuse.prepare_target(relocation, target)
        self.assertFalse(fingerprints.exists(), "units compiled under the checkout's own name are compiled again")
        fingerprints.mkdir()
        reuse.prepare_target(relocation, target)
        self.assertTrue(fingerprints.exists(), "and only once, failed compilation or not")
        reuse.forget_target(target)
        reuse.prepare_target(relocation, target)
        self.assertFalse(fingerprints.exists(), "a compilation under the checkout's own name in between resets it")

    def test_a_checkout_whose_name_is_too_long_compiles_and_keeps_nothing(self) -> None:
        self.assertIsNone(reuse.relocation_for(Path("/" + "x" * reuse.RELOCATION_LENGTH)))
        self.assertIsNone(reuse.relocation_for(Path("/with@sign")))
        relocation = reuse.relocation_for(self.a.root)
        self.assertEqual(len(os.fsencode(relocation.alias)), reuse.RELOCATION_LENGTH)
        self.assertEqual(len(relocation.localized), reuse.RELOCATION_LENGTH)


class WrapperTests(CheckedTestReuseTestCase):
    """`scripts/cargo.sh` hands Cargo a relocatable root only when it is this
    checkout's own link and the command a checked test compilation."""

    def setUp(self) -> None:
        super().setUp()
        self.checkout = self.directory / "wrapper"
        (self.checkout / "scripts").mkdir(parents=True)
        copy_gate_scripts(self.checkout, "cargo.sh")
        write_file(self.checkout / "Cargo.toml", "[workspace]\n")
        init_git_repo(self.checkout, user_name=None, user_email=None)
        self.relocation = reuse.relocation_for(self.checkout)

    def wrapper(self, link: Path, *command: str, target: Path | None = None) -> subprocess.CompletedProcess:
        target = target or self.checkout / "target/seeddesk-checked-tests/root-demo"
        environment = {key: value for key, value in os.environ.items() if not key.startswith("SEEDDESK_")}
        return fixture_run([os.fspath(self.checkout / "scripts/cargo.sh"), "--target-dir", os.fspath(target),
                               "--relocatable-root", os.fspath(link), *command],
                              capture_output=True, text=True, timeout=60, env=environment)

    def test_only_this_checkouts_own_link_is_taken(self) -> None:
        elsewhere = self.directory / "elsewhere"
        elsewhere.symlink_to(self.checkout)
        refused = self.wrapper(elsewhere, "test", "--no-run")
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("is not this checkout's checked-test link", refused.stderr)
        self.relocation.alias.parent.mkdir(parents=True)
        self.relocation.alias.symlink_to(self.directory)
        refused = self.wrapper(self.relocation.alias, "test", "--no-run")
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("must be a link naming this checkout", refused.stderr)

    def test_a_relocatable_root_belongs_to_a_test_compilation_below_the_checkout(self) -> None:
        self.relocation.ensure()
        for command in (("build",), ("clippy",), ("check",)):
            with self.subTest(command=command):
                refused = self.wrapper(self.relocation.alias, *command)
                self.assertEqual(refused.returncode, 1, refused.stderr)
                self.assertIn("belongs only to a checked test compilation", refused.stderr)
        refused = self.wrapper(self.relocation.alias, "test", "--no-run", target=self.directory / "target")
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("names a target below this checkout", refused.stderr)

    def test_fault_executables_are_a_release_test_or_build_of_the_root_workspace(self) -> None:
        # The checked policy reaches a `build` only as fault executables; the
        # relocatable root follows it there and nowhere else.
        self.relocation.ensure()
        for command in (("--fault-executables", "clippy", "--release"), ("--fault-executables", "check", "--release"),
                        ("--fault-executables", "--build-id", "fixture", "build", "--release"), ("build", "--release")):
            with self.subTest(command=command):
                refused = self.wrapper(self.relocation.alias, *command)
                self.assertEqual(refused.returncode, 1, refused.stderr)
                self.assertIn("belongs only to a checked test compilation", refused.stderr)
        environment = {key: value for key, value in os.environ.items() if not key.startswith("SEEDDESK_")}
        for command in (("clippy", "--release"), ("check", "--release"), ("build",), ("test", "--no-run")):
            for relocated in (False, True):
                if relocated and command[0] in ("clippy", "check"):
                    continue
                with self.subTest(command=command, relocated=relocated):
                    refused = fixture_run(
                        [os.fspath(self.checkout / "scripts/cargo.sh"), "--target-dir",
                         os.fspath(self.checkout / "target/seeddesk-checked-tests/root-demo"),
                         *(("--relocatable-root", os.fspath(self.relocation.alias)) if relocated else ()),
                         "--fault-executables", *command],
                        capture_output=True, text=True, timeout=60, env=environment)
                    self.assertEqual(refused.returncode, 1, refused.stderr)
                    self.assertIn("--fault-executables names a release test or build of the root workspace",
                                  refused.stderr)


class DamagedEntryTests(CheckedTestReuseTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.assertBuilt(self.build(self.a)[0])
        [self.name] = self.entries()
        self.entry = self.store / store.ENTRIES / self.name

    def writable(self, path: Path) -> None:
        path.chmod(0o644)

    def assertRecompiles(self) -> dict:
        completed, report = self.build(self.b)
        self.assertBuilt(completed)
        self.assertEqual(report["outcome"], "compiled", completed.stdout)
        self.assertEqual(self.b.compilations(), 1)
        self.b.record()
        return report

    def test_an_output_that_does_not_match_its_digest_is_a_miss(self) -> None:
        output = self.entry / "0"
        self.writable(output)
        output.write_bytes(output.read_bytes()[:-1] + b"!")  # atomic-write: exempt damaging a kept output in place
        report = self.assertRecompiles()
        self.assertIn("does not match its recorded digest", report["reason"])

    def test_a_missing_or_malformed_record_is_a_miss(self) -> None:
        record = self.entry / store.RECORD
        self.writable(record)
        record.write_text("{ not json")  # atomic-write: exempt damaging a kept record in place
        self.assertRecompiles()

    def test_an_entry_naming_a_path_outside_its_target_is_refused(self) -> None:
        record = self.entry / store.RECORD
        document = json.loads(record.read_text())
        document["outputs"][0]["path"] = "../escape"
        self.writable(record)
        record.write_text(json.dumps(document))  # atomic-write: exempt damaging a kept record in place
        self.assertRecompiles()
        self.assertFalse((self.b.root.parent / "escape").exists())

    def test_an_unfinished_publication_is_never_read_and_is_collected_once_abandoned(self) -> None:
        staging = self.store / store.INCOMING / "abandoned"
        staging.mkdir(parents=True)
        atomic_file.write_text(staging / store.RECORD, "{}")
        old = time.time() - store.ABANDONED_PUBLICATION_SECONDS - 60
        os.utime(staging, (old, old))
        self.assertEqual(self.build(self.b)[1]["outcome"], "restored")
        store.collect(self.store)
        self.assertFalse(staging.exists())


class NoticeExportTests(unittest.TestCase):
    def test_an_app_build_exports_its_notices_before_the_build_is_timed(self) -> None:
        # Every Cargo invocation exports the app's notice inventory again. One
        # first written inside the timed build is an input that changed while
        # the build ran, and the store would keep nothing for other checkouts.
        import build_cache
        from contextlib import nullcontext

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / "apps/demo/Cargo.toml"
            manifest.parent.mkdir(parents=True)
            atomic_file.write_text(manifest, '[package]\nname = "demo"\n')
            order: list[object] = []

            class Session:
                def __init__(self, root, request, write_record) -> None:
                    pass

                def run(self, compile) -> int:
                    order.append("timed")
                    return 0

            environment = {name: value for name, value in os.environ.items() if name != "SEEDDESK_APP_REPOSITORIES"}
            with mock.patch.dict(os.environ, environment, clear=True), \
                    mock.patch.object(test_job_rust.app_api, "export_notices",
                                      side_effect=lambda root, manifest: order.append(("exported", manifest))), \
                    mock.patch.object(test_job_rust.reuse, "Session", Session), \
                    mock.patch.object(build_cache, "forwarded_target_use", lambda root, target: nullcontext()):
                status = test_job_rust.build(root, "app-demo", "demo", ["--all-targets"])
            self.assertEqual(status, 0)
            self.assertEqual(order, [("exported", manifest), "timed"])


class StoreTests(CheckedTestReuseTestCase):
    @staticmethod
    def _record(recipe: str, inputs_digest: str, label: str = "demo", **extra) -> dict:
        return {"recipe": recipe, "inputs_digest": inputs_digest, "label": label, "inputs": [],
                "directories": [], "record": {}, "produced": {}, **extra}

    def test_streamed_publication_exhausts_source_verification_before_visibility(self):
        name = store.entry_name("a" * 64, "b" * 64)
        record = self._record("a" * 64, "b" * 64, "streamed")
        def failed():
            yield b"first"
            yield b"second"
            raise ValueError("source changed")
        with self.assertRaisesRegex(ValueError, "source changed"):
            store.publish(self.store, name, record, [("target/out", failed(), 0o755)])
        self.assertFalse((self.store / store.ENTRIES / name).exists())
        self.assertEqual(list((self.store / store.INCOMING).iterdir()), [])
        store.publish(self.store, name, record, [("target/out", iter((b"first", b"second")), 0o755)])
        with store.leased(self.store, name) as entry:
            self.assertEqual(b"".join(entry.iter_output(0)), b"firstsecond")
        output = self.store / store.ENTRIES / name / "0"
        atomic_file.write_bytes(output, b"bad contents")
        with store.leased(self.store, name) as entry, self.assertRaises(store.Miss):
            list(entry.iter_output(0))

    def test_hard_link_during_a_restore_read_is_no_miss_but_changed_bytes_are(self):
        name = store.entry_name("c" * 64, "d" * 64)
        record = self._record("c" * 64, "d" * 64, "linked")
        store.publish(self.store, name, record, [("target/out", b"first", 0o755)])
        output = self.store / store.ENTRIES / name / "0"
        with store.leased(self.store, name) as entry:
            reading = entry.iter_output(0)
            self.assertEqual(next(reading), b"first")
            link, ctime = self.store / "another-entry-link", output.stat().st_ctime_ns
            # Churn until the kernel's coarse clock lets the change show in ctime.
            while output.stat().st_ctime_ns == ctime:
                os.link(output, link)
                link.unlink()
            os.link(output, link)
            try:
                self.assertEqual(list(reading), [])
            except store.Miss as error:
                self.fail(f"a hard link read as a changed store output: {error}")
        with store.leased(self.store, name) as entry:
            times = output.stat()
            output.chmod(0o600)
            with output.open("r+b") as changed:
                changed.write(b"FIRST")
            os.utime(output, ns=(times.st_atime_ns, times.st_mtime_ns))
            with self.assertRaisesRegex(store.Miss, "does not match its recorded digest"):
                list(entry.iter_output(0))
        link.unlink()

    def test_late_restore_corruption_preserves_all_destinations_and_removes_stages(self):
        target = self.b.root / "target/tests"
        target.mkdir(parents=True)
        first, second = target / "first", target / "second"
        atomic_file.write_bytes(first, b"existing first")
        atomic_file.write_bytes(second, b"existing second")
        name = store.entry_name("a" * 64, "b" * 64)
        record = self._record("a" * 64, "b" * 64, "fixture",
                              record=reuse.tokenized({"target_directory": os.fspath(target)}, os.fspath(self.b.root)))
        store.publish(self.store, name, record, [("target/tests/first", b"good first", 0o755),
                                                 ("target/tests/second", b"good second", 0o755)])
        atomic_file.write_bytes(self.store / store.ENTRIES / name / "1", b"bad! second")
        request = reuse.Request(record="fixture", target=target, manifests=(), document={})
        session = reuse.Session(self.b.root, request, write_record=lambda *args: None,
                                environment=self.environment())
        self.assertFalse(session.restore(name))
        self.assertEqual(first.read_bytes(), b"existing first")
        self.assertEqual(second.read_bytes(), b"existing second")
        self.assertEqual(sorted(path.name for path in target.iterdir()), ["first", "second"])

    def test_build_script_output_directories_exceed_former_byte_ceiling(self):
        relocation = reuse.relocation_for(self.a.root)
        target = self.a.root / "target/tests"
        output = target / "release/build/demo/out"
        output.mkdir(parents=True)
        large = output / "generated"
        with large.open("wb") as stream:  # atomic-write: exempt owned sparse build-script fixture
            stream.truncate(256 * 1024 ** 2 + 1)
        (output.parent / "output").touch()
        compiled = reuse.Compiled(workspace=os.fspath(relocation.alias),
                                  scripts=[reuse.ScriptRun("path+demo", os.fspath(relocation.cargo_path(output)))])
        build = reuse.Build(0, [compiled], {"executables": []})
        request = reuse.Request(record="fixture", target=target, manifests=(), document={})
        # A compilation read the large file (its dep-info names it); a sibling nothing read is not kept.
        atomic_file.write_text(output / "unread", "left there\n")
        files, directories = reuse.outputs_of(relocation, request, build, [os.fspath(relocation.cargo_path(large))])
        self.assertEqual([(relative, path) for relative, path, _mode in files],
                         [(large.relative_to(self.a.root).as_posix(), large)])
        self.assertEqual(directories, [output.relative_to(self.a.root).as_posix()])

    def test_streamed_relocation_matches_bytes_and_detects_split_producer_paths(self):
        relocation = reuse.relocation_for(self.a.root)
        image = b"head" + relocation.localized + b"/src" + relocation.localized * 2 + b"tail"
        for width in (1, 2, 255, 256, 257):
            blocks = (image[offset:offset + width] for offset in range(0, len(image), width))
            neutral = b"".join(relocation.neutral_chunks(blocks, "fixture"))
            self.assertEqual(neutral, relocation.neutral(image, "fixture"))
            blocks = (neutral[offset:offset + width] for offset in range(0, len(neutral), width))
            self.assertEqual(b"".join(relocation.localize_chunks(blocks)), image)
        producer = os.fsencode(self.a.root)
        with self.assertRaises(reuse.Ineligible):
            list(relocation.neutral_chunks((producer[:3], producer[3:]), "bad"))

    def test_sparse_output_exceeds_one_gib_without_hydration_and_retains_exact_digest(self):
        sparse = self.directory / "large-sparse"
        size = 1024 ** 3 + 1
        with sparse.open("wb") as stream:  # atomic-write: exempt owned sparse fixture
            stream.truncate(size)
        name = store.entry_name("a" * 64, "b" * 64)
        record = self._record("a" * 64, "b" * 64, "large")
        # Five sparse streams cross the former aggregate four-GiB ceiling too.
        store.publish(self.store, name, record, ((f"target/large-{i}", sparse, 0o755) for i in range(5)))
        with store.leased(self.store, name) as entry:
            output = entry.record["outputs"][0]
            self.assertEqual(output["size"], size)
            with mock.patch.object(component_store, "memory_available", return_value=1):
                with self.assertRaisesRegex(store.Miss, "available memory"):
                    entry.read(0)
                self.assertEqual(sum(map(len, entry.iter_output(0))), size)
            self.assertGreater(sum(item["size"] for item in entry.record["outputs"]), 4 * 1024 ** 3)
        kept = self.store / store.ENTRIES / name / "0"
        self.assertLess(kept.stat().st_blocks * 512, size // 100)

    @mock.patch.object(component_store, "memory_available", new=lambda: 8 * 1024 ** 3)
    def test_record_output_directory_and_candidate_counts_exceed_former_caps(self):
        name = store.entry_name("a" * 64, "b" * 64)
        record = self._record("a" * 64, "b" * 64, "large-record",
                              directories=[f"target/dir-{i}" for i in range(4097)],
                              record={"metadata": "x" * (8 * 1024 ** 2 + 1)})
        # Count/metadata validity needs no repeated durability flushes of empty fixture outputs.
        with mock.patch.object(component_store.os, "fsync", lambda descriptor: None):
            store.publish(self.store, name, record, ((f"target/out-{i}", b"", 0o644) for i in range(4097)))
        with store.leased(self.store, name) as entry:
            self.assertEqual(len(entry.record["outputs"]), 4097)
            self.assertEqual(entry.record["record"], record["record"])
        for index in range(33):
            candidate = store.entry_name("a" * 64, f"{index:064x}")
            (self.store / store.ENTRIES / candidate).mkdir()
        self.assertEqual(len(store.candidates(self.store, "a" * 64)), 34)

    def test_mmap_buffer_sources_remain_compatible_and_release_exported_views(self):
        image = self.directory / "mapped"
        atomic_file.write_bytes(image, b"buffer contents")
        with image.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as mapped:
            name = self.publish("mapped", "a" * 64, "b" * 64, mapped)
        with store.leased(self.store, name) as entry:
            self.assertEqual(entry.read(0), b"buffer contents")

    def test_newest_complete_entry_can_exceed_retention_target_until_physical_collection(self):
        old = self.publish("old", "a" * 64, "b" * 64, b"old")
        recent = self.publish("recent", "c" * 64, "d" * 64, b"new" * 4096)
        os.utime(self.store / store.ENTRIES / old, (1, 1))
        os.utime(self.store / store.ENTRIES / recent, (2, 2))
        with mock.patch.object(store, "BUDGET_BYTES", 1):
            store.collect(self.store)
        self.assertFalse((self.store / store.ENTRIES / old).exists())
        with store.leased(self.store, recent) as entry:
            self.assertEqual(entry.read(0), b"new" * 4096)
        store.collect(self.store, budget=0)
        self.assertFalse((self.store / store.ENTRIES / recent).exists())

    def test_a_collection_removes_the_kept_key_notes_whose_entry_is_gone(self):
        # A note names the entry kept for a build's output key, and
        # the Worker reads every note whenever the store moves; a note whose entry was collected names nothing and
        # would stay for ever. A collection removes those, and leaves the notes of kept entries and a note being written.
        old = self.publish("old", "a" * 64, "b" * 64)
        recent = self.publish("recent", "c" * 64, "d" * 64, b"new" * 4096)
        os.utime(self.store / store.ENTRIES / old, (1, 1))
        os.utime(self.store / store.ENTRIES / recent, (2, 2))
        notes = self.store / store.KEPT_KEYS
        notes.mkdir()
        for key, entry in (("1" * 64, old), ("2" * 64, recent), ("3" * 64, store.entry_name("e" * 64, "f" * 64))):
            atomic_file.write_text(notes / key, entry + "\n", encoding="ascii")
        atomic_file.write_text(notes / f".{'4' * 64}.0123456789ab.partial", recent + "\n", encoding="ascii")
        with mock.patch.object(store, "BUDGET_BYTES", 1):
            store.collect(self.store)
        self.assertFalse((self.store / store.ENTRIES / old).exists())
        self.assertEqual(sorted(os.listdir(notes)), [f".{'4' * 64}.0123456789ab.partial", "2" * 64])

    def test_publication_capacity_preserves_pins_and_releases_after_refusal(self):
        name = self.publish('held','a'*64,'b'*64,b'a'*8192)
        with store.leased(self.store,name):
            with mock.patch.object(component_store.os, 'statvfs', return_value=SimpleNamespace(
                    f_frsize=4096, f_bsize=4096, f_bavail=0, f_files=1, f_favail=0)):
                with self.assertRaises(component_store.StoreError):
                    self.publish('large','c'*64,'d'*64,b'b'*65536)
            with store.leased(self.store,name) as entry:
                self.assertEqual(entry.read(0),b'a'*8192)
        self.publish('large','c'*64,'d'*64,b'b'*65536)
        self.assertEqual(list((self.store/store.INCOMING).iterdir()),[])

    def test_an_entry_of_several_outputs_is_kept_in_a_store_at_its_retention_budget(self):
        # The outputs a publication has already staged are its own: they must
        # not count as retained bytes that leave its next output no room.
        self.publish('old', 'a' * 64, 'b' * 64, b'a' * 24576)
        name = store.entry_name('c' * 64, 'd' * 64)
        record = self._record('c' * 64, 'd' * 64, 'several')
        with mock.patch.object(store, 'BUDGET_BYTES', 32768):
            store.publish(self.store, name, record,
                          [("target/one", b'1' * 24576, 0o755), ("target/two", b'2' * 24576, 0o755)])
        with store.leased(self.store, name) as entry:
            self.assertEqual(entry.read(1), b'2' * 24576)

    def publish(self, label: str, recipe: str, inputs: str, data: bytes = b"x") -> str:
        name = store.entry_name(recipe, inputs)
        store.publish(self.store, name, self._record(recipe, inputs, label), [("target/out", data, 0o755)])
        return name

    def test_oversized_namespaces_collect_without_losing_held_entries_or_producers(self) -> None:
        name = self.publish("held", "a" * 64, "b" * 64)
        pin = store.Pin(self.store, name)
        self.addCleanup(pin.close)
        producer = store.ProducerLease.try_acquire(self.store, "c" * 64)
        self.addCleanup(producer.close)
        for index in range(4097):
            (self.store / store.ENTRIES / store.entry_name("d" * 64, f"{index:064x}")).mkdir()
            path = self.store / store.PRODUCERS / f"{index:064x}"
            atomic_file.write_bytes(path, b"")
            os.utime(path, (1, 1))
            atomic_file.write_bytes(self.store / store.OBJECTS / f"{index:064x}", b"")
        os.utime(producer.path, (1, 1))
        with mock.patch.object(store.time, "time", return_value=10 ** 9):
            result = store.collect(self.store, budget=1)
        self.assertEqual(self.entries(), [name])
        self.assertGreaterEqual(result.in_use, 1)
        self.assertEqual(list((self.store / store.PRODUCERS).iterdir()),
                         [producer.path])
        with store.leased(self.store, name) as entry:
            self.assertEqual(entry.read(0), b"x")
        self.assertEqual(len(list((self.store / store.OBJECTS).iterdir())), 1)
        pin.close()
        producer.close()
        # Closing refreshes the file timestamp; make the released lease stale explicitly.
        os.utime(producer.path, (1, 1))
        with mock.patch.object(store.time, "time", return_value=10 ** 9):
            store.collect(self.store, budget=1)
        self.assertEqual(self.entries(), [])
        self.assertEqual(list((self.store / store.OBJECTS).iterdir()), [])
        self.assertEqual(list((self.store / store.PRODUCERS).iterdir()), [])

    def test_optional_store_errors_preserve_the_compilers_exit_status(self) -> None:
        completed, report = self.build(self.a, FIXTURE_STORE_ERROR="1")
        self.assertBuilt(completed)
        self.assertIn("not kept: fixture retention failure", report["kept"])
        (self.b.root / "fail").touch()
        atomic_file.write_text(self.b.root / "crates/demo/data.txt", "different inputs\n")
        completed, report = self.build(self.b, FIXTURE_STORE_ERROR="1")
        self.assertBuilt(completed, 101)
        self.assertIn("compilation failed", report["reason"])

    def test_entries_are_complete_or_absent_and_never_change(self) -> None:
        name = self.publish("demo", "a" * 64, "b" * 64)
        self.assertEqual(store.candidates(self.store, "a" * 64), [name])
        self.assertIn("already kept", store.publish(self.store, name, self._record("a" * 64, "b" * 64),
                                                    [("target/out", b"other", 0o755)]))
        with store.leased(self.store, name) as entry:
            self.assertEqual(entry.read(0), b"x")

    def test_the_collector_retires_the_least_recently_used_but_never_one_in_use(self) -> None:
        old = self.publish("demo", "a" * 64, "1" * 64, b"x" * 4096)
        new = self.publish("demo", "a" * 64, "2" * 64, b"y" * 4096)
        past = time.time() - 3600
        os.utime(self.store / store.ENTRIES / old, (past, past))
        pin = store.Pin(self.store, old)
        try:
            result = store.collect(self.store, budget=1)
            self.assertIn(old, self.entries(), "an entry a gate pinned stays")
            self.assertGreaterEqual(result.in_use, 1)
        finally:
            pin.close()
        store.collect(self.store, budget=1)
        self.assertNotIn(old, self.entries())
        self.assertNotIn(new, self.entries(), "within a budget of one byte nothing stays once free")

    def publish_many(self, inputs: str, outputs: list[bytes]) -> str:
        name = store.entry_name("a" * 64, inputs)
        store.publish(self.store, name, self._record("a" * 64, inputs),
                      [(f"target/out-{index}", data, 0o755) for index, data in enumerate(outputs)])
        return name

    def inode(self, name: str, index: int) -> int:
        return os.stat(self.store / store.ENTRIES / name / str(index)).st_ino

    def test_identical_outputs_are_kept_once_and_outlive_the_entry_that_kept_them_first(self) -> None:
        shared, own = b"s" * 65536, b"o" * 65536
        first = self.publish_many("1" * 64, [shared])
        second = self.publish_many("2" * 64, [own, shared])
        self.assertEqual(self.inode(first, 0), self.inode(second, 1), "the identical output shares its bytes")
        self.assertNotEqual(self.inode(second, 0), self.inode(first, 0))
        # The budget counts the shared output once: room for both entries'
        # distinct bytes and their records keeps both.
        kept = store.collect(self.store, budget=10 ** 9)
        self.assertEqual((kept.kept, kept.retired), (2, 0))
        self.assertLess(kept.kept_bytes, 3 * 65536)
        past = time.time() - 3600
        os.utime(self.store / store.ENTRIES / first, (past, past))
        result = store.collect(self.store, budget=kept.kept_bytes - 1)
        self.assertEqual(self.entries(), [second], "the least recently used entry went")
        self.assertLess(result.retired_bytes, 65536, "its output stayed, held by the other entry")
        with store.leased(self.store, second) as entry:
            self.assertEqual((entry.read(0), entry.read(1)), (own, shared))
        self.assertEqual(sorted(path.name for path in (self.store / store.OBJECTS).iterdir()),
                         sorted(hashlib.sha256(data).hexdigest() for data in (own, shared)))
        store.collect(self.store, budget=1)
        self.assertEqual(self.entries(), [])
        self.assertEqual(list((self.store / store.OBJECTS).iterdir()), [], "nothing holds an output any more")
        # Content no entry holds any more is written again, never linked
        # from a link the collector is dropping.
        third = self.publish_many("3" * 64, [shared])
        with store.leased(self.store, third) as entry:
            self.assertEqual(entry.read(0), shared)

    def test_a_shared_output_that_changed_is_a_miss_for_every_entry_holding_it(self) -> None:
        first = self.publish_many("1" * 64, [b"s" * 4096])
        second = self.publish_many("2" * 64, [b"s" * 4096])
        path = self.store / store.ENTRIES / first / "0"
        path.chmod(0o644)
        path.write_bytes(b"t" * 4096)  # atomic-write: exempt the damage this test needs in place
        for name in (first, second):
            with store.leased(self.store, name) as entry, self.assertRaises(store.Miss):
                entry.read(0)
        # And a later publication of the same content never takes it.
        third = self.publish_many("3" * 64, [b"s" * 4096])
        self.assertNotEqual(self.inode(third, 0), self.inode(first, 0))
        with store.leased(self.store, third) as entry:
            self.assertEqual(entry.read(0), b"s" * 4096)

    def test_a_producer_lease_is_exclusive_names_its_holder_and_ends_with_it(self) -> None:
        key = "c" * 64
        lease = store.ProducerLease.try_acquire(self.store, key)
        self.assertIsNotNone(lease)
        try:
            self.assertIsNone(store.ProducerLease.try_acquire(self.store, key))
            words = store.producing(self.store, key)
            self.assertIn(f"pid={os.getpid()}", words)
            self.assertIn("purpose=runtime_component_store_publish", words)
        finally:
            lease.close()
        self.assertIsNone(store.producing(self.store, key))
        second = store.ProducerLease.try_acquire(self.store, key)
        self.assertIsNotNone(second)
        second.close()

    def test_the_store_lies_in_the_component_store_and_gates_reserve_room_for_it(self) -> None:
        self.assertEqual(store.from_environment({component_store.STORE_ENVIRONMENT: "/s"}),
                         Path("/s") / store.NAMESPACE)
        self.assertIsNone(store.from_environment({}))
        with mock.patch.dict(os.environ, {component_store.STORE_ENVIRONMENT: os.fspath(self.components)},
                             clear=True):
            needs = host_storage.bookkeeping_needs(self.directory)
        self.assertIn(host_storage.Need("the checked-test builds kept for other checkouts", self.components,
                                        host_storage.CHECKED_TEST_STORE_BYTES), needs)


class InputChangeTests(CheckedTestReuseTestCase):
    def test_depinfo_stream_preserves_escaping_environment_whitespace_and_eof(self):
        text = "output: a\\ b c\\#d colon\\:name\r\n# diagnostic ignored\n# env-dep:UNSET\n# env-dep:VALUE=with spaces "
        expected = (["a b", "c#d", "colon:name"], {"UNSET": None, "VALUE": "with spaces "})
        class TinyReader(io.StringIO):
            def read(self, size=-1):
                return super().read(min(size, 1))
        self.assertEqual(build_inputs.parse_depinfo_stream(TinyReader(text)), expected)
        self.assertEqual(build_inputs.parse_depinfo(text), expected)
        for invalid in ("not-a-rule", "output: invalid\\q", " bad: path"):
            with self.assertRaises(reuse.Ineligible):
                build_inputs.parse_depinfo_stream(TinyReader(invalid))

    def test_depinfo_stream_exceeds_sixty_four_mib_without_whole_text_or_path_hydration(self):
        class RepeatedComments:
            remaining = 1025
            suffix = "output: only-source\n# env-dep:FINAL=value"
            def read(self, size):
                if self.remaining:
                    self.remaining -= 1
                    return "#" + "x" * (size - 2) + "\n"
                result, self.suffix = self.suffix, ""
                return result
        self.assertEqual(list(build_inputs.depinfo_facts(RepeatedComments())),
                         [("path", "only-source"), ("environment", ("FINAL", "value"))])

    def test_input_tree_exceeds_file_and_byte_caps_with_unchanged_sorted_digest(self):
        directory = self.directory / "many-inputs"
        directory.mkdir()
        rows = []
        empty = hashlib.sha256(b"").hexdigest()
        for index in range(20001):
            name = f"input-{index}"
            (directory / name).touch()
            rows.append((name, "file", empty))
        large = directory / "large"
        with large.open("wb") as stream:  # atomic-write: exempt owned sparse fixture
            stream.truncate(1024 ** 3 + 1)
        rows.append(("large", "file", reuse.file_digest(large)))
        expected = hashlib.sha256(json.dumps(sorted(rows), sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        self.assertEqual(reuse.tree_digest(directory), expected)
        self.assertLess(large.stat().st_blocks * 512, 1024 ** 2)

    def test_a_files_change_time_invalidates_the_digest_even_when_mtime_is_restored(self) -> None:
        path = self.a.root / "crates/demo/src/lib.rs"
        before = path.stat()
        original = reuse.file_digest(path)
        # A same-inode edit with the same length and mtime must invalidate
        # the process-local digest, too.
        with path.open("r+b") as stream:  # atomic-write: exempt deliberately edit the fixture's existing inode
            stream.write(b"pub fn test() {}\n")
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
        self.assertNotEqual(reuse.file_digest(path), original)
        with self.assertRaisesRegex(reuse.Ineligible, "changed while the test build ran"):
            reuse.file_digest(path, began=path.stat().st_ctime_ns)

    def test_a_deleted_tree_input_and_an_absent_input_check_directory_change_times(self) -> None:
        directory = self.a.root / "crates/demo/src"
        (directory / "lib.rs").unlink()
        began = directory.stat().st_ctime_ns
        with self.assertRaisesRegex(reuse.Ineligible, "changed while the test build ran"):
            reuse.tree_digest(directory, began=began)
        relocation = reuse.relocation_for(self.a.root)
        classifier = reuse.Classifier(relocation, self.a.root / "target/tests", began=began)
        with self.assertRaisesRegex(reuse.Ineligible, "changed while the test build ran"):
            classifier.path(os.fspath(relocation.alias / "crates/demo/src/lib.rs"), "/")
        with self.assertRaisesRegex(reuse.Ineligible, "changed while the test build ran"):
            classifier.path(os.fspath(relocation.alias / "crates/demo/src/missing/nested.rs"), "/")

    def test_a_crate_source_by_any_cargo_home_name_is_no_input_and_a_shared_folder_proves_no_absence(self) -> None:
        """Lockfile-pinned Cargo home crates (private view, /tmp/seeddesk-cargo-home.*, ~/.cargo)
        are never inputs, while absent paths in shared multi-process folders are refused regardless
        of folder change time; began=1 sets epoch so all folders appear changed.
        """
        import pwd
        relocation = reuse.relocation_for(self.a.root)
        classifier = reuse.Classifier(relocation, self.a.root / "target/tests", began=1)
        home = Path(f"/tmp/seeddesk-cargo-home.{os.geteuid()}.FixtureGone1")
        self.assertFalse(home.exists(), "the wrapper removed this fixture's Cargo home")
        shared = Path(pwd.getpwuid(os.geteuid()).pw_dir) / ".cargo"
        for name in (home / "registry/src/index.crates.io-1949cf8c6b5b557f/khronos_api-3.1.0/api_webgl/extension.xml",
                     home / "git/checkouts/fixture-0123456789abcdef/0123456/src/lib.rs",
                     shared / "registry/src/index.crates.io-1949cf8c6b5b557f/fixture-unpacked-0.0.0/src/lib.rs"):
            classifier.path(os.fspath(name), "/")
        self.assertEqual(classifier.items, [])
        folder = self.directory / "shared"
        folder.mkdir()
        folder.chmod(0o1777)
        with self.assertRaisesRegex(reuse.Ineligible, "every process writes to"):
            classifier.path(os.fspath(folder / "gone/input.rs"), "/")
        # Below the home's own name only what the lockfile pins passes: its own scratch is judged.
        with self.assertRaisesRegex(reuse.Ineligible, "every process writes to"):
            classifier.path(os.fspath(home / "test-home/fixture.txt"), "/")


class CoalescingTests(CheckedTestReuseTestCase):
    JOB_KEY = "d" * 64

    def start(self, checkout: Checkout, **extra: str) -> tuple[subprocess.Popen, Path]:
        self.runs += 1
        output = self.outputs / str(self.runs)
        output.mkdir()
        with (output / "log").open("w") as log:  # atomic-write: exempt the live log of a fixture run
            process = subprocess.Popen(
                self.command(checkout, "root-demo", "-p demo"), stdout=log, stderr=subprocess.STDOUT,
                env=self.environment(**{reuse.OUTPUT_ENVIRONMENT: os.fspath(output),
                                        reuse.JOB_KEY_ENVIRONMENT: self.JOB_KEY, **extra}))
        self.addCleanup(self.reap, process)
        return process, output

    def reap(self, process: subprocess.Popen) -> None:
        if process.poll() is None:
            process.kill()
        process.wait()

    def log(self, output: Path) -> str:
        return (output / "log").read_text()

    def wait_for(self, condition, what: str, *processes: subprocess.Popen) -> None:
        """Until `condition` holds, looked for every 20 ms: the fixture's processes
        announce nothing this test could wait on. No real time ends it; `processes`,
        those that could bring it, all having ended first does, at once."""
        if not processes:
            raise TypeError("wait_for needs the processes that could bring its condition")
        while not condition():
            if all(process.poll() is not None for process in processes):
                self.fail(f"{what} never happened: the processes that could bring it ended")
            # sleep: exempt the fixture's processes announce nothing this test could wait on
            time.sleep(0.02)

    def test_compilations_are_waited_for_by_their_states_however_real_time_runs(self) -> None:
        """Advances the mocked clock by 1 hour per read to prove checked-test reuse waits depend
        only on process state rather than a 60s wall-clock timeout.
        """

        # The real clock, bound before the module's name is replaced below.
        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with mock.patch.object(sys.modules[__name__], "time", Clock()):
            self.test_a_second_checkout_waits_for_an_identical_compilation_and_takes_its_outputs()

    def test_an_input_edited_during_compilation_is_not_kept_and_another_checkout_compiles(self) -> None:
        self.a.touch("hold")
        # Inject the boundary just after all initial inputs, so the test
        # compares file metadata rather than the host's wall clock.
        began = max(path.stat().st_ctime_ns for path in self.a.root.rglob("*") if path.is_file()) + 1
        producer, output = self.start(self.a, FIXTURE_BEGAN=str(began))
        self.wait_for(lambda: (self.a.root / "compiling").exists(), "the compiler reaches its hold", producer)
        source = "crates/demo/src/lib.rs"
        changed = "pub fn demo() { /* edited during compilation */ }\n"
        atomic_file.write_text(self.a.root / source, changed)
        atomic_file.write_text(self.b.root / source, changed)
        (self.a.root / "hold").unlink()
        self.assertEqual(producer.wait(), 0, self.log(output))
        report = reuse.read_report(output)
        self.assertEqual(report["outcome"], "compiled")
        self.assertIn("not kept:", report["kept"])
        self.assertIn("lib.rs changed while the test build ran", report["kept"])
        self.assertEqual(self.entries(), [])
        completed, report = self.build(self.b)
        self.assertBuilt(completed)
        self.assertEqual(report["outcome"], "compiled", completed.stdout)
        self.assertEqual(self.b.compilations(), 1)
        self.assertEqual(len(self.entries()), 1)

    def _start_held_pair(self) -> tuple[subprocess.Popen, Path, subprocess.Popen, Path]:
        self.a.touch("hold")
        producer, produced = self.start(self.a)
        self.wait_for(lambda: (self.a.root / "compiling").exists(), "the first checkout compiles", producer)
        waiter, waited = self.start(self.b)
        return producer, produced, waiter, waited

    def test_a_second_checkout_waits_for_an_identical_compilation_and_takes_its_outputs(self) -> None:
        producer, produced, waiter, waited = self._start_held_pair()
        self.wait_for(lambda: self.store_producing(), "the producer's lease is visible", producer)
        planner = reuse.Planner(self.b.root, KEYED, self.environment())
        admission = planner.plan(test_job_rust_job(), self.JOB_KEY)
        self.assertIsNotNone(admission.producing, "a gate offers nothing another checkout is compiling")
        self.assertFalse(admission.restore)
        self.wait_for(lambda: "waiting for it" in self.log(waited), "the second checkout waits", waiter)
        self.assertEqual(self.b.compilations(), 0, "the waiting checkout compiles nothing beside it")
        (self.a.root / "hold").unlink()
        self.assertEqual(producer.wait(), 0)
        self.assertEqual(waiter.wait(), 0)
        self.assertEqual(reuse.read_report(produced)["outcome"], "compiled")
        report = reuse.read_report(waited)
        self.assertEqual(report["outcome"], "restored")
        self.assertIn("wait", report["seconds"])
        self.assertEqual(self.b.compilations(), 0)
        self.assertIn("Another checkout is compiling the same test executables", self.log(waited))

    def store_producing(self) -> bool:
        directory = self.store / store.PRODUCERS
        return directory.is_dir() and any(store.producing(self.store, path.stem) for path in directory.iterdir())

    def test_an_interrupted_producer_leaves_nothing_anyone_waits_on(self) -> None:
        producer, _produced, waiter, waited = self._start_held_pair()
        self.wait_for(lambda: "waiting for it" in self.log(waited), "the second checkout waits", waiter)
        producer.kill()
        producer.wait()
        # Its stand-in compiler may outlive it; the lease ended with the runner.
        (self.a.root / "hold").unlink()
        self.assertEqual(waiter.wait(), 0)
        self.assertEqual(reuse.read_report(waited)["outcome"], "compiled",
                         "the waiting checkout compiled itself once the lease ended")
        self.assertEqual(self.b.compilations(), 1)
        self.assertEqual(len(self.entries()), 1)

    def test_a_waiting_build_is_cancelled_like_any_other(self) -> None:
        producer, _produced, waiter, waited = self._start_held_pair()
        self.wait_for(lambda: "waiting for it" in self.log(waited), "the second checkout waits", waiter)
        waiter.send_signal(signal.SIGTERM)
        status = waiter.wait()
        self.assertNotEqual(status, 0)
        self.assertEqual(self.b.compilations(), 0)
        with self.assertRaises(test_job_rust.RustJobError):
            self.b.record()
        (self.a.root / "hold").unlink()
        self.assertEqual(producer.wait(), 0)


def test_job_rust_job():
    from test_job_model import Job

    return Job(id="build-rust-demo", kind="build", description="Compiles the fixture's test executables.",
               command="python3 -B scripts/test_job_rust.py build --record root-demo --target-name root-demo "
                       "--invocation='-p demo'")


# The environment SDScheduler keys the native fixture's build with on an Ubuntu host: the installed version
# (`native-version`) of the package its `locale-library` need names, and the compiler. The runner below and the
# test read it alike, as a gate's plan and the build's own run receive the same document.
def native_environment(root):
    import json
    from pathlib import Path
    root = Path(root)
    [job] = json.loads((root / "TestJobDefinitions.json").read_text())["jobs"]
    packages = {"libicu-dev": (root / "native-version").read_text()} if "locale-library" in job["host_needs"] else {}
    return {"host_packages": packages, "host_profile": "ubuntu-24.04", "rustc": "rustc 1.0.0 (fixture)"}


NATIVE_RUNNER = RUNNER.replace(
    'checked_test_reuse.environment_document = lambda root, request: json.loads(os.environ["FIXTURE_HOST"])',
    inspect.getsource(native_environment)
    + 'checked_test_reuse.environment_document = lambda root, request: native_environment(root)\n')


class NativeEnvironmentTests(CheckedTestReuseTestCase):
    def setUp(self):
        super().setUp()
        for checkout in (self.a, self.b):
            root = checkout.root
            (root / 'config').mkdir()
            atomic_file.write_bytes(root / 'config/host-requirements.json',
                                    (ROOT / 'config/host-requirements.json').read_bytes())
            self.declare(checkout, ('locale-library',))
            atomic_file.write_text(root / 'native-version', '1.0')

    def declare(self, checkout, needs):
        job = test_job_rust_job()
        write_job_definitions(checkout.root, [{
            'id': job.id, 'kind': job.kind, 'description': job.description, 'command': job.command,
            'host_needs': list(needs), 'skip_hashing': True,
        }])

    def command(self, checkout, record, invocation):
        return [word.replace(RUNNER, NATIVE_RUNNER) for word in super().command(checkout, record, invocation)]

    def projected(self, checkout):
        from test_job_model import parse_tree_definitions
        definitions, problems = parse_tree_definitions(checkout.root)
        self.assertEqual(problems, [], 'the native-build fixture must declare a valid job')
        self.assertEqual(len(definitions.jobs), 1)
        job = definitions.jobs[0]
        return {job.id: native_environment(checkout.root)}, job

    def test_native_update_recompiles_and_resets_the_native_build_script(self):
        self.assertBuilt(self.build(self.a)[0])
        self.assertBuilt(self.build(self.b)[0])
        environment, job = self.projected(self.b)
        planner = reuse.Planner(self.b.root, environment, self.environment())
        admission = planner.plan(job, None)
        self.assertTrue(admission.restore)
        self.assertTrue(admission.output_sizes)
        self.assertTrue(all(size >= 0 for size in admission.output_sizes))
        self.assertGreater(admission.output_directories,0)
        admission.release()
        # Compile locally first so the target has Cargo's native fingerprints.
        atomic_file.write_text(self.b.root / 'crates/demo/data.txt', 'changed')
        self.assertBuilt(self.build(self.b)[0])
        atomic_file.write_text(self.b.root / 'native-version', '2.0')
        changed, job = self.projected(self.b)
        planner.update_environment(changed)
        self.assertFalse(planner.plan(job, None).restore)
        completed, report = self.build(self.b)
        self.assertBuilt(completed)
        self.assertEqual(report['outcome'], 'compiled')
        self.assertEqual((self.b.root / 'native-builds').read_text().splitlines(), ['1.0', '2.0'])

    def test_a_job_without_the_native_need_keeps_its_reuse(self):
        self.declare(self.a, ())
        self.declare(self.b, ())
        self.assertBuilt(self.build(self.a)[0])
        atomic_file.write_text(self.b.root / 'native-version', '2.0')
        environment, job = self.projected(self.b)
        admission = reuse.Planner(self.b.root, environment, self.environment()).plan(job, None)
        self.assertTrue(admission.restore)
        admission.release()
        completed, report = self.build(self.b)
        self.assertBuilt(completed)
        self.assertEqual(report['outcome'], 'restored')

    def test_unknown_and_ambiguous_requests_compile_without_reuse(self):
        environment, job = self.projected(self.a)
        request = test_job_rust.request_for_command(self.a.root, job.command)
        for jobs in ((), (job, job)):
            with self.assertRaisesRegex(reuse.Ineligible, 'no unique declared job'):
                reuse.request_environment(self.a.root, request, environment, jobs)

    def test_a_native_projection_changed_during_compilation_is_not_published(self):
        environment, job = self.projected(self.a)
        request = test_job_rust.request_for_command(self.a.root, job.command)
        session = reuse.Session(self.a.root, request, write_record=lambda *args: None,
                                environment=self.environment(), say=lambda text: None)
        first = environment[job.id]
        changed = {**first, 'host_packages': {**first['host_packages'], 'libicu-dev': '2.0'}}
        def compile(relocation):
            return reuse.Build(0, [], {})
        with mock.patch.object(reuse, 'environment_document', side_effect=[first, changed]):
            self.assertEqual(session.run(compile), 0)
        self.assertIn('host packages changed', session.report.kept)
        self.assertEqual(self.entries(), [])


class PlannerTests(CheckedTestReuseTestCase):
    def test_a_gate_offers_a_build_it_found_an_entry_for_only_to_restore_and_pins_that_entry(self) -> None:
        planner = reuse.Planner(self.b.root, KEYED, self.environment())
        job = test_job_rust_job()
        self.assertFalse(planner.plan(job, None).restore, "nothing is kept yet")
        self.assertBuilt(self.build(self.a)[0])
        planner = reuse.Planner(self.b.root, KEYED, self.environment())
        admission = planner.plan(job, None)
        self.assertTrue(admission.restore)
        self.assertEqual(reuse.admission_environment(admission, "e" * 64),
                         {reuse.ADMISSION_ENVIRONMENT: reuse.RESTORE_ADMISSION, reuse.JOB_KEY_ENVIRONMENT: "e" * 64})
        try:
            self.assertEqual(store.collect(self.store, budget=1).in_use, 1, "the pinned entry stays")
        finally:
            admission.release()
        self.assertIsNone(planner.plan(type(job)(id="check", kind="check", command="true", description=""), None))

    def test_another_host_finds_nothing_to_restore(self) -> None:
        self.assertBuilt(self.build(self.a)[0])
        planner = reuse.Planner(self.b.root, {"build-rust-demo": {**HOST, "rustc": "another"}}, self.environment())
        self.assertFalse(planner.plan(test_job_rust_job(), None).restore)


class GeneratedNoticeInputTests(unittest.TestCase):
    """Notice inventory exported under `target/` by `scripts/app_api.py` must be compared by its
    inputs rather than as a checkout file because a sealed capture lacks `target/` and would reject
    passing app builds as "source changed while it ran".
    """

    def setUp(self) -> None:
        import notice_inventory_fixture as fixture

        self.fixture = fixture
        self.directory = temp_dir(self)
        self.enterContext(fixture.removable(self.directory))
        self.producer = self.directory / "producer"
        write_files(self.producer, {
            "Cargo.toml": "[workspace]\nmembers = []\n",
            reuse.NOTICE_GENERATOR: "# This checkout's notice generator.\n",
        })
        fixture.app(self.producer / "apps")
        self.inventory = self.producer / "target/seeddesk-app-notices/notes/inventory.json"

    def recorded(self, **options) -> list[list[str]]:
        return self.fixture.compiled_inputs(self.producer, "apps/notes", **options)

    def copy(self, name: str, *, licence: str | None = None, generated: bool = False) -> Path:
        copy = self.directory / name
        shutil.copytree(self.producer, copy, symlinks=True,
                        ignore=None if generated else shutil.ignore_patterns("target"))
        if licence is not None:
            atomic_file.write_text(copy / "apps/notes/fonts/LICENSE", licence)
        return copy

    def test_the_inventory_is_recorded_by_what_it_is_generated_from(self) -> None:
        inputs = self.recorded()
        self.assertEqual([item for item in inputs if item[1].startswith("target/")], [],
                         "a file a build generates below target/ was recorded as the checkout's source")
        self.assertEqual([item[1] for item in inputs if item[0] == "generated"], ["app-notices/apps/notes"])

    def test_a_sealed_source_without_the_generated_file_matches_the_build(self) -> None:
        inputs = self.recorded()
        sealed = self.fixture.sealed_copy(self.producer, self.directory / "sealed")
        self.assertFalse((sealed / "target").exists())
        self.assertIsNone(reuse.matches(sealed, inputs))

    def test_a_source_whose_notice_material_differs_is_named_by_its_inventory(self) -> None:
        inputs = self.recorded()
        sealed = self.fixture.sealed_copy(self.copy("changed", licence="Another licence\n"),
                                          self.directory / "sealed")
        difference = reuse.matches(sealed, inputs)
        self.assertIsInstance(difference, build_inputs.ChangedInput)
        self.assertIn("notice inventory of apps/notes", difference)

    def test_a_source_whose_notice_generator_differs_is_named_by_it(self) -> None:
        inputs = self.recorded()
        generator = ["file", reuse.NOTICE_GENERATOR, reuse.file_digest(self.producer / reuse.NOTICE_GENERATOR)]
        self.assertIn(generator, inputs, "what assembles the inventory was not recorded")
        other = self.copy("other-generator")
        atomic_file.write_text(other / reuse.NOTICE_GENERATOR, "# Another notice generator.\n")
        difference = reuse.matches(self.fixture.sealed_copy(other, self.directory / "sealed"), inputs)
        self.assertIsInstance(difference, build_inputs.ChangedInput)
        self.assertEqual(difference, f"{reuse.NOTICE_GENERATOR} differs")

    def test_an_inventory_a_checkout_still_holds_does_not_stand_for_the_one_it_would_generate(self) -> None:
        inputs = self.recorded()
        stale = self.copy("stale", licence="Another licence\n", generated=True)
        self.assertEqual((stale / "target/seeddesk-app-notices/notes/inventory.json").read_bytes(),
                         self.inventory.read_bytes(), "the checkout still holds the producer's inventory")
        difference = reuse.matches(stale, inputs)
        self.assertIsInstance(difference, build_inputs.ChangedInput,
                              "a build was taken for a checkout whose own export compiles other notices")
        self.assertIn("notice inventory of apps/notes", difference)

    def test_an_inventory_the_checkout_no_longer_generates_is_not_kept(self) -> None:
        def changed() -> None:
            atomic_file.write_text(self.producer / "apps/notes/fonts/LICENSE", "Changed during the build\n")
        with self.assertRaisesRegex(reuse.Ineligible, "notice inventory of apps/notes"):
            self.recorded(after_export=changed)

    def test_an_inventory_written_again_while_the_build_ran_is_not_kept(self) -> None:
        # Every Cargo invocation exports it again, writing only what differs: one written since the build
        # began may not be the one it compiled, even when it is the one the checkout generates now.
        written = lambda: self.inventory.stat().st_ctime_ns  # noqa: E731
        self.assertTrue(self.recorded(began=lambda: written() + 1), "an inventory exported before the build is kept")
        def exported_again() -> None:
            atomic_file.write_text(self.producer / "apps/notes/fonts/LICENSE", "Changed during the build\n")
            self.fixture.app_api.export_notices(self.producer, self.producer / "apps/notes/Cargo.toml")
        with self.assertRaisesRegex(reuse.Ineligible, "changed while the test build ran"):
            self.recorded(after_export=exported_again, began=written)

    def test_any_other_file_generated_below_target_makes_the_build_unkeepable(self) -> None:
        generated = self.producer / "target/generated/other.txt"
        generated.parent.mkdir(parents=True)
        atomic_file.write_text(generated, "generated by a build\n")
        with self.assertRaisesRegex(reuse.Ineligible, "target/generated/other.txt"):
            self.recorded(extra=("target/generated/other.txt",))


class RecipeIdentityTests(unittest.TestCase):
    def test_a_sources_checked_recipe_is_the_one_every_installed_scheduler_computes(self) -> None:
        # Schedulers recompute checked recipes with their own code after restart; changing this
        # identity re-registers open gates with a different context and strands them as
        # "needs-source-reauthorization".
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            request = reuse.Request("app-notes", root / "target/seeddesk-checked-tests/app-notes",
                                    (root / "apps/notes/Cargo.toml",),
                                    {"kind": "invocations", "record": "app-notes", "app": "notes"})
            self.assertEqual(reuse.recipe(root, request, HOST)[0],
                             "f4f1ec1c9ca9c507435261810e12accdea007b46697e3e6a9b8bec0aa2083b25")

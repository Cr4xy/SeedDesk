from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import focused_vm_revision as revision
import atomic_file
from directory_watch import wait_until


class FocusedRevisionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "chat"
        self.root.mkdir()
        self.git("init", "-q", "-b", "chat")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        (self.root / "scripts").mkdir()
        (self.root / "tests/vm").mkdir(parents=True)
        copy_gate_scripts(
            self.root, "test-vm.sh",
            stand_ins=("build-vm-runtime.sh", "run-vm-layer.sh", "release-builds.py", "host_storage.py"),
        )
        # Fake case artifacts own no guest overlays for the real VM janitor.
        # Imported, the stand-in answers with the real cache location.
        atomic_file.write_text(
            self.root / "scripts/host_storage.py",
            "import importlib.util, sys\n"
            "if __name__ == '__main__':\n"
            "    assert sys.argv[1:] == ['clean-vm']\n"
            "else:\n"
            f"    spec = importlib.util.spec_from_file_location('real_host_storage', {str(ROOT / 'scripts/host_storage.py')!r})\n"
            "    real = sys.modules['real_host_storage'] = importlib.util.module_from_spec(spec)\n"
            "    spec.loader.exec_module(real)\n"
            "    vm_cache_directory = real.vm_cache_directory\n")
        # The runtime builder below is a stand-in; its declared executables
        # still pass through the real per-worktree reuse check on every run.
        atomic_file.write_text(self.root / "scripts/release-builds.py",
            "RELEASE_ARTIFACTS = ('fixture-runtime',)\n")
        atomic_file.write_text(self.root / ".gitignore", "/.artifacts/\n/target/\n/tests/vm/artifacts/\n/tests/vm/cache/\n__pycache__/\n")
        (self.root / "tests/vm/cache").mkdir()
        atomic_file.write_bytes(self.root / "tests/vm/cache/retained-image", b"shared image fixture")
        atomic_file.write_text(self.root / "tests/vm/vm_case_applications.py",
            "import sys\nassert sys.argv[1:] == ['--mode', 'desktop', '--case', 'sshfs']\n"
            "print('file-explorer seedterm')\n")
        (self.root / "tests/vm/vm_acceptance").mkdir()
        atomic_file.write_text(self.root / "tests/vm/vm_acceptance/file_ops_probe.py",
            "import sys\nassert sys.argv[1:] == ['desktop', 'sshfs']\n")
        build = self.root / "scripts/build-vm-runtime.sh"
        atomic_file.write_text(build, "#!/bin/sh\nset -eu\n"
                         "test \"$1\" = \"$(git rev-parse HEAD)\"\n"
                         "test \"$2\" = 'file-explorer seedterm'\n"
                         "test -z \"$(git status --porcelain)\"\n"
                         "test \"$(readlink tests/vm/cache)\" = \"$EXPECTED_VM_CACHE\"\n"
                         "test \"$(cat tests/vm/cache/retained-image)\" = 'shared image fixture'\n"
                         "if [ -f target/revision ]; then test \"$(cat target/revision)\" = \"$1\"; fi\n"
                         "printf '%s\\n' \"$1\" >target/revision\n"  # atomic-write: exempt read only by a later run of this stand-in build
                         "mkdir -p target/release .artifacts/fault-target/release\n"
                         "for output in target/release/fixture-runtime target/release/Xwayland "
                         ".artifacts/fault-target/release/fixture-runtime; do\n"
                         "  printf '#!/bin/sh\\nexit 0\\n' >\"$output\"\n"  # atomic-write: exempt stand-in executables, read only after the build exited
                         "  chmod +x \"$output\"\ndone\n"
                         "mkdir -p tests/vm/artifacts\n"
                         "printf '%s\\n' \"$1\" >tests/vm/artifacts/build-commit\n")  # atomic-write: exempt the test reads it after test-vm.sh returned
        build.chmod(0o755)
        layer = self.root / "scripts/run-vm-layer.sh"
        atomic_file.write_text(layer, "#!/bin/sh\nset -eu\n"
                         "printf '%s\\n' \"$@\" >tests/vm/artifacts/arguments\n"  # atomic-write: exempt the test reads it after test-vm.sh returned
                         "cat behavior\n"
                         "cp behavior tests/vm/artifacts/behavior\n"
                         "for report in vm-margins vm-observations vm-repetitions performance/vm vm-case-chains; do\n"
                         "  mkdir -p .artifacts/\"$report\"\n"
                         "  cp behavior .artifacts/\"$report\"/evidence\n"
                         "done\n"
                         "if [ -n \"${PROBE_FD:-}\" ]; then cat /proc/self/fd/\"$PROBE_FD\"; fi\n"
                         "if [ \"$(cat behavior)\" = fail ]; then exit 23; fi\n"
                         "if [ \"$(cat behavior)\" = wait ]; then\n"
                         "  touch tests/vm/artifacts/started\n  sleep infinity &\n"
                         "  echo $! >tests/vm/artifacts/child.new\n"
                         "  mv -- tests/vm/artifacts/child.new tests/vm/artifacts/child\n  wait\nfi\n")
        layer.chmod(0o755)
        atomic_file.write_text(self.root / "behavior", "base\n")
        self.git("add", ".")
        self.git("commit", "-qm", "base case")
        self.base = self.git("rev-parse", "HEAD")
        atomic_file.write_text(self.root / "behavior", "candidate\n")
        self.git("commit", "-qam", "candidate case")
        self.head = self.git("rev-parse", "HEAD")
        atomic_file.write_text(self.root / "behavior", "staged\n")
        self.git("add", "behavior")
        atomic_file.write_text(self.root / "behavior", "unstaged\n")
        atomic_file.write_bytes(self.root / "untracked", b"untracked\x00bytes")
        self.environment = {
            "PATH": os.environ["PATH"], "HOME": self.temporary.name,
            "SEEDDESK_MUTATOR_WORKTREE": str(self.root),
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
            "SEEDDESK_ISOLATED_VALIDATION": "1",
            "SEEDDESK_JOB_ID": "focused-vm-revision-fixture",
            "VM_MODE": "desktop", "VM_CASE": "sshfs",
            "EXPECTED_VM_CACHE": str(self.root / "tests/vm/cache"),
        }

    def git(self, *args):
        return revision.git(self.root, *args)

    def snapshot(self):
        # Generated diagnostic evidence is expected; all existing source,
        # untracked bytes, the raw index, HEAD and refs must stay identical.
        return {str(path.relative_to(self.root)): (path.read_bytes(), path.stat().st_mode)
                for path in self.root.rglob("*") if path.is_file()
                and ".artifacts" not in path.relative_to(self.root).parts}

    def command(self, commit, **extra):
        return subprocess.run(["/bin/sh", "scripts/test-vm.sh"], cwd=self.root,
                              env={**self.environment, "VM_REVISION": commit, **extra},
                              text=True, capture_output=True)

    def results(self):
        return sorted((self.root / revision.STORE).glob("*/run-*/result.json"))

    def test_two_revisions_keep_separate_evidence_and_every_caller_byte(self):
        before = self.snapshot()
        for commit, behavior in ((self.base, "base"), (self.head, "candidate"), (self.base, "base")):
            result = self.command(commit, VM_REPEAT="2", VM_PROFILE="narrow")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(before, self.snapshot())
            paths = [p for p in self.results() if p.parent.parent.name == commit]
            for path in paths:
                record = json.loads(path.read_text())
                self.assertEqual(record["source_commit"], commit)
                self.assertEqual(record["status"], "passed")
                self.assertFalse(record["accepted"])
                self.assertEqual(record["selection"]["VM_REPEAT"], "2")
                self.assertFalse((path.parent / "source").exists())
                artifacts = path.parent / "artifacts"
                self.assertEqual((artifacts / "behavior").read_text(), behavior + "\n")
                self.assertEqual((artifacts / "build-commit").read_text(), commit + "\n")
                for report in ("vm-margins", "vm-observations", "vm-repetitions", "performance/vm", "vm-case-chains"):
                    evidence = path.parent / "measurements" / report / "evidence"
                    self.assertEqual(evidence.read_text(), behavior + "\n")
                args = (artifacts / "arguments").read_text().splitlines()
                self.assertIn("--case", args)
                self.assertIn("sshfs", args)
                self.assertIn("--repeat", args)
        self.assertEqual(len(self.results()), 3)

    def test_the_revision_links_to_the_cache_the_build_sandbox_shows(self):
        # A chat's build sandbox shows the shared cache at canonical's own
        # path and names it; its worktree holds none.
        shared = Path(self.temporary.name) / "canonical-cache"
        shared.mkdir()
        atomic_file.write_bytes(shared / "retained-image", b"shared image fixture")
        (self.root / "tests/vm/cache/retained-image").unlink()
        (self.root / "tests/vm/cache").rmdir()
        result = self.command(self.head, SEEDDESK_VALIDATION_VM_CACHE=str(shared),
                              EXPECTED_VM_CACHE=str(shared))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((self.root / "tests/vm/cache").exists())

    def test_outside_a_job_the_revision_runs_on_sdscheduler_at_its_commit(self):
        # When SDScheduler serves the repo outside an active job, it runs the revision at the exact
        # commit without touching caller files and returns evidence to the run directory.
        placed = Path(self.temporary.name) / "placed.json"
        served = Path(self.temporary.name) / "scheduler.socket"
        listening = socket.socket(socket.AF_UNIX)
        self.addCleanup(listening.close)
        listening.bind(str(served))
        atomic_file.write_text(self.root / "scripts/sdscheduler_client.py",
            "import json, os, pathlib, sys\n"
            "def socket_path(root=None, env=None):\n    return pathlib.Path(os.environ['SDSCHEDULER_SOCKET'])\n"
            "if __name__ == '__main__':\n"
            "    arguments = sys.argv[1:]\n"
            "    evidence = os.path.join(arguments[arguments.index('--export-dir') + 1], '.artifacts', 'vm-margins')\n"
            "    os.makedirs(evidence)\n"
            "    open(os.path.join(evidence, 'evidence'), 'w').write('exported\\n')\n"  # atomic-write: exempt the test reads it after the run returned
            "    record = {'arguments': arguments, 'cwd': os.getcwd(), 'revision': os.environ.get('VM_REVISION'),\n"
            "              'git': sorted(name for name in os.environ if name.startswith('GIT_'))}\n"
            f"    open({str(placed)!r}, 'w').write(json.dumps(record))\n"  # atomic-write: exempt the test reads it after the run returned
            "    sys.exit(int(os.environ.get('PLACED_EXIT', '0')))\n")
        environment = dict(self.environment)
        environment.pop("SEEDDESK_JOB_ID")
        before = self.snapshot()
        for exit_code, status in ((0, "passed"), (23, "failed")):
            with self.subTest(status=status):
                result = subprocess.run(
                    ["/bin/sh", "scripts/test-vm.sh"], cwd=self.root,
                    env={**environment, "VM_REVISION": self.base, "VM_REPEAT": "2",
                         "SDSCHEDULER_SOCKET": str(served),
                         "GIT_DIR": "/elsewhere", "PLACED_EXIT": str(exit_code)},
                    text=True, capture_output=True)
                self.assertEqual(result.returncode, exit_code, result.stdout + result.stderr)
                self.assertEqual(before, self.snapshot())
                path = max(self.results(), key=lambda path: path.stat().st_mtime_ns)
                record = json.loads(path.read_text())
                self.assertEqual((record["source_commit"], record["status"], record["exit_code"]),
                                 (self.base, status, exit_code))
                self.assertFalse((path.parent / "source").exists())
                self.assertEqual(list((self.root / revision.STORE).glob("*/build")), [])
                self.assertEqual((path.parent / ".artifacts/vm-margins/evidence").read_text(), "exported\n")
                run = json.loads(placed.read_text())
                self.assertEqual((run["cwd"], run["revision"], run["git"]), (str(self.root.resolve()), None, []))
                arguments = run["arguments"]
                self.assertEqual(arguments[0], "run")
                self.assertEqual(arguments[-2:], ["--", "./scripts/test-vm.sh"])
                for option, value in (("--root", str(self.root.resolve())), ("--commit", self.base),
                                      ("--kind", "vm"), ("--label", "test-vm-desktop"),
                                      ("--export-dir", str(path.parent.resolve()))):
                    self.assertEqual(arguments[arguments.index(option) + 1], value)
                self.assertIn("--export-evidence", arguments)
                passed = {arguments[i + 1] for i, argument in enumerate(arguments) if argument == "--pass-env"}
                self.assertEqual(passed, set(revision.SELECTION))
                placed.unlink()

    def test_local_refs_and_parents_resolve_but_external_and_dangling_commits_do_not(self):
        self.assertEqual(revision.resolve(self.root, "HEAD^"), self.base)
        self.git("update-ref", "refs/heads/integration", self.base)
        self.assertEqual(revision.resolve(self.root, "integration"), self.base)
        dangling = self.git("commit-tree", self.git("rev-parse", "HEAD^{tree}"), "-m", "dangling")
        for value in (dangling, "1" * 40, "/tmp/elsewhere", "https://example.invalid/repo", "--all", "HEAD\nHEAD"):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "reachable in this repository"):
                revision.resolve(self.root, value)
        self.assertFalse((self.root / revision.STORE).exists())

    def test_failed_case_preserves_its_exit_status_artifacts_and_dirty_caller(self):
        atomic_file.write_text(self.root / "behavior", "fail\n")
        self.git("commit", "-qam", "failing case")
        commit = self.git("rev-parse", "HEAD")
        before = self.snapshot()
        result = self.command(commit)
        self.assertEqual(result.returncode, 23, result.stdout + result.stderr)
        self.assertEqual(before, self.snapshot())
        record = json.loads(self.results()[0].read_text())
        self.assertEqual(record["status"], "failed")
        self.assertEqual(record["exit_code"], 23)
        self.assertTrue((self.results()[0].parent / "artifacts/arguments").is_file())

    def test_outer_handoff_pins_the_revision_and_cleans_the_request(self):
        client = Path(self.temporary.name) / "client"
        atomic_file.write_text(client, "#!/bin/sh\nset -eu\n"
                          "test \"$1\" = --seeddesk-mutator-test-vm-client\n"
                          "test \"$2\" = desktop\n"
                          "unset VM_REVISION VM_CASE VM_REPEAT VM_PROFILE\n"
                          "unset SEEDDESK_MUTATOR_BUILD_SOCKET SEEDDESK_MUTATOR_BUILD_CREDENTIAL SEEDDESK_MUTATOR_BUILD_CLIENT\n"
                          "export SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE=1 SEEDDESK_ISOLATED_VALIDATION=1 "
                          "SEEDDESK_JOB_ID=focused-vm-revision-fixture\n"
                          "exec /bin/sh scripts/test-vm.sh\n")
        client.chmod(0o755)
        environment = {**self.environment, "VM_REVISION": "HEAD^", "VM_REPEAT": "2",
                       "VM_PROFILE": "narrow", "SEEDDESK_MUTATOR_BUILD_SOCKET": "/unused",
                       "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "fixture",
                       "SEEDDESK_MUTATOR_BUILD_CLIENT": str(client)}
        environment.pop("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE")
        environment.pop("SEEDDESK_ISOLATED_VALIDATION")
        before = self.snapshot()
        result = subprocess.run(["/bin/sh", "scripts/test-vm.sh"], cwd=self.root,
                                env=environment, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(before, self.snapshot())
        record = json.loads(self.results()[0].read_text())
        self.assertEqual(record["source_commit"], self.base)
        self.assertEqual(record["selection"]["VM_PROFILE"], "narrow")
        self.assertFalse((self.root / ".artifacts/focused-vm-selection/request").exists())

    def test_interrupted_checkout_is_retired_before_the_next_run(self):
        directory = self.root / revision.STORE / self.base / ("run-" + "a" * 32)
        directory.mkdir(parents=True)
        revision.prepare(self.root, directory / "source", self.base)
        artifacts = directory / "source/tests/vm/artifacts"
        artifacts.mkdir()
        atomic_file.write_text(artifacts / "interrupted-evidence", "retain this")
        revision.save_result(directory, {"status": "running", "source_commit": self.base, "accepted": False})
        retired = directory.with_name("run-" + "b" * 32)
        retired.mkdir()
        revision.save_result(retired, {"status": "running", "source_commit": self.base, "accepted": False})
        result = self.command(self.head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(json.loads((directory / "result.json").read_text())["status"], "interrupted")
        self.assertEqual((directory / "artifacts/interrupted-evidence").read_text(), "retain this")
        self.assertFalse((directory / "source").exists())
        self.assertEqual(json.loads((retired / "result.json").read_text())["status"], "interrupted")

    def test_refused_source_and_non_broker_call_build_nothing(self):
        (self.root / "escape").symlink_to("/tmp")
        self.git("add", "escape")
        self.git("commit", "-qm", "unsupported source")
        result = self.command("HEAD")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("unsupported source entry", result.stderr)
        self.assertEqual(list((self.root / revision.STORE).glob("*/build")), [])
        result = subprocess.run([sys.executable, "scripts/focused_vm_revision.py", "run", self.base],
                                cwd=self.root, env={"PATH": os.environ["PATH"]}, capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("isolated focused VM broker", result.stderr)

    def test_historical_harness_cannot_silently_drop_a_newer_selector(self):
        frontend = self.root / "scripts/test-vm.sh"
        atomic_file.write_text(frontend, 'test "$VM_MODE" = desktop\ntest "$VM_CASE" = sshfs\n')
        self.git("add", "scripts/test-vm.sh")
        self.git("commit", "-qm", "harness predating repetitions")
        atomic_file.write_bytes(frontend, (ROOT / "scripts/test-vm.sh").read_bytes())
        before = self.snapshot()
        result = self.command("HEAD", VM_REPEAT="2")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("does not support VM_REPEAT", result.stderr)
        self.assertEqual(list((self.root / revision.STORE).glob("*/build")), [])
        self.assertEqual(before, self.snapshot())

        result = self.command("HEAD", VM_KEEP_GOING="1")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("does not support VM_KEEP_GOING", result.stderr)
        self.assertEqual(before, self.snapshot())

    def test_keep_going_reaches_the_revision_and_its_case_record_is_retained(self):
        result = self.command(self.head, VM_KEEP_GOING="1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        path = self.results()[0]
        record = json.loads(path.read_text())
        self.assertFalse(record["accepted"])
        self.assertEqual(record["selection"]["VM_KEEP_GOING"], "1")
        self.assertIn("--keep-going", (path.parent / "artifacts/arguments").read_text().splitlines())
        self.assertTrue((path.parent / "measurements/vm-case-chains/evidence").is_file())

    def test_inherited_descriptor_survives_the_driver_and_its_case(self):
        with tempfile.TemporaryFile() as descriptor:
            descriptor.write(b"inherited-fixture-descriptor\n")
            descriptor.seek(0)
            result = subprocess.run(["/bin/sh", "scripts/test-vm.sh"], cwd=self.root,
                                    env={**self.environment, "VM_REVISION": self.base,
                                         "PROBE_FD": str(descriptor.fileno())},
                                    pass_fds=(descriptor.fileno(),), capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("inherited-fixture-descriptor", result.stdout)

    def test_cancellation_reaps_the_case_and_retains_its_evidence(self):
        atomic_file.write_text(self.root / "behavior", "wait\n")
        self.git("commit", "-qam", "waiting case")
        with tempfile.TemporaryFile() as output:
            child = subprocess.Popen(["/bin/sh", "scripts/test-vm.sh"], cwd=self.root,
                                     env={**self.environment, "VM_REVISION": "HEAD"},
                                     stdout=output, stderr=subprocess.STDOUT)
            try:
                store = self.root / revision.STORE

                def started():
                    self.assertIsNone(child.poll())
                    return list(store.glob("*/run-*/source/tests/vm/artifacts/child"))

                wait_until(started, seconds=30, what="the waiting case starting its child",
                           watching=(store,), recursive=True, exits=(child.pid,))
                child.send_signal(signal.SIGTERM)
                self.assertEqual(child.wait(timeout=30), 143)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
        path = self.results()[0]
        self.assertEqual(json.loads(path.read_text())["status"], "cancelled")
        pid = int((path.parent / "artifacts/child").read_text())
        self.assertFalse(Path(f"/proc/{pid}").exists())
        self.assertFalse((path.parent / "source").exists())


class SourceFingerprintListingTests(unittest.TestCase):

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for arguments in (["init", "-q", "-b", "main"], ["config", "user.name", "Fixture"],
                          ["config", "user.email", "fixture@example.invalid"]):
            subprocess.run(["git", "-C", str(self.root), *arguments], check=True)
        (self.root / "scripts").mkdir()
        atomic_file.write_bytes(self.root / "scripts/source-fingerprint.sh",
            (ROOT / "scripts/source-fingerprint.sh").read_bytes())
        atomic_file.write_text(self.root / ".gitignore", "/target/\n/crates/apps/*/target/\n/private/\n")
        atomic_file.write_text(self.root / "tracked.txt", "source\n")
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)
        subprocess.run(["git", "-C", str(self.root), "commit", "-q", "-m", "fixture"], check=True)

    def fingerprint(self) -> str:
        return subprocess.run(["sh", "scripts/source-fingerprint.sh", "--print"], cwd=self.root,
                              check=True, capture_output=True, text=True).stdout.strip()

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, text)

    def test_ignored_files_are_not_source_and_untracked_files_are(self):
        before = self.fingerprint()
        # Build directories, the shared app crates' included: their contents
        # were hashed on every call, 0.87 GiB of them, ten seconds a VM run.
        self.write("target/release/seeddesk", "binary")
        self.write("crates/apps/seeddesk-app-commons/target/debug/output", "object")
        self.write("private/settings.txt", "one")
        self.assertEqual(self.fingerprint(), before, "an ignored file changed the source identity")
        self.write("private/settings.txt", "two")
        self.assertEqual(self.fingerprint(), before, "an ignored file changed the source identity")
        self.write("notes.txt", "one")
        with_untracked = self.fingerprint()
        self.assertNotEqual(with_untracked, before)
        self.write("notes.txt", "two")
        self.assertNotEqual(self.fingerprint(), with_untracked, "an untracked file's content no longer counted")

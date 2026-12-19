"""Runs test jobs in temporary checkouts using fake executables that speak libtest's listing/JSON
protocol so scripts/rust_test_runtime.py and its gate-progress observer count them as real tests.
"""

from __future__ import annotations

import contextlib
from contextlib import ExitStack
import errno
import io
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
from process_scope import descendant_scope, subreaper  # noqa: E402
import test_job_apps  # noqa: E402
import test_job_model  # noqa: E402
import gate_plan  # noqa: E402
import test_job_runner  # noqa: E402
import test_job_rust  # noqa: E402
import test_jobs  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from pool_host_stand_in import StandInSDScheduler, own_admission  # noqa: E402
import atomic_file
import component_store  # noqa: E402
import only_suggestions  # noqa: E402
import persistent_test_filesystem as persistent_fs  # noqa: E402
from lock_context import LockMode, LockPurpose, held_flock
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    clean_environ,
    commit_all,
    patch_attrs,
    read_json,
    temp_dir,
    write_file,
    write_files,
    write_job_definitions,
    write_json,
    write_script,
)

PYTHON = "/usr/bin/python3"
ADMITTED_ENV = "SEEDDESK_TEST_WORKER_CPUS"
LEASE_ENV = "SEEDDESK_TEST_WORKER_LEASE"
BACKGROUND_WORK_SOCKET_ENV = "SEEDDESK_BACKGROUND_WORK_SOCKET"
JOB_CGROUP_ENV = "SEEDDESK_TEST_WORKER_CGROUP"
JOB_TEST_CGROUP_ENV = "SEEDDESK_TEST_JOB_CGROUP"
MUTATOR_BRANCH_ENV = "SEEDDESK_MUTATOR_BRANCH"


def job(identifier: str, kind: str, command: str, **fields) -> test_job_model.Job:
    return test_job_model.Job(identifier, kind, command, f"The {identifier} fixture.", **fields)


class Checkout:

    def __init__(self, directory: Path):
        repo = FixtureRepo(
            directory, user_name="Test Jobs", gitignore="/.artifacts/\n/target/\n",
            commit_message="initial", allow_empty=False,
        )
        self.root = repo.root
        self.head = repo.base


class RunnerTestCase(unittest.TestCase):
    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(subreaper())
        stack.enter_context(descendant_scope())
        self.checkout = Checkout(temp_dir(self))
        self.root = self.checkout.root
        # A terminal SeedDesk started offers its background group: no job
        # here enrolls through the real controller or makes a real cgroup.
        stack.enter_context(mock.patch.dict(os.environ))
        for name in (BACKGROUND_WORK_SOCKET_ENV, JOB_CGROUP_ENV):
            os.environ.pop(name, None)
        self.environment = {name: value for name, value in os.environ.items()
                            if name not in test_job_runner.STRIPPED_ENVIRONMENT}

    def run_job(self, job_, **kwargs) -> test_job_runner.JobResult:
        return test_job_runner.run_job(self.root, job_, environment=kwargs.pop("environment", self.environment),
                                       **kwargs)

    def run_ok(self, job_, **kwargs) -> test_job_runner.JobResult:
        result = self.run_job(job_, **kwargs)
        self.assertTrue(result.passed, result.message)
        return result

    @staticmethod
    def job_log(result: test_job_runner.JobResult) -> str:
        return (result.output_directory / test_job_runner.LOG_NAME).read_text()

    def py_suite(self, modules: dict[str, str], *patterns: str) -> str:
        write_files(self.root / "suite", {name: textwrap.dedent(source) for name, source in modules.items()})
        pattern_args = "".join(f" --pattern {pattern}" for pattern in patterns)
        return (f"{PYTHON} -B {shlex.quote(os.fspath(ROOT / 'scripts/checkpoint_unittest.py'))} "
                f"--start-directory suite{pattern_args}")


class SharedTestContextTests(RunnerTestCase):
    def test_dev_bearing_shared_build_records_its_own_context_without_claiming_app_graphs(self):
        manifest = self.root / "crates/apps/fixture-kit/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        atomic_file.write_text(manifest, '[package]\nname="fixture-kit"\nversion="0.1.0"\n'
                               '[workspace]\n[dev-dependencies]\nhelper="1"\n')
        request = test_job_rust.shared_request(self.root, "shared-fixture", "fixture-kit")
        self.assertEqual(request.manifests, (manifest,))
        self.assertEqual(request.document["test_context"], "package-workspace")
        self.assertNotIn("apps", request.document)
        executable = {"package": "fixture-kit", "manifest_path": os.fspath(manifest), "kind": "lib",
                      "name": "fixture_kit", "executable": os.fspath(request.target / "fixture-kit")}
        compilation = test_job_rust.Compilation(0, [], [executable], set(),
                                               test_job_rust.reuse.Compiled(os.fspath(manifest.parent)))
        with mock.patch.object(test_job_rust.reuse.Session, "run", side_effect=lambda compile: compile(None).status), \
                mock.patch.object(test_job_rust, "compile_tests", return_value=compilation) as compile:
            self.assertEqual(test_job_rust.build_shared(self.root, "shared-fixture", "fixture-kit"), 0)
        compile.assert_called_once()
        self.assertIn(os.fspath(manifest), compile.call_args.args[1])
        self.assertEqual(compile.call_args.args[3], ["-p", "fixture-kit"])
        self.assertEqual(compile.call_args.args[6], manifest.parent)
        record = test_job_rust.read_record(self.root, "shared-fixture")
        self.assertEqual(record["test_context"], "package-workspace")
        self.assertEqual(record["graphs"][0]["apps"], [])
        self.assertEqual(record["test_manifest"], "crates/apps/fixture-kit/Cargo.toml")
        # A feature-gated extension's standalone scope must actually compile
        # all of its HTTP/OAuth tests rather than record an empty default build.
        with mock.patch.object(test_job_rust.reuse.Session, "run", side_effect=lambda compile: compile(None).status), \
                mock.patch.object(test_job_rust, "compile_tests", return_value=compilation) as compile:
            self.assertEqual(test_job_rust.build_shared(self.root, "shared-fixture", "fixture-kit", True), 0)
        self.assertEqual(compile.call_args.args[3], ["-p", "fixture-kit", "--all-features"])


class RunJobTests(RunnerTestCase):
    def test_explicit_noninheritable_descriptors_reach_every_job_kind(self):
        source = self.root / "descriptor-fixture"
        atomic_file.write_bytes(source, b"owned descriptor bytes")
        descriptor = os.open(source, os.O_RDONLY | os.O_CLOEXEC)
        try:
            self.assertFalse(os.get_inheritable(descriptor))
            script = "import os; print(os.pread(int(os.environ['FIXTURE_FD']), 64, 0).decode())"
            command = PYTHON + " -I -c " + shlex.quote(script)
            for kind in ("build", "check", "tests", "vm"):
                with self.subTest(kind=kind):
                    result = self.run_job(job("descriptor-" + kind, kind, command),
                        environment={**self.environment, "FIXTURE_FD": str(descriptor)}, pass_fds=(descriptor,))
                    self.assertEqual(result.exit_status, 0)
                    self.assertIn("owned descriptor bytes", (result.output_directory / test_job_runner.LOG_NAME).read_text())
            self.assertFalse(os.get_inheritable(descriptor), "the caller still owns its original descriptor flags")
        finally:
            os.close(descriptor)

    def test_explicit_test_descriptors_preserve_inherited_and_filesystem_custody(self):
        paths = [self.root / "inherited-fixture", self.root / "explicit-fixture"]
        for path, data in zip(paths, (b"inherited ", b"explicit")):
            atomic_file.write_bytes(path, data)
        descriptors = [os.open(path, os.O_RDONLY | os.O_CLOEXEC) for path in paths]
        try:
            os.set_inheritable(descriptors[0], True)
            script = ("import os,stat; "
                "assert stat.S_ISDIR(os.fstat(int(os.environ['SEEDDESK_TEST_FILESYSTEM_ROOT_FD'])).st_mode); "
                "print(''.join(os.pread(int(os.environ[key]),64,0).decode() for key in ('INHERITED_FD','EXPLICIT_FD')))")
            result = self.run_job(job("descriptor-union", "tests", PYTHON + " -I -c " + shlex.quote(script)),
                environment={**self.environment, "INHERITED_FD": str(descriptors[0]), "EXPLICIT_FD": str(descriptors[1])},
                pass_fds=(descriptors[1],))
            self.assertEqual(result.exit_status, 0)
            self.assertIn("inherited explicit", (result.output_directory / test_job_runner.LOG_NAME).read_text())
        finally:
            for descriptor in descriptors:
                os.close(descriptor)

    def test_absent_explicit_descriptors_preserve_the_existing_build_inheritance(self):
        with mock.patch.object(test_job_runner, "supervise", wraps=test_job_runner.supervise) as execution:
            result = self.run_job(job("legacy-descriptors", "build", "true"))
        self.assertTrue(result.passed)
        self.assertIsNone(execution.call_args.kwargs["pass_fds"])

    def test_persistent_filesystem_job_custody_is_inherited_and_cleaned_after_failure(self):
        script = """import os
import subprocess, sys
fd = int(os.environ['SEEDDESK_TEST_FILESYSTEM_ROOT_FD'])
root = os.readlink('/proc/self/fd/' + str(fd))
print('custody=' + root, flush=True)
assert os.fstat(fd).st_mode & 0o7777 == 0o700
os.mkdir('owned', dir_fd=fd)
child = subprocess.Popen([sys.executable, '-I', '-c', 'import signal; signal.pause()'], start_new_session=True)
stat = open('/proc/' + str(child.pid) + '/stat').read().rsplit(')', 1)[1].split()
print('descendant=' + str(child.pid) + ':' + stat[19], flush=True)
raise SystemExit(3)
"""
        result = self.run_job(job("filesystem-fixture", "tests", PYTHON + " -I -c " + shlex.quote(script)))
        self.assertEqual(result.exit_status, 3)
        log = (result.output_directory / test_job_runner.LOG_NAME).read_text()
        root = Path(log.split('custody=', 1)[1].splitlines()[0])
        pid, birth = log.split('descendant=', 1)[1].splitlines()[0].split(':')
        process = Path('/proc') / pid / 'stat'
        if process.exists():
            self.assertNotEqual(process.read_text().rsplit(')', 1)[1].split()[19], birth,
                                "the owned detached descendant must end before cleanup")
        self.assertFalse(root.exists())
        self.assertEqual(list((self.root / '.artifacts/test-filesystems').iterdir()), [])

    def test_persistent_filesystem_protocol_allocates_once_and_carries_only_exact_custody(self):
        import array
        filesystems = persistent_fs.Filesystems(self.root, {})
        self.addCleanup(filesystems.close)
        first = persistent_fs.FixtureService(filesystems)
        second = persistent_fs.FixtureService(filesystems)
        self.addCleanup(first.close)
        self.addCleanup(second.close)
        self.assertEqual(filesystems.owned, [], "unused endpoints allocate nothing")
        # Model the kernel probe/copy here; the sealed Rust test exercises the
        # real detached mount transfer, namespace attachment and mountinfo.
        with mock.patch.object(persistent_fs, 'filesystem_type', return_value=0xEF53), \
                mock.patch.object(persistent_fs, 'detached_mount', side_effect=os.dup) as pin:
            for endpoint in (first, second):
                endpoint.child.send(persistent_fs.REQUEST)
                endpoint.serve()
                reply, control, flags, _ = endpoint.child.recvmsg(1024, socket.CMSG_SPACE(4))
                self.assertEqual((reply, flags), (b'ok', 0))
                received = array.array('i')
                received.frombytes(control[0][2])
                self.assertEqual(len(received), 1)
                try:
                    self.assertEqual(persistent_fs.identity(received[0]), endpoint.directory.identity)
                    self.assertEqual(os.fstat(received[0]).st_mode & 0o7777, 0o700)
                finally:
                    os.close(received[0])
            self.assertEqual(pin.call_args_list, [mock.call(first.directory.descriptor),
                                                  mock.call(second.directory.descriptor)])
        self.assertNotEqual(first.directory.identity, second.directory.identity)
        first.child.send(persistent_fs.REQUEST)
        first.serve()
        self.assertIn(b'repeated', first.child.recv(1024))
        second.child.send(b'/home/a-live-user')
        second.serve()
        self.assertIn(b'invalid', second.child.recv(1024))

    def test_persistent_filesystem_namespace_reopen_requires_exact_held_root(self):
        filesystems = persistent_fs.Filesystems(self.root, {})
        self.addCleanup(filesystems.close)
        held = persistent_fs.identity(filesystems.parent)
        filesystems.enter_namespace()
        self.assertEqual(persistent_fs.identity(filesystems.parent), held)
        self.assertFalse(os.get_inheritable(filesystems.parent))
        filesystems.parent_path.rename(self.root / 'original-allocations')
        filesystems.parent_path.mkdir(mode=0o700)
        with self.assertRaisesRegex(RuntimeError, 'changed at namespace entry'):
            filesystems.enter_namespace()
        self.assertEqual(persistent_fs.identity(filesystems.parent), held)
        self.assertTrue(filesystems.parent_path.is_dir(), "replacement gains no allocation/cleanup custody")

    def test_persistent_filesystem_custody_refuses_foreign_roots_and_cleanup_replacement(self):
        descriptor = os.open(self.root, persistent_fs.DIRECTORY_FLAGS)
        with self.assertRaisesRegex(RuntimeError, 'custody'):
            persistent_fs.Filesystems(self.root, {persistent_fs.ROOT_ENV: str(descriptor)})
        self.assertTrue(os.fstat(descriptor), "invalid provenance must not authorize closing a foreign descriptor")
        os.close(descriptor)
        parent = os.open(self.root, persistent_fs.DIRECTORY_FLAGS)
        owned = persistent_fs.OwnedDirectory(parent)
        os.close(parent)
        path = self.root / owned.name
        old = self.root / 'old-owned'
        path.rename(old)
        path.mkdir(mode=0o700)
        with self.assertRaisesRegex(RuntimeError, 'replaced'):
            owned.close()
        self.assertTrue(path.is_dir(), "a replacement never becomes cleanup custody")

    def test_persistent_filesystem_custody_rejects_aliases_without_closing_them(self):
        filesystems = persistent_fs.Filesystems(self.root, {})
        self.addCleanup(filesystems.close)
        root = persistent_fs.OwnedDirectory(filesystems.parent)
        self.addCleanup(root.close)
        os.set_inheritable(root.descriptor, True)
        with self.assertRaisesRegex(RuntimeError, 'aliases'):
            persistent_fs.consume_root(self.root, {
                persistent_fs.ROOT_ENV: str(root.descriptor),
                'OTHER_AUTHORITY_FD': str(root.descriptor),
            })
        self.assertEqual(persistent_fs.identity(root.descriptor), root.identity)
        os.set_inheritable(root.descriptor, False)

    def test_persistent_filesystem_custody_uses_execution_checkout_and_rejects_unrelated_allocations(self):
        filesystems = persistent_fs.Filesystems(self.root, {})
        self.addCleanup(filesystems.close)
        root = persistent_fs.OwnedDirectory(filesystems.parent)
        self.addCleanup(root.close)
        supplied = os.dup(root.descriptor)
        os.set_inheritable(supplied, True)
        environment = {persistent_fs.ROOT_ENV: str(supplied)}
        with mock.patch.object(Path, 'cwd', return_value=self.root):
            kept = persistent_fs.consume_root(Path('/runner-code-elsewhere'), environment)
        try:
            self.assertEqual(persistent_fs.identity(kept), root.identity)
            self.assertFalse(os.get_inheritable(kept))
            self.assertNotIn(persistent_fs.ROOT_ENV, environment)
        finally:
            os.close(kept)
        # Even an otherwise correctly named, owned allocation from another
        # checkout cannot become custody by naming its descriptor.
        supplied = os.dup(root.descriptor)
        os.set_inheritable(supplied, True)
        try:
            with mock.patch.object(Path, 'cwd', return_value=Path('/unrelated-execution')), \
                    self.assertRaisesRegex(RuntimeError, 'custody'):
                persistent_fs.consume_root(Path('/unrelated-runner'), {persistent_fs.ROOT_ENV: str(supplied)})
            self.assertEqual(persistent_fs.identity(supplied), root.identity)
        finally:
            os.close(supplied)

    def test_checkpoint_runner_withholds_persistent_filesystem_root_from_python_bodies(self):
        from gate_script_fixture import copy_gate_scripts
        copy_gate_scripts(self.root, 'scripts/checkpoint_unittest.py')
        tests = self.root / 'tests'
        tests.mkdir()
        atomic_file.write_text(tests / 'test_custody.py', '''import os, unittest
class Custody(unittest.TestCase):
    def test_root_is_absent(self):
        self.assertNotIn('SEEDDESK_TEST_FILESYSTEM_ROOT_FD', os.environ)
        expected = tuple(map(int, os.environ['CUSTODY_WITNESS'].split(':')))
        for name in os.listdir('/proc/self/fd'):
            try:
                metadata = os.fstat(int(name))
            except OSError:
                continue
            self.assertNotEqual((metadata.st_dev, metadata.st_ino), expected)
''')
        setup = '''import os, sys
fd = int(os.environ['SEEDDESK_TEST_FILESYSTEM_ROOT_FD'])
metadata = os.fstat(fd)
os.environ['CUSTODY_WITNESS'] = str(metadata.st_dev) + ':' + str(metadata.st_ino)
os.execv(sys.executable, [sys.executable, '-B', 'scripts/checkpoint_unittest.py', '--start-directory', 'tests'])
'''
        import test_capabilities
        # This synthetic one-test suite declares no device needs. Hand that
        # exact context to both runners instead of probing the live host
        # from the copied capability configuration.
        environment = {**self.environment, test_capabilities.CONTEXT_ENV:
                       json.dumps({'declaration': [], 'host_absent': {}})}
        result = self.run_job(job('python-filesystem-custody', 'tests', PYTHON + ' -c ' + shlex.quote(setup)),
                              environment=environment)
        self.assertTrue(result.passed, (result.output_directory / test_job_runner.LOG_NAME).read_text())

    def test_persistent_filesystem_resource_bounds_do_not_follow_symlinks(self):
        parent = os.open(self.root, persistent_fs.DIRECTORY_FLAGS)
        owned = persistent_fs.OwnedDirectory(parent)
        self.addCleanup(owned.close)
        os.close(parent)
        path = self.root / owned.name
        (path / 'outside').symlink_to(self.root, target_is_directory=True)
        owned.check()
        with atomic_file.replacing(path / 'too-large', 'wb') as output:
            output.truncate(persistent_fs.MAX_BYTES + 1)
        with self.assertRaisesRegex(RuntimeError, 'byte ceiling'):
            owned.check()
        (path / 'too-large').unlink()
        for number in range(persistent_fs.MAX_ENTRIES):
            (path / str(number)).touch()
        with self.assertRaisesRegex(RuntimeError, 'entry ceiling'):
            owned.check()

    def test_persistent_filesystem_readonly_nested_runtime_refuses_only_an_actual_request(self):
        with mock.patch.object(persistent_fs, 'Filesystems', side_effect=OSError(errno.EROFS, 'readonly')):
            unavailable = persistent_fs.runtime_filesystems(self.root, {})
            self.assertIsNone(unavailable.path)
            with self.assertRaisesRegex(RuntimeError, 'allocation is unavailable'):
                unavailable.allocate()
            with self.assertRaises(OSError):
                persistent_fs.runtime_filesystems(self.root, {persistent_fs.ROOT_ENV: '91'})

    def test_vm_diagnostics_require_explicit_runner_options(self):
        inherited = {**self.environment,
                     "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING": "1", "SEEDDESK_VM_RETAIN_FAILURES": "1", "VM_KEEP_GOING": "1"}
        fixture = job("vm-fixture", "vm", "true")
        plain = test_job_runner.job_environment(inherited, fixture, self.root, self.root)
        self.assertFalse(any(name in plain for name in (
                             "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING", "SEEDDESK_VM_RETAIN_FAILURES", "VM_KEEP_GOING")))
        diagnostic = test_job_runner.job_environment(inherited, fixture, self.root, self.root,
                                                     vm_keep_going=True, retain_vm_failures=True)
        self.assertEqual(diagnostic["SEEDDESK_VM_CASE_CHAIN_KEEP_GOING"], "1")
        self.assertEqual(diagnostic["SEEDDESK_VM_RETAIN_FAILURES"], "1")
        other = test_job_runner.job_environment(inherited, job("check", "check", "true"), self.root, self.root,
                                               vm_keep_going=True, retain_vm_failures=True)
        self.assertNotIn("SEEDDESK_VM_CASE_CHAIN_KEEP_GOING", other)

    def test_failed_app_map_is_explicit_and_only_reaches_diagnostic_runtime_and_vm_jobs(self):
        name = "SEEDDESK_VM_FAILED_APP_BUILDS"
        failures = json.dumps({"notepad": "build-app-notepad"})
        inherited = {**self.environment, name: failures}
        for fixture in (job("build-runtime", "build", "true"), job("build-runtime-fault", "build", "true"),
                        job("build-runtime-fault-mutator", "build", "true"),
                        job("vm-fixture", "vm", "true")):
            self.assertNotIn(name, test_job_runner.job_environment(inherited, fixture, self.root, self.root))
            environment = test_job_runner.job_environment(inherited, fixture, self.root, self.root,
                                                         vm_keep_going=True, diagnostic_app_failures_json=failures)
            self.assertEqual(json.loads(environment[name]), {"notepad": "build-app-notepad"})
        for fixture in (job("other", "build", "true"), job("vm-fixture", "vm", "true")):
            with self.assertRaises(test_job_runner.RunnerError):
                test_job_runner.job_environment(inherited, fixture, self.root, self.root,
                                                diagnostic_app_failures_json=failures)
        with self.assertRaises(ValueError):
            test_job_runner.job_environment(inherited, job("build-runtime", "build", "true"), self.root, self.root,
                                            diagnostic_app_failures_json='{"../escape":"build-app-broken"}')

    def test_external_records_are_never_pruned_and_leave_ordinary_records_alone(self) -> None:
        fixture = job("retained", "check", "true")
        ordinary = [test_job_runner.run_directory(self.root, fixture) for _ in range(8)]
        records = self.root / "release records"
        kept = []
        for _ in range(7):
            output = test_job_runner.run_directory(self.root, fixture, records_directory=records)
            self.run_ok(fixture, output=output)
            kept.append(output)
        self.assertTrue(all((path / "result.json").is_file() for path in kept))
        self.assertTrue(all(path.is_dir() for path in ordinary), "external runs must not prune ordinary ones")
        self.assertEqual(len(list((records / "jobs/retained").iterdir())), 7)

    def test_a_passing_job_keeps_its_log_and_result_and_its_scratch_goes_away(self) -> None:
        result = self.run_ok(job("check-fixture", "check", textwrap.dedent("""\
            echo "cwd=$PWD"
            echo "tmp=${TMPDIR-unset}"
            echo "scratch=$SEEDDESK_JOB_SCRATCH_DIRECTORY"
            echo "job=$SEEDDESK_JOB_ID"
            echo made > "$SEEDDESK_JOB_SCRATCH_DIRECTORY/marker"  # atomic-write: exempt never read; only the scratch directory's removal is tested
            echo "to stderr" >&2
        """)), environment={**self.environment, "TMPDIR": "/tmp"})
        self.assertEqual(result.exit_status, 0)
        self.assertIsNone(result.executed)
        log = self.job_log(result)
        self.assertIn(f"cwd={self.root}", log)
        self.assertIn("job=check-fixture", log)
        self.assertIn("to stderr", log)
        # The job's temporaries stay where the gate's test lanes always put
        # them; fixtures size Unix socket paths against that short directory.
        self.assertIn("tmp=/tmp\n", log)
        scratch = log.split("scratch=", 1)[1].split("\n", 1)[0]
        self.assertTrue(scratch.startswith("/"), log)
        self.assertFalse(Path(scratch).exists())
        self.assertEqual(result.output_directory.parent, self.root / test_job_runner.RUNS_DIRECTORY / "check-fixture")
        stored = read_json(result.output_directory / test_job_runner.RESULT_NAME)
        self.assertEqual((stored["job"], stored["passed"], stored["exit_status"]), ("check-fixture", True, 0))

    def test_the_guests_a_vm_harness_recorded_travel_in_the_result_and_never_change_it(self) -> None:
        good = {"mode": "full", "cases": ["idle-lock"], "incarnation": 1,
                "drives": [{"drive": "virtio0", "written_bytes": 4096, "flush_operations": 2}]}
        exited = {"mode": "full", "cases": ["idle-lock"], "incarnation": 2, "drives": None,
                  "unobserved": "exited"}
        lines = [json.dumps(good), "not json", json.dumps({"mode": "/etc", "cases": [], "drives": []}),
                 json.dumps(exited)]
        script = "".join(f"echo '{line}' >> \"$SEEDDESK_JOB_OUTPUT_DIRECTORY/vm-runs.jsonl\"\n"  # atomic-write: exempt the runner reads it only after the job command exited
                         for line in lines)
        result = self.run_job(job("check-fixture", "check", script + "exit 3"))
        self.assertFalse(result.passed, "what a guest wrote never changes the verdict")
        self.assertEqual(result.vm_runs, (good, exited))
        self.assertEqual(result.vm_runs_dropped, 2, "a line that is no run is counted, not kept")
        stored = test_job_runner.read_result(result.output_directory)
        self.assertEqual((stored.vm_runs, stored.vm_runs_dropped), (result.vm_runs, 2),
                         "the result file carries the runs to the gate unchanged")
        with mock.patch("check_observation.MAX_VM_RUNS", 1):
            kept = test_job_runner.read_vm_runs(result.output_directory)
        self.assertEqual((kept["vm_runs"], kept["vm_runs_dropped"]), ((good,), 3))
        quiet = self.run_job(job("check-fixture", "check", "true"))
        self.assertEqual((quiet.vm_runs, quiet.vm_runs_dropped), ((), 0))

    def test_a_job_runs_under_one_umask_whoever_started_it(self) -> None:
        # A person's shell commonly has 002; the safety checks the jobs test
        # refuse what a plain create makes group-writable under it.
        inherited = os.umask(0o002)
        try:
            result = self.run_job(job("check-fixture", "check", "umask"))
            self.assertEqual(os.umask(0o002), 0o002)
        finally:
            os.umask(inherited)
        self.assertTrue(result.passed, result.message)
        self.assertIn("0022", (result.output_directory / test_job_runner.LOG_NAME).read_text())

    def test_a_failing_command_fails_the_job_with_its_status(self) -> None:
        result = self.run_job(job("check-fixture", "check", "exit 7"))
        self.assertFalse(result.passed)
        self.assertEqual(result.exit_status, 7)
        self.assertIn("failed with status 7", result.message)

    def test_a_job_the_kernel_held_to_its_own_memory_ceiling_fails_and_is_named(self) -> None:
        """A job one of whose processes the kernel ended at the job's own
        ceiling fails, even where what it started carried on; one of its
        tests reaching that test's own ceiling is the test's failure alone."""

        group = self.root / "job-cgroup"
        group.mkdir()
        atomic_file.write_text(group / "memory.max", f"{16 << 30}\n")
        environment = {**self.environment, JOB_TEST_CGROUP_ENV: os.fspath(group)}
        # What the kernel counts once a test's own ceiling was reached.
        test_ceiling = ('printf "oom 1\\noom_kill 3\\n" >"$SEEDDESK_TEST_JOB_CGROUP/memory.events"; '  # atomic-write: exempt stands in for the kernel's counters, read after the command exited
                        'printf "oom 0\\noom_kill 0\\n" >"$SEEDDESK_TEST_JOB_CGROUP/memory.events.local"')  # atomic-write: exempt stands in for the kernel's counters, read after the command exited
        result = self.run_job(job("check-fixture", "check", test_ceiling), environment=environment)
        self.assertTrue(result.passed, result.message)
        self.assertIsNone(result.memory_ceiling_bytes)

        job_ceiling = test_ceiling.replace("oom 0\\noom_kill 0", "oom 1\\noom_kill 0")
        result = self.run_job(job("check-fixture", "check", job_ceiling), environment=environment)
        self.assertFalse(result.passed)
        self.assertEqual(result.exit_status, 1)
        self.assertEqual(result.memory_ceiling_bytes, 16 << 30)
        self.assertEqual(result.message, "check-fixture reached its memory ceiling of 16.0 GiB, and the kernel "
                                         "ended one of its processes there")
        self.assertIn(result.message, (result.output_directory / test_job_runner.LOG_NAME).read_text())
        self.assertEqual(test_job_runner.read_result(result.output_directory).memory_ceiling_bytes, 16 << 30)

    def test_memory_ceiling_error_names_killed_process_and_active_build_step(self) -> None:
        kernel_log = (
            "[100.1] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/job-42.scope/main,task=rustc,pid=1234,uid=1000\n"
            "[100.2] Memory cgroup out of memory: Killed process 1234 (rustc) total-vm:18000000kB\n"
            "[100.3] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/job-420.scope/main,task=ld.lld,pid=9999,uid=1000\n"
            "[100.4] Memory cgroup out of memory: Killed process 9999 (ld.lld) total-vm:9000000kB\n"
            "[100.5] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/job-42.scope/sub,task=cc1plus,pid=5678,uid=1000\n"
            "[100.6] Memory cgroup out of memory: Killed process 5678 (cc1plus) total-vm:4000000kB\n"
        )
        # Sibling unit `job-420.scope` must never match `job-42.scope`.
        self.assertEqual(
            test_job_runner.parse_oom_killed_processes(kernel_log, "job-42.scope"),
            ["rustc (pid 1234)", "cc1plus (pid 5678)"],
        )
        # Matching oom-kill without `task=` falls back to the following `Killed process` line; empty leaf matches nothing.
        self.assertEqual(
            test_job_runner.parse_oom_killed_processes(
                "[200.1] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/sdsjobs.slice/job-42.scope/main\n"
                "[200.2] Memory cgroup out of memory: Killed process 4242 (rustc) total-vm:16000000kB\n",
                "job-42.scope",
            ),
            ["rustc (pid 4242)"],
        )
        self.assertEqual(test_job_runner.parse_oom_killed_processes(kernel_log, ""), [])

        # Nested progress events prefer active specific build spans over finished or generic Cargo hash spans.
        events = "\n".join([
            json.dumps({"event": "start", "key": "done-1", "kind": "build", "name": "app build: seedterm"}),
            json.dumps({"event": "finish", "key": "done-1", "outcome": "passed"}),
            json.dumps({"event": "start", "key": "outer", "kind": "build", "name": "fault build: build-rust-desktop-all-features"}),
            json.dumps({"event": "start", "key": "inner", "kind": "build", "name": "Cargo build deadbeef01234567"}),
        ]) + "\n"
        self.assertEqual(
            test_job_runner.infer_active_build_step(events, "Compiling seeddesk v0.1.0\n"),
            "fault build: build-rust-desktop-all-features",
        )
        self.assertEqual(
            test_job_runner.infer_active_build_step(
                "",
                "Building the fault executables of build-rust-root-all-features.\n"
                "   Compiling smithay v0.7.0\n",
            ),
            "fault build: build-rust-root-all-features",
        )
        self.assertEqual(
            test_job_runner.infer_active_build_step("", "   Compiling smithay v0.7.0\n"),
            "compiling smithay",
        )

        # Formatting preserves legacy message without context and adds process/step details when known.
        self.assertEqual(
            test_job_runner.memory_ceiling_words("test-vm-full", 16 << 30),
            "test-vm-full reached its memory ceiling of 16.0 GiB, and the kernel ended one of its processes there",
        )
        self.assertEqual(
            test_job_runner.memory_ceiling_words(
                "test-vm-full", 16 << 30,
                killed_processes=["rustc (pid 1234)"],
                active_step="fault build: build-rust-desktop-all-features",
            ),
            'test-vm-full reached its memory ceiling of 16.0 GiB, and the kernel ended rustc (pid 1234) there '
            'during "fault build: build-rust-desktop-all-features"',
        )
        truncated = test_job_runner.memory_ceiling_words(
            "test-vm-full", 16 << 30,
            killed_processes=[f"p{i} (pid {i})" for i in range(6)],
        )
        self.assertIn("p0 (pid 0), p1 (pid 1), p2 (pid 2), p3 (pid 3), and 2 more", truncated)

    def test_a_job_ceiling_failure_surfaces_killed_process_and_active_step_from_logs(self) -> None:
        group = self.root / "job-42.scope"
        group.mkdir()
        atomic_file.write_text(group / "memory.max", f"{16 << 30}\n")
        environment = {**self.environment, JOB_TEST_CGROUP_ENV: os.fspath(group)}
        command = (
            'echo "Building the fault executables of build-rust-desktop-all-features."; '
            'printf "oom 1\\noom_kill 1\\n" >"$SEEDDESK_TEST_JOB_CGROUP/memory.events"; '  # atomic-write: exempt fixture counters
            'printf "oom 1\\noom_kill 1\\n" >"$SEEDDESK_TEST_JOB_CGROUP/memory.events.local"'  # atomic-write: exempt fixture counters
        )
        fake_kernel = (
            "[500.1] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/sdsjobs.slice/job-42.scope/main,task=rustc,pid=777,uid=1000\n"
        )
        with mock.patch.object(test_job_runner, "_read_kernel_oom_log", return_value=fake_kernel):
            result = self.run_job(job("test-vm-full", "check", command), environment=environment)
        self.assertFalse(result.passed)
        self.assertIn("rustc (pid 777)", result.message)
        self.assertIn('during "fault build: build-rust-desktop-all-features"', result.message)

    def test_a_tests_or_vm_job_that_executed_nothing_fails(self) -> None:
        for kind, noun in (("tests", "test"), ("vm", "case")):
            with self.subTest(kind=kind):
                result = self.run_job(job("quiet-fixture", kind, "echo nothing ran"))
                self.assertFalse(result.passed)
                self.assertEqual(result.exit_status, 0)
                self.assertEqual(result.executed, 0)
                self.assertIn(f"executed no {noun}", result.message)
        self.assertTrue(self.run_job(job("quiet-fixture", "build", "echo nothing to test")).passed)

    def test_the_python_observer_counts_what_a_tests_job_executed(self) -> None:
        command = self.py_suite(
            {
                "test_sample.py": """\
                    import unittest

                    class Sample(unittest.TestCase):
                        def test_runs(self):
                            pass

                        @unittest.skip("not this time")
                        def test_skipped(self):
                            pass
                """,
                "test_other.py": """\
                    import unittest

                    class Other(unittest.TestCase):
                        def test_also_runs(self):
                            pass
                """,
            },
            "test_sample.py", "test_other.py",
        )
        result = self.run_job(job("py-fixture", "tests", command))
        self.assertFalse(result.passed, "a local skip bypasses the declaration and fails")
        self.assertEqual(result.executed, 3)
        outcomes = test_job_runner.executed_checks(
            result.output_directory / test_job_runner.PROGRESS_NAME / test_job_runner.EVENTS_NAME)
        self.assertEqual(outcomes, {
            "harness:test_sample.Sample.test_runs": "passed",
            "harness:test_sample.Sample.test_skipped": "failed",
            "harness:test_other.Other.test_also_runs": "passed",
        })

    def test_only_narrows_a_python_job_and_one_that_narrows_to_nothing_fails(self) -> None:
        command = self.py_suite({
            "test_sample.py": """\
                import os
                import unittest

                class Sample(unittest.TestCase):
                    def test_chosen(self):
                        assert "SEEDDESK_TEST_JOB_ONLY" not in os.environ

                    def test_left_out(self):
                        raise AssertionError("a narrowed job ran a test it was not narrowed to")

                class Other(unittest.TestCase):
                    def test_left_out_too(self):
                        raise AssertionError("a narrowed job ran a class it was not narrowed to")
            """,
        }, "test_sample.py")
        narrowed = self.run_ok(job("py-fixture", "tests", command), only=("test_sample.Sample.test_chosen",))
        self.assertEqual(narrowed.executed, 1)
        by_class = self.run_job(job("py-fixture", "tests", command), only=("test_sample.Other",))
        self.assertFalse(by_class.passed, "the whole class was selected and fails")
        self.assertEqual(by_class.executed, 1)
        nothing = self.run_job(job("py-fixture", "tests", command), only=("test_sample.Missing",))
        self.assertFalse(nothing.passed)
        self.assertEqual((nothing.exit_status, nothing.executed), (1, 0))
        self.assertIn("matched no test", self.job_log(nothing))

    def test_an_empty_python_only_names_full_paths_without_running_or_widening_the_job(self) -> None:
        command = self.py_suite({
            "test_sample.py": """\
                import unittest

                class CheckAndSignOffTests(unittest.TestCase):
                    def test_status_says_which_repositories_it_composed(self):
                        pass

                    def test_status_after_restart(self):
                        pass
            """,
            "test_other.py": """\
                import unittest
                class StatusTests(unittest.TestCase):
                    def test_status_outside_this_job(self):
                        raise AssertionError("not selected by this job's patterns")
            """,
        }, "test_sample.py")
        definition = job("py-fixture", "tests", command)
        full = "test_sample.CheckAndSignOffTests.test_status_says_which_repositories_it_composed"
        for entry in ("test_status", "test_sample.StatusTests", full.replace("status", "statuus")):
            with self.subTest(entry=entry):
                refused = self.run_job(definition, only=(entry,))
                self.assertFalse(refused.passed)
                self.assertEqual((refused.exit_status, refused.executed), (1, 0))
                log = self.job_log(refused)
                self.assertIn("matched no test", log)
                self.assertIn("full test paths or path prefixes", log)
                self.assertIn(full, log)
                self.assertNotIn("test_other", log)
        for entry, count in ((full, 1), ("test_sample.CheckAndSignOffTests", 2), ("test_sample", 2)):
            with self.subTest(entry=entry):
                result = self.run_ok(definition, only=(entry,))
                self.assertEqual(result.executed, count)
        # ONLY still takes the union of its entries; an unmatched entry does
        # not make a previously valid, nonempty selection fail.
        result = self.run_ok(definition, only=(full, "missing"))
        self.assertEqual(result.executed, 1)

    def test_a_focus_runs_its_tests_and_one_that_names_none_runs_the_whole_job(self) -> None:
        command = self.py_suite({
            "test_sample.py": """\
                import unittest

                class Sample(unittest.TestCase):
                    def test_one(self):
                        pass

                    def test_two(self):
                        pass
            """,
            "test_other.py": """\
                import unittest

                class Other(unittest.TestCase):
                    def test_three(self):
                        pass
            """,
        })
        focused = self.run_ok(job("py-fixture", "tests", command), focus=("test_sample",))
        self.assertEqual(focused.executed, 2, "the changed module's tests, and no other")
        unmatched = self.run_ok(job("py-fixture", "tests", command), focus=("fixture_helper",))
        self.assertEqual(unmatched.executed, 3, "a focus naming no test runs the whole job")
        self.assertIn("names no test of this job", self.job_log(unmatched))

    def test_a_gate_never_hands_a_job_an_inherited_focus(self) -> None:
        inherited = {**self.environment, test_job_runner.FOCUS_ENVIRONMENT: "alpha::one"}
        scratch = self.root / "scratch"
        stripped = test_job_runner.job_environment(inherited, job("tests-a", "tests", "true"), scratch, scratch)
        self.assertNotIn(test_job_runner.FOCUS_ENVIRONMENT, stripped,
                         "only the Flake Gate's own run focuses a job; an inherited focus is removed")
        given = test_job_runner.job_environment(inherited, job("tests-a", "tests", "true"), scratch, scratch,
                                                focus=("alpha::one", "beta"))
        self.assertEqual(given[test_job_runner.FOCUS_ENVIRONMENT], "alpha::one\nbeta")
        build = test_job_runner.job_environment(inherited, job("build-a", "build", "true"), scratch, scratch,
                                                focus=("alpha::one",))
        self.assertNotIn(test_job_runner.FOCUS_ENVIRONMENT, build, "only a tests job runs some of its tests")

    def test_a_gate_never_hands_a_job_a_narrowing(self) -> None:
        """Only `make job ONLY=` narrows a job: a narrowing a gate inherits
        from whatever started it is removed, so a narrowed run can never
        pass for the whole job and write its proof."""

        inherited = {**self.environment, test_job_runner.ONLY_ENVIRONMENT: "alpha::one"}
        scratch = self.root / "scratch"
        stripped = test_job_runner.job_environment(inherited, job("tests-a", "tests", "true"), scratch, scratch)
        self.assertNotIn(test_job_runner.ONLY_ENVIRONMENT, stripped)
        given = test_job_runner.job_environment(inherited, job("tests-a", "tests", "true"), scratch, scratch,
                                                only=("alpha::one", "beta"))
        self.assertEqual(given[test_job_runner.ONLY_ENVIRONMENT], "alpha::one\nbeta")

    def test_a_job_never_inherits_the_store_or_an_enclosing_gates_state(self) -> None:
        environment = {
            **self.environment,
            gate_plan.STORE_ENVIRONMENT: "/proofs/that/must/not/leak",
            "SEEDDESK_GATE_ATTEMPT_ID": "attempt-token",
            "SEEDDESK_GATE_ENVIRONMENT": "chat-0123",
            "SEEDDESK_GATE_PROGRESS_DIRECTORY": "/outer/trace",
            "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": "1",
            JOB_CGROUP_ENV: "/sys/fs/cgroup/seeddesk-background-work.service",
            "SEEDDESK_FIXTURE_KEPT": "kept",
        }
        result = self.run_job(job("check-fixture", "check", 'env > "$SEEDDESK_JOB_OUTPUT_DIRECTORY/env.txt"'),  # atomic-write: exempt read after run_job returned
                              environment=environment)
        self.assertTrue(result.passed, result.message)
        seen = dict(line.split("=", 1) for line in
                    (result.output_directory / "env.txt").read_text().splitlines() if "=" in line)
        for name in (gate_plan.STORE_ENVIRONMENT, "SEEDDESK_GATE_ATTEMPT_ID",
                     "SEEDDESK_GATE_ENVIRONMENT", "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED",
                     JOB_CGROUP_ENV):
            self.assertNotIn(name, seen)
        self.assertEqual(seen["SEEDDESK_FIXTURE_KEPT"], "kept")
        self.assertEqual(seen["SEEDDESK_GATE_PROGRESS_DIRECTORY"],
                         os.fspath(result.output_directory / test_job_runner.PROGRESS_NAME))

    def test_a_job_leaves_no_process_behind(self) -> None:
        pid_file = self.root / "sleeper.pid"
        result = self.run_job(job("check-fixture", "check",
                                  f"sleep infinity & echo $! > {shlex.quote(os.fspath(pid_file))}"))  # atomic-write: exempt read after run_job returned
        self.assertTrue(result.passed, result.message)
        sleeper = int(pid_file.read_text())
        self.assertFalse(Path(f"/proc/{sleeper}").exists() and
                         Path(f"/proc/{sleeper}/stat").read_text().split()[2] != "Z")

    def test_only_the_newest_runs_of_a_job_are_kept(self) -> None:
        directories = [self.run_job(job("check-fixture", "check", "true")).output_directory
                       for _ in range(test_job_runner.RETAINED_RUNS + 2)]
        kept = sorted(path.name for path in directories[0].parent.iterdir())
        self.assertEqual(len(kept), test_job_runner.RETAINED_RUNS)
        self.assertIn(directories[-1].name, kept)
        self.assertNotIn(directories[0].name, kept)

    def test_live_run_is_not_counted_or_removed_and_abandoned_runs_are_bounded(self):
        fixture = job("check-fixture", "check", "true")
        parent = self.root / test_job_runner.RUNS_DIRECTORY / fixture.id
        live = test_job_runner.prepare_output(parent / "000-live")
        descriptor = os.open(live, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            with held_flock(descriptor, LockMode.SHARED, purpose=LockPurpose.TEST_JOB_RUN_LEASE):
                for number in range(12):
                    current = test_job_runner.prepare_output(parent / f"{number + 1:03}-run")
                    if number % 2:
                        atomic_file.write_text(current / "result.json", "{}")
                    test_job_runner.prune_runs(self.root, fixture, current)
                self.assertTrue(live.is_dir())
                atomic_file.write_text(live / "result.json", "{}")
                self.assertEqual(len(list(parent.iterdir())), test_job_runner.RETAINED_RUNS + 1)
            test_job_runner.prune_runs(self.root, fixture, current)
            self.assertFalse(live.exists())
            self.assertEqual(len(list(parent.iterdir())), test_job_runner.RETAINED_RUNS)
        finally:
            os.close(descriptor)

    def test_run_holds_lease_through_result_publication_and_releases_on_error(self):
        fixture = job("check-fixture", "check", "true")
        output = test_job_runner.run_directory(self.root, fixture)
        def execution(*args, **kwargs):
            descriptor = os.open(output, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            try:
                with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                                purpose=LockPurpose.TEST_JOB_RUN_PRUNE) as held:
                    self.assertFalse(held)
            finally:
                os.close(descriptor)
            raise RuntimeError("fixture failure")
        with mock.patch.object(test_job_runner, "supervise", side_effect=execution):
            with self.assertRaisesRegex(RuntimeError, "fixture failure"):
                test_job_runner.run_job(self.root, fixture, output=output)
        descriptor = os.open(output, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                            purpose=LockPurpose.TEST_JOB_RUN_PRUNE) as held:
                self.assertTrue(held)
        finally:
            os.close(descriptor)

    def test_retention_skips_unopenable_entries_and_still_prunes_completed_runs(self):
        fixture = job('check-fixture', 'check', 'true')
        parent = self.root / test_job_runner.RUNS_DIRECTORY / fixture.id
        for error in (errno.ELOOP, errno.EACCES):
            with self.subTest(error=error):
                blocked = test_job_runner.prepare_output(parent / '000-blocked')
                retired = test_job_runner.prepare_output(parent / '001-retired')
                for number in range(test_job_runner.RETAINED_RUNS - 1):
                    test_job_runner.prepare_output(parent / f'100-run-{number}')
                current = test_job_runner.prepare_output(parent / '999-current')
                opened = test_job_runner.os.open
                def inaccessible(path, *args, **kwargs):
                    # Pruning opens each run by name within its pinned runs directory.
                    if path == blocked or (path == blocked.name and kwargs.get('dir_fd') is not None):
                        raise OSError(error, 'fixture entry unavailable')
                    return opened(path, *args, **kwargs)
                with mock.patch.object(test_job_runner.os, 'open', side_effect=inaccessible):
                    test_job_runner.prune_runs(self.root, fixture, current)
                self.assertTrue(blocked.is_dir())
                self.assertFalse(retired.exists())
                self.assertTrue(current.is_dir())
                for path in parent.iterdir():
                    shutil.rmtree(path)

    def decoy(self, name: str, content: str) -> Path:
        path = self.root / name
        atomic_file.write_text(path, content)
        return path

    def test_result_publication_replaces_a_planted_link_and_never_writes_its_target(self):
        decoy = self.decoy("decoy.json", "untouched\n")
        command = f'ln -s {shlex.quote(os.fspath(decoy))} "$SEEDDESK_JOB_OUTPUT_DIRECTORY/result.json"'
        result = self.run_job(job("check-fixture", "check", command))
        self.assertTrue(result.passed, result.message)
        self.assertEqual(decoy.read_text(), "untouched\n")
        published = result.output_directory / test_job_runner.RESULT_NAME
        self.assertFalse(published.is_symlink())
        self.assertEqual(test_job_runner.read_result(result.output_directory).job, "check-fixture")

    def test_a_job_that_replaces_its_run_directory_fails_and_its_records_stay_in_the_original(self):
        planted = self.root / "planted"
        planted.mkdir()
        atomic_file.write_text(planted / "result.json", "planted\n")
        command = ('mv "$SEEDDESK_JOB_OUTPUT_DIRECTORY" "$SEEDDESK_JOB_OUTPUT_DIRECTORY.moved" && '
                   f'ln -s {shlex.quote(os.fspath(planted))} "$SEEDDESK_JOB_OUTPUT_DIRECTORY"')
        result = self.run_job(job("check-fixture", "check", command))
        self.assertFalse(result.passed)
        self.assertEqual(result.exit_status, 1)
        self.assertIn("moved or replaced its own run directory", result.message)
        self.assertEqual(sorted(path.name for path in planted.iterdir()), ["result.json"])
        self.assertEqual((planted / "result.json").read_text(), "planted\n")
        moved = result.output_directory.with_name(result.output_directory.name + ".moved")
        recorded = test_job_runner.read_result(moved)
        self.assertEqual((recorded.job, recorded.passed), ("check-fixture", False))

    def test_reports_read_after_the_command_never_follow_links_or_wait_on_a_fifo(self):
        guest = {"mode": "full", "cases": ["idle-lock"], "incarnation": 1, "drives": None, "unobserved": "exited"}
        decoy = self.decoy("decoy-runs.jsonl", json.dumps(guest) + "\n")
        command = textwrap.dedent(f"""\
            cd "$SEEDDESK_JOB_OUTPUT_DIRECTORY"
            ln -s {shlex.quote(os.fspath(decoy))} vm-runs.jsonl
            rm progress/events.jsonl && mkfifo progress/events.jsonl
            echo written before the swap
            rm output.log && mkfifo output.log
        """)
        result = self.run_job(job("check-fixture", "check", command))
        self.assertTrue(result.passed, result.message)
        self.assertEqual((result.vm_runs, result.vm_runs_dropped), ((), 0))
        self.assertEqual(decoy.read_text(), json.dumps(guest) + "\n")
        self.assertEqual(test_job_runner.read_result(result.output_directory).job, "check-fixture")

    def test_the_gate_trace_is_pinned_before_the_command_and_never_followed_after(self):
        trace = self.root / "gate-trace"
        test_job_runner.prepare_output(trace)
        forward = trace / test_job_runner.PROGRESS_NAME
        decoy = self.decoy("decoy-trace", "untouched\n")
        command = (f'mv {shlex.quote(os.fspath(forward / "events.jsonl"))} {shlex.quote(os.fspath(forward / "original"))}'
                   f' && ln -s {shlex.quote(os.fspath(decoy))} {shlex.quote(os.fspath(forward / "events.jsonl"))}')
        fixture = job("check-fixture", "check", command)
        result = self.run_job(fixture, forward=forward)
        self.assertTrue(result.passed, result.message)
        self.assertEqual(decoy.read_text(), "untouched\n")
        events = [json.loads(line) for line in (forward / "original").read_text().splitlines()]
        node = test_job_runner.job_node(fixture)
        self.assertEqual([(event["event"], event["key"]) for event in events], [("start", node), ("finish", node)])

    def test_pruning_after_a_command_never_reaches_a_runs_directory_it_redirected(self):
        fixture = job("check-fixture", "check", "true")
        for _ in range(test_job_runner.RETAINED_RUNS):
            self.assertTrue(self.run_job(fixture).passed)
        decoy = self.root / "decoy-runs"
        for number in range(test_job_runner.RETAINED_RUNS + 3):
            (decoy / f"{number:03}-old").mkdir(parents=True)
        parent = self.root / test_job_runner.RUNS_DIRECTORY / fixture.id
        command = (f'mv {shlex.quote(os.fspath(parent))} {shlex.quote(os.fspath(parent))}.moved && '
                   f'ln -s {shlex.quote(os.fspath(decoy))} {shlex.quote(os.fspath(parent))}')
        result = self.run_job(job(fixture.id, "check", command))
        self.assertFalse(result.passed)
        self.assertIn("moved or replaced its own run directory", result.message)
        self.assertEqual(len(list(decoy.iterdir())), test_job_runner.RETAINED_RUNS + 3)
        self.assertTrue((parent.with_name(parent.name + ".moved") / result.output_directory.name
                         / test_job_runner.RESULT_NAME).is_file())

class PrivateScratchTests(RunnerTestCase):
    """A tests job's scratch is a memory filesystem of its own in its sandbox; every other kind's stays where it was."""

    SANDBOX = ("/usr/bin/bwrap", "--dev-bind", "/", "/")
    SHOW = 'awk -v s="$SEEDDESK_JOB_SCRATCH_DIRECTORY" \'$5 == s {print "mount=" $9}\' /proc/self/mountinfo; echo shown'

    def setUp(self) -> None:
        super().setUp()
        listed = {"t": 1, "tests-fixture": 1, "tests-full": 1, "b": 1}
        self.enterContext(mock.patch.dict(test_job_runner.PRIVATE_SCRATCH_MIB, listed))

    def test_a_tests_job_in_a_sandbox_gets_a_capped_private_scratch_after_every_other_option(self):
        scratch = Path("/tmp/jabc")
        mount = ("--perms", "0700", "--size", str(test_job_runner.SCRATCH_MEMORY_BYTES), "--tmpfs", str(scratch))
        worker = ("/usr/bin/bwrap", "--ro-bind", "/", "/", "--bind", "/tmp/sdgr-1", "/tmp/sdgr-1")
        self.assertEqual(test_job_runner.private_scratch_launcher(job("t", "tests", "true"), worker, scratch),
                         (*worker, *mount))
        enrolled = ("/bin/sh", "-c", "enter", "enter-job-cgroup", "/g", "/usr/bin/bwrap", "--ro-bind", "/", "/", "--")
        self.assertEqual(test_job_runner.private_scratch_launcher(job("t", "tests", "true"), enrolled, scratch),
                         (*enrolled[:-1], *mount, "--"))
        for kind in ("build", "check", "format", "vm"):
            self.assertEqual(test_job_runner.private_scratch_launcher(job("b", kind, "true"), worker, scratch), worker)
        self.assertEqual(test_job_runner.private_scratch_launcher(job("t", "tests", "true"), ("/usr/bin/taskset", "-c", "1"), scratch),
                         ("/usr/bin/taskset", "-c", "1"))
        self.assertEqual(test_job_runner.private_scratch_launcher(job("t", "tests", "true"), (), scratch), ())
        # A tests job whose scratch was never measured keeps it on disk, as every job did before.
        self.assertEqual(test_job_runner.private_scratch_launcher(job("unmeasured", "tests", "true"), worker, scratch),
                         worker)

    def test_every_job_with_a_private_scratch_is_a_defined_tests_job(self):
        definitions, problems = test_job_model.parse_tree_definitions(Path(test_job_runner.__file__).resolve().parents[1])
        self.assertIsNotNone(definitions, problems)
        for identifier, mib in test_job_runner.PRIVATE_SCRATCH_MIB.items():
            if identifier in ("t", "tests-fixture", "tests-full", "b"):
                continue
            with self.subTest(job=identifier):
                self.assertIn(identifier, definitions.by_id)
                self.assertEqual(definitions.by_id[identifier].kind, "tests")
                self.assertTrue(type(mib) is int and 1 <= mib < test_job_runner.SCRATCH_MEMORY_BYTES // 1024 ** 2)

    def test_the_workflow_librarys_tests_keep_their_scratch_in_memory(self):
        # tests-workflow's tests flush the databases they write in their scratch, the History helper's store among
        # them: a run with its scratch on disk wrote 1.36 GB to the disk, one with it in memory 7 MB. Its scratch held
        # at most 202 MiB.
        self.assertIn("tests-workflow", test_job_runner.PRIVATE_SCRATCH_MIB)

    def test_a_job_with_a_size_of_its_own_gets_a_filesystem_of_that_size(self):
        self.enterContext(mock.patch.dict(test_job_runner.SCRATCH_SIZE_MIB, {"t": 8192}))
        scratch = Path("/tmp/jabc")
        worker = ("/usr/bin/bwrap", "--ro-bind", "/", "/")
        self.assertEqual(test_job_runner.private_scratch_launcher(job("t", "tests", "true"), worker, scratch),
                         (*worker, "--perms", "0700", "--size", str(8192 * 1024 ** 2), "--tmpfs", str(scratch)))
        self.assertEqual(test_job_runner.private_scratch_launcher(job("b", "tests", "true"), worker, scratch),
                         (*worker, "--perms", "0700", "--size", str(test_job_runner.SCRATCH_MEMORY_BYTES),
                          "--tmpfs", str(scratch)))
        self.assertIn("at most 8192 MiB", test_job_runner.scratch_full_words("t", scratch))

    def test_every_size_of_its_own_is_a_listed_jobs_and_above_the_default(self):
        for identifier, mib in test_job_runner.SCRATCH_SIZE_MIB.items():
            with self.subTest(job=identifier):
                self.assertIn(identifier, test_job_runner.PRIVATE_SCRATCH_MIB)
                self.assertTrue(type(mib) is int and mib * 1024 ** 2 > test_job_runner.SCRATCH_MEMORY_BYTES)

    def test_the_workflow_jobs_scratch_leaves_the_journal_fold_its_free_space(self):
        # tests-workflow's journal fold skips safety copies unless MIN_FREE_BYTES +
        # MAX_FOLD_BYTES_PER_PASS remain free; an undersized tmpfs failed all fold tests with "not
        # enough free disk space for a safety copy".
        source = (ROOT / "crates/seeddesk-workflow/src/worktree_storage/journal_fold.rs").read_text()

        def constant(name: str) -> int:
            found = re.search(rf"^(?:pub\(super\) )?const {name}: u64 = ([0-9 *]+);$", source, re.M)
            self.assertIsNotNone(found, name)
            value = 1
            for factor in found.group(1).split("*"):
                value *= int(factor)
            return value

        written = test_job_runner.PRIVATE_SCRATCH_MIB["tests-workflow"] * 1024 ** 2
        self.assertGreaterEqual(test_job_runner.private_scratch_bytes("tests-workflow") - written,
                                constant("MIN_FREE_BYTES") + constant("MAX_FOLD_BYTES_PER_PASS"))

    def test_a_tests_job_sees_a_memory_filesystem_at_its_scratch_and_a_check_job_does_not(self):
        log = self.job_log(self.run_job(job("tests-fixture", "tests", self.SHOW), launcher=self.SANDBOX))
        self.assertIn("mount=tmpfs\n", log)
        self.assertIn("shown\n", log)
        log = self.job_log(self.run_job(job("tests-unmeasured", "tests", self.SHOW), launcher=self.SANDBOX))
        self.assertNotIn("mount=", log)
        self.assertIn("shown\n", log)
        check = self.run_ok(job("check-fixture", "check", self.SHOW), launcher=self.SANDBOX)
        log = self.job_log(check)
        self.assertNotIn("mount=", log)
        self.assertIn("shown\n", log)

    def test_a_tests_job_that_fills_its_scratch_fails_with_the_limit_named(self):
        command = 'head -c 3145728 /dev/zero > "$SEEDDESK_JOB_SCRATCH_DIRECTORY/big"'  # atomic-write: exempt fills the scratch on purpose; never read
        with mock.patch.object(test_job_runner, "SCRATCH_MEMORY_BYTES", 1024 * 1024):
            result = self.run_job(job("tests-full", "tests", command), launcher=self.SANDBOX)
        log = self.job_log(result)
        self.assertFalse(result.passed)
        self.assertIn("No space left on device", log)
        self.assertIn("is a memory filesystem of at most 1 MiB", log)
        self.assertIn("which may be what filled", log)

    def test_the_limit_is_named_only_as_a_possibility_and_only_for_a_private_scratch(self):
        # SQLite, which the History databases go through, reports a full filesystem in words of its own. The phrase
        # can also come from a full checkout disk, or from a fixture's text in a failing assertion: the line only
        # says what the output said and what the scratch is, never that the scratch filled.
        said = 'echo "Error: database or disk is full"; exit 1'
        log = self.job_log(self.run_job(job("tests-fixture", "tests", said), launcher=self.SANDBOX))
        self.assertIn('"database or disk is full"', log)
        self.assertIn("which may be what filled", log)
        self.assertNotIn("every tests job", log)
        self.assertNotIn("reported it full", log)
        # A job whose scratch is on disk gets no line about a memory filesystem, whatever its output says.
        for identifier, launcher in (("tests-unmeasured", self.SANDBOX), ("tests-fixture", ())):
            with self.subTest(job=identifier, sandboxed=bool(launcher)):
                result = self.run_job(job(identifier, "tests", 'echo "No space left on device"; exit 1'),
                                      launcher=launcher)
                self.assertNotIn("memory filesystem", self.job_log(result))
        # The runner's own words before any sandbox existed never count: here linking the asset repositories failed
        # on a full checkout disk, and the job never ran its command.
        unreachable = ("The asset repositories the host named cannot be reached from this checkout: "
                       "[Errno 28] No space left on device")
        with mock.patch.object(test_job_runner, "link_repositories", return_value=unreachable):
            result = self.run_job(job("tests-fixture", "tests", "true"), launcher=self.SANDBOX)
        log = self.job_log(result)
        self.assertFalse(result.passed)
        self.assertIn("No space left on device", log)
        self.assertNotIn("memory filesystem", log)
        result = self.run_job(job("tests-fixture", "tests", 'echo "No space left on device"'), launcher=self.SANDBOX)
        self.assertNotIn("memory filesystem", self.job_log(result))


class DiagnosisTests(RunnerTestCase):
    @contextlib.contextmanager
    def inherited_admission(self):
        with tempfile.TemporaryDirectory() as grant, own_admission(Path(grant)) as admitted:
            with mock.patch.dict(os.environ, admitted(os.environ), clear=True):
                yield

    def test_concurrent_diagnoses_exclude_build_publication_but_overlap_selected_jobs(self):
        # The sockets positively report each boundary. No sleep or immediate
        # absence assertion stands in for a second process reaching its lock.
        source = r'''
import json, os, socket, sys
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import atomic_file, test_job_model as model, test_job_runner as runner
root, identifier = Path(sys.argv[2]), sys.argv[3]
connection = socket.socket(fileno=int(sys.argv[4]))
def event(kind, **fields):
    connection.sendall((json.dumps(dict(kind=kind, **fields))+'\n').encode())
def announce(text):
    if text.startswith('Waiting for this checkout'):
        event('waiting', message=text)
def run_job(root, job, **options):
    payload = root/'payload'
    if job.kind == 'build':
        atomic_file.write_text(payload, 'unstamped-'+identifier)
        event('build')
        if connection.recv(1) != b'G': raise RuntimeError('fixture control closed')
        if payload.read_text() != 'unstamped-'+identifier:
            raise RuntimeError('another build rewrote the output before its stamp/probe')
        atomic_file.write_text(payload, 'stamped-'+identifier)
        atomic_file.write_text(root/('snapshot-'+identifier), payload.read_text())
    else:
        event('selected', payload=(root/('snapshot-'+identifier)).read_text())
        if connection.recv(1) != b'G': raise RuntimeError('fixture control closed')
    return SimpleNamespace(job=job.id, passed=True, message='fixture passed', output_directory=root)
runner.run_job = run_job
definitions = model.Definitions(jobs=(
    model.Job('build-fixture', 'build', 'fixture', 'fixture', skip_hashing=True, index=0),
    model.Job(identifier, 'check', 'fixture', 'fixture', depends_on=('build-fixture',), index=1)),
    groups={}, hub_files=(), host_packages=())
results = runner.run_for_diagnosis(root, definitions, identifier, announce=announce)
if [result.job for result in results] != ['build-fixture', identifier]: raise RuntimeError('wrong selection')
'''
        with ExitStack() as stack:
            children = []
            channels = []
            streams = []
            def start(identifier):
                parent, child = socket.socketpair()
                stack.callback(parent.close)
                parent.settimeout(60)
                try:
                    process = subprocess.Popen([PYTHON, '-B', '-c', source, str(ROOT/'scripts'),
                        str(self.root), identifier, str(child.fileno())], pass_fds=(child.fileno(),),
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
                finally:
                    child.close()
                children.append(process)
                channels.append(parent)
                stream = parent.makefile('r')
                stack.callback(stream.close)
                streams.append(stream)
                return process
            def event(index):
                line = streams[index].readline()
                self.assertTrue(line, 'fixture ended before its next boundary')
                return json.loads(line)
            try:
                first = start('first')
                self.assertEqual(event(0)['kind'], 'build')
                second = start('second')
                waiting = event(1)
                self.assertEqual(waiting['kind'], 'waiting')
                self.assertIn('purpose=acceptance_build_lane', waiting['message'])
                self.assertIn('Published acquisition:', waiting['message'])
                channels[0].sendall(b'G')
                self.assertEqual(event(0), {'kind':'selected', 'payload':'stamped-first'})
                self.assertEqual(event(1)['kind'], 'build')
                self.assertIsNone(first.poll(), 'the first selected job is still held by its fixture')
                channels[1].sendall(b'G')
                self.assertEqual(event(1), {'kind':'selected', 'payload':'stamped-second'})
                for channel in channels:
                    channel.sendall(b'G')
                for process in children:
                    output, _ = process.communicate(timeout=60)
                    self.assertEqual(process.returncode, 0, output.decode(errors='replace'))
            finally:
                for process in children:
                    if process.poll() is None:
                        process.kill()
                    process.wait()
                    if process.stdout is not None:
                        process.stdout.close()

    def definitions(self) -> test_job_model.Definitions:
        marker = shlex.quote(os.fspath(self.root / "order.txt"))
        return test_job_model.Definitions(
            jobs=(
                job("build-a", "build", f"echo build-a >> {marker}", skip_hashing=True, index=0),  # atomic-write: exempt jobs run one after another; read after the diagnosis returned
                job("check-a", "check", f"echo check-a >> {marker}", index=1),  # atomic-write: exempt jobs run one after another; read after the diagnosis returned
                job("build-b", "build", f"echo build-b >> {marker}", depends_on=("build-a",),  # atomic-write: exempt jobs run one after another; read after the diagnosis returned
                    skip_hashing=True, index=2),
                job("tests-a", "check", f"echo tests-a >> {marker}",  # atomic-write: exempt jobs run one after another; read after the diagnosis returned
                    depends_on=("build-b", "check-a"), index=3),
                job("broken", "build", "exit 3", skip_hashing=True, index=4),
                job("tests-b", "check", f"echo tests-b >> {marker}", depends_on=("broken",), index=5),  # atomic-write: exempt jobs run one after another; read after the diagnosis returned
            ),
            groups={}, hub_files=(), host_packages=(),
        )

    def test_a_diagnosis_runs_the_build_dependencies_first_and_nothing_else(self) -> None:
        results = test_job_runner.run_for_diagnosis(self.root, self.definitions(), "tests-a")
        self.assertEqual([result.job for result in results], ["build-a", "build-b", "tests-a"])
        self.assertEqual((self.root / "order.txt").read_text().split(), ["build-a", "build-b", "tests-a"])

    def test_a_failed_build_dependency_stops_the_diagnosis(self) -> None:
        results = test_job_runner.run_for_diagnosis(self.root, self.definitions(), "tests-b")
        self.assertEqual([(result.job, result.passed) for result in results], [("broken", False)])
        self.assertFalse((self.root / "order.txt").exists())

    def test_an_unknown_job_is_refused(self) -> None:
        with self.assertRaises(test_job_runner.RunnerError):
            test_job_runner.run_for_diagnosis(self.root, self.definitions(), "no-such-job")

    def test_a_diagnosis_repeats_the_job_alone_until_a_run_fails(self) -> None:
        counter = shlex.quote(os.fspath(self.root / "runs.txt"))
        definitions = test_job_model.Definitions(
            jobs=(
                job("build-a", "build", f"echo build >> {counter}", skip_hashing=True, index=0),  # atomic-write: exempt runs are sequential; read by the next run and after the diagnosis
                job("tests-steady", "check", f"echo run >> {counter}", depends_on=("build-a",), index=1),  # atomic-write: exempt runs are sequential; read by the next run and after the diagnosis
                job("tests-flaky", "check",
                    f'echo run >> {counter}; [ "$(grep -c run {counter})" -lt 3 ]',  # atomic-write: exempt runs are sequential; read by the next run and after the diagnosis
                    depends_on=("build-a",), index=2),
            ),
            groups={}, hub_files=(), host_packages=(),
        )
        results = test_job_runner.run_for_diagnosis(self.root, definitions, "tests-steady", repeat=3)
        self.assertEqual([(result.job, result.passed) for result in results],
                         [("build-a", True)] + [("tests-steady", True)] * 3)
        self.assertEqual((self.root / "runs.txt").read_text().split(), ["build", "run", "run", "run"])
        (self.root / "runs.txt").unlink()
        results = test_job_runner.run_for_diagnosis(self.root, definitions, "tests-flaky", repeat=10)
        self.assertEqual([(result.job, result.passed) for result in results],
                         [("build-a", True), ("tests-flaky", True), ("tests-flaky", True), ("tests-flaky", False)])
        for repeat in (0, -1, True, 1.5, float("inf")):
            with self.assertRaisesRegex(test_job_runner.RunnerError, "positive integer"):
                test_job_runner.run_for_diagnosis(self.root, definitions, "tests-steady", repeat=repeat)
        with self.assertRaisesRegex(test_job_runner.RunnerError, "narrows a tests job"):
            test_job_runner.run_for_diagnosis(self.root, definitions, "build-a", only=("x",))

    def commit_diagnostic_jobs(self, jobs):
        write_job_definitions(self.root, jobs)
        commit_all(self.root, "register the diagnostic jobs", allow_empty=False)

    def test_make_job_refuses_a_repeat_or_narrowing_it_cannot_honour_before_it_joins_a_pool(self) -> None:
        self.commit_diagnostic_jobs([{"id": "check-a", "kind": "check", "command": "true", "description": "Checks."}])
        with mock.patch.object(sds, "submit", side_effect=AssertionError("submitted to scheduler")), \
                mock.patch.dict(os.environ, {ADMITTED_ENV: "", "SEEDDESK_JOB_ID": "", "SEEDDESK_SDSCHEDULER_PLACED": ""}):
            self.assertEqual(test_jobs.job(self.root, "check-a", only=("a::b",)), 2)
            self.assertEqual(test_jobs.job(self.root, "check-a", repeat=0), 2)

    def test_a_diagnosis_accepts_more_than_the_old_repetition_limit_as_queue_data(self):
        definitions = self.definitions()
        ran = []
        def fake_run(root, job, **_kwargs):
            ran.append(job.id)
            return test_job_runner.JobResult(job.id, True, 0, None, 0.0, root, "passed")
        with mock.patch.object(test_job_runner, "run_job", side_effect=fake_run), \
                mock.patch.object(test_job_runner, "diagnostic_build_phase", return_value=contextlib.nullcontext()):
            results = test_job_runner.run_for_diagnosis(self.root, definitions, "tests-a", repeat=501)
        self.assertEqual(ran.count("tests-a"), 501)
        self.assertEqual(len([r for r in results if r.job == "tests-a"]), 501)

    def test_make_job_has_no_separate_repetition_ceiling(self):
        self.commit_diagnostic_jobs([{"id": "check-a", "kind": "check", "command": "true", "description": "Checks."}])
        result = test_job_runner.JobResult("check-a", True, 0, None, 0.0, self.root, "passed")
        with self.inherited_admission(), \
                mock.patch.object(test_job_runner, "run_for_diagnosis", return_value=[result] * 501) as execute, \
                mock.patch("sys.stdout", new_callable=io.StringIO):
            self.assertEqual(test_jobs.job(self.root, "check-a", repeat=501), 0)
        self.assertEqual(execute.call_args.kwargs["repeat"], 501)

    def test_make_job_reads_the_working_trees_definitions_and_submits_to_sdscheduler(self) -> None:
        self.commit_diagnostic_jobs([{"id": "build-a", "kind": "build", "skip_hashing": True, "command": "true",
                      "description": "Builds."},
                     {"id": "check-a", "kind": "check", "depends_on": ["build-a"], "command": "true",
                      "description": "Checks."}])
        scheduler = StandInSDScheduler()
        with scheduler.install(), \
                mock.patch.dict(os.environ, {ADMITTED_ENV: "", "SEEDDESK_JOB_ID": "", "SEEDDESK_SDSCHEDULER_PLACED": ""}):
            self.assertEqual(test_jobs.job(self.root, "check-a"), 0)
            self.assertEqual(len(scheduler.submissions), 1)
            self.assertEqual(scheduler.submissions[0]["jobs"], ["check-a"])
            self.assertTrue(scheduler.submissions[0]["ignore_proofs"])
            self.assertTrue(scheduler.submissions[0]["record_proofs"])
            with mock.patch.object(sds, "submit", side_effect=AssertionError("submitted unknown job")):
                self.assertEqual(test_jobs.job(self.root, "no-such-job"), 2)

    def test_make_job_inside_an_admitted_job_starts_at_once(self) -> None:
        self.commit_diagnostic_jobs([{"id": "check-a", "kind": "check", "command": "true", "description": "Checks."}])
        with self.inherited_admission(), \
                mock.patch.object(sds, "submit", side_effect=AssertionError("nested submission")):
            self.assertEqual(test_jobs.job(self.root, "check-a"), 0)


FAKE_EXECUTABLE = """#!/usr/bin/python3
import json, os, sys
from pathlib import Path
names = ["alpha::one", "beta::two", "betamax::three", "beta::slow"]
ignored = {"beta::slow"}
arguments = sys.argv[1:]
if "--list" in arguments:
    shown = sorted(ignored) if "--ignored" in arguments else names
    for name in shown:
        print(f"{name}: test")
    print()
    raise SystemExit(0)
here = Path(sys.argv[0]).resolve().parent
def publish(path, text):
    staged = path.with_name(path.name + ".partial")
    staged.write_text(text)
    staged.replace(path)
publish(here / "argv.json", json.dumps(arguments))
publish(here / "environment.json", json.dumps(dict(os.environ)))
selected = [argument for argument in arguments if argument in names] if "--exact" in arguments else names
skipped = {arguments[index + 1] for index, argument in enumerate(arguments[:-1]) if argument == "--skip"}
selected = [name for name in selected if name not in skipped]
# A run of this one test keeps evidence, as a failing sealed test would,
# through the read-only checkout the runtime gives it.
if selected == ["betamax::three"] and os.environ.get("SEEDDESK_TEST_FAILURE_EVIDENCE"):
    publish(Path(os.environ["SEEDDESK_TEST_FAILURE_EVIDENCE"]) / "kept", "betamax::three")
for name in selected:
    print(json.dumps({"type": "test", "event": "started", "name": name}))
    event = "ignored" if name in ignored else "ok"
    print(json.dumps({"type": "test", "event": event, "name": name}))
print(json.dumps({"type": "suite", "event": "ok", "passed": len(selected), "failed": 0,
                  "ignored": 0, "measured": 0, "filtered_out": 0, "exec_time": 0.0}))
"""


FAILING_EXECUTABLE = """#!/usr/bin/python3
import json, sys
from pathlib import Path
if "--list" in sys.argv[1:]:
    print("alpha::one: test")
    print()
    raise SystemExit(0)
staged = Path(sys.argv[0]).resolve().parent / "argv.json.partial"
staged.write_text(json.dumps(sys.argv[1:]))
staged.replace(staged.with_name("argv.json"))
print(json.dumps({"type": "test", "event": "started", "name": "alpha::one"}))
print(json.dumps({"type": "test", "event": "failed", "name": "alpha::one"}))
print(json.dumps({"type": "suite", "event": "failed", "passed": 0, "failed": 1,
                  "ignored": 0, "measured": 0, "filtered_out": 0, "exec_time": 0.0}))
raise SystemExit(101)
"""


def unit(package: str, name: str, *features: str, version: str = "1.0.0", executable: str | None = None,
         fresh: bool = False, opt_level: str = "3") -> test_job_rust.Unit:

    profile = {"debug_assertions": True, "debuginfo": 0, "opt_level": opt_level, "overflow_checks": True,
               "test": executable is not None}
    return test_job_rust.Unit(f"registry+https://example.invalid/index#{package}@{version}", ("lib",), name,
                              tuple(sorted(features)), json.dumps(profile, sort_keys=True), executable, fresh)


def compilation(*units: test_job_rust.Unit) -> test_job_rust.Compilation:
    return test_job_rust.Compilation(0, list(units), [
        {"package": "shared", "manifest_path": "/repository/crates/apps/shared/Cargo.toml", "kind": "lib",
         "name": "shared", "executable": member.executable}
        for member in units if member.executable], set(), test_job_rust.reuse.Compiled("/repository"))


class SharedGraphTests(unittest.TestCase):
    """A shared crate's tests run once in every distinct graph the apps build
    it in: what Cargo reports compiling decides which apps share one."""

    def graph(self, *, dependency=("std",), version="1.0.0", opt_level="3", executable="/t/shared-a", fresh=False):
        return compilation(
            unit("dependency", "dependency", *dependency, version=version, fresh=fresh),
            unit("shared", "shared", fresh=fresh, opt_level=opt_level),
            unit("shared", "shared", executable=executable, fresh=fresh, opt_level=opt_level))

    def test_identical_builds_share_one_graph_and_any_difference_is_a_graph_of_its_own(self) -> None:
        graphs = test_job_rust.graphs_of("shared", [
            ("calculator", self.graph()),
            # Built after calculator in the same target: Cargo found every unit fresh.
            ("notepad", self.graph(fresh=True)),
            ("seedterm", self.graph(dependency=("std", "termios"), executable="/t/shared-b")),
            ("fixture-a", self.graph(version="1.0.1", executable="/t/shared-c")),
            ("paint", self.graph(opt_level="2", executable="/t/shared-d")),
            ("fixture-b", self.graph(fresh=True)),
            ("fixture-c", self.graph(dependency=("std", "termios"), executable="/t/shared-b", fresh=True)),
        ])
        self.assertEqual([graph.apps for graph in graphs], [
            ("calculator", "notepad", "fixture-b"), ("seedterm", "fixture-c"), ("fixture-a",), ("paint",)])
        self.assertEqual([[entry["executable"] for entry in graph.executables] for graph in graphs],
                         [["/t/shared-a"], ["/t/shared-b"], ["/t/shared-c"], ["/t/shared-d"]])
        self.assertEqual(len({graph.identity for graph in graphs}), 4)

    def test_a_graph_the_record_cannot_tell_apart_is_refused(self) -> None:
        with self.assertRaisesRegex(test_job_rust.RustJobError,
                                    "linked the test executables of shared \\(shared\\) again for app notepad, "
                                    "whose graph is the one calculator built"):
            test_job_rust.graphs_of("shared", [("calculator", self.graph()), ("notepad", self.graph())])
        with self.assertRaisesRegex(test_job_rust.RustJobError,
                                    "apps calculator and seedterm build different graphs of shared into the same "
                                    "test executable /t/shared-a"):
            test_job_rust.graphs_of("shared", [
                ("calculator", self.graph()), ("seedterm", self.graph(dependency=("std", "termios")))])


class RustJobTests(RunnerTestCase):
    """Fake executables below a real package directory, so the check identity
    Cargo would give them (`root:seeddesk-ui::...`) is the one recorded."""

    def setUp(self) -> None:
        super().setUp()
        # Below the ignored target directory, so the checkout stays clean and
        # its build identity is exactly its HEAD.
        self.bin = self.root / "target" / "fake-bin"
        self.executable = write_script(self.bin / "fake-tests", FAKE_EXECUTABLE)
        self.manifest = ROOT / "crates" / "seeddesk-ui" / "Cargo.toml"
        write_json(test_job_rust.record_path(self.root, "fixture"), {
            "schema": test_job_rust.RECORD_SCHEMA, "app": None,
            "target_directory": os.fspath(self.root / "target"), "invocations": ["-p seeddesk-ui"],
            "library_paths": [],
            "executables": [
                {"invocation": 0, "package": "seeddesk-ui", "manifest_path": os.fspath(self.manifest),
                 "kind": "lib", "name": "seeddesk_ui", "executable": os.fspath(self.executable)},
                {"invocation": 0, "package": "seeddesk-ui", "manifest_path": os.fspath(self.manifest),
                 "kind": "bin", "name": "listed", "executable": os.fspath(self.executable)},
                {"invocation": 0, "package": "seeddesk-ui", "manifest_path": os.fspath(self.manifest),
                 "kind": "bin", "name": "twice", "executable": "/one"},
                {"invocation": 1, "package": "seeddesk-ui", "manifest_path": os.fspath(self.manifest),
                 "kind": "bin", "name": "twice", "executable": "/two"},
            ],
        }, indent=None)

    def command(self, *selection: str, target: str = "lib:seeddesk_ui") -> str:
        return " ".join([
            PYTHON, "-B", shlex.quote(os.fspath(ROOT / "scripts/test_job_rust.py")),
            "--root", shlex.quote(os.fspath(self.root)), "run", "--record", "fixture",
            "--package", "seeddesk-ui", "--target", target, *selection,
        ])

    def run_rust(self, *selection: str, target: str = "lib:seeddesk_ui", **kwargs) -> test_job_runner.JobResult:
        return self.run_job(job("tests-fixture", "tests", self.command(*selection, target=target)), **kwargs)

    def run_rust_ok(self, *selection: str, target: str = "lib:seeddesk_ui", **kwargs) -> test_job_runner.JobResult:
        return self.run_ok(job("tests-fixture", "tests", self.command(*selection, target=target)), **kwargs)

    def seen_env(self, directory: Path | None = None) -> dict:
        return read_json((directory or self.bin) / "environment.json")

    def seen_argv(self, directory: Path | None = None) -> list[str]:
        return read_json((directory or self.bin) / "argv.json")

    def assert_target_lease(self, target, lease):
        import build_cache
        # A real child inherits the selected target's descriptor, and a
        # separate exclusive open cannot acquire it during test execution.
        subprocess.run([PYTHON, "-c", """
import errno, fcntl, os, sys
path, descriptor = sys.argv[1], int(sys.argv[2])
held, named = os.fstat(descriptor), os.stat(path)
assert (held.st_dev, held.st_ino) == (named.st_dev, named.st_ino)
with open(path, 'r+b') as other:
    try:
        fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        assert error.errno in (errno.EAGAIN, errno.EACCES)
    else:
        raise AssertionError('the test target has no held lease')
""", os.fspath(build_cache.lock_path(self.root, target)), str(lease)],
                       pass_fds=(lease,), check=True, capture_output=True, text=True)

    def test_a_republished_record_uses_the_completed_build_under_its_target_lease(self):
        import build_cache
        replacement = self.bin / "replacement-tests"
        atomic_file.write_text(replacement, FAKE_EXECUTABLE)
        document = test_job_rust.read_record(self.root, "fixture")
        document["executables"][0]["executable"] = os.fspath(replacement)
        document["library_paths"] = [os.fspath(self.bin / "completed-libraries")]
        target_use = build_cache.target_use

        @contextlib.contextmanager
        def publish_before_acquisition(root, target):
            test_job_rust.write_record(root, "fixture", document)
            with target_use(root, target) as lease:
                yield lease

        def execute(executable, environment, *arguments, lease, **options):
            self.assertEqual(executable.path, replacement)
            self.assertEqual(environment["LD_LIBRARY_PATH"].split(os.pathsep)[0], document["library_paths"][0])
            self.assert_target_lease(self.root / "target", lease)
            return 23

        with mock.patch.object(build_cache, "target_use", publish_before_acquisition), \
                mock.patch.object(test_job_rust, "read_record", wraps=test_job_rust.read_record) as read, \
                mock.patch.object(test_job_rust, "run_executable", side_effect=execute) as run:
            self.assertEqual(test_job_rust.run(self.root, "fixture", "seeddesk-ui", "lib:seeddesk_ui",
                                              [], [], None, []), 23)
        run.assert_called_once()
        self.assertEqual(read.call_count, 2, "execution uses the record verified under the held lease")

    def test_a_moved_record_releases_the_old_target_before_acquiring_the_new_one(self):
        import build_cache
        document = test_job_rust.read_record(self.root, "fixture")
        old = Path(document["target_directory"])
        new = self.root / "target" / "replacement"
        new.mkdir()
        executable = new / "fake-tests"
        atomic_file.write_text(executable, FAKE_EXECUTABLE)
        document["target_directory"] = os.fspath(new)
        document["executables"][0]["executable"] = os.fspath(executable)
        target_use = build_cache.target_use
        events = []

        @contextlib.contextmanager
        def publish_before_acquisition(root, target):
            if target == old:
                test_job_rust.write_record(root, "fixture", document)
            with target_use(root, target) as lease:
                events.append(("acquire", target))
                try:
                    yield lease
                finally:
                    events.append(("release", target))

        def execute(found, environment, *arguments, lease, **options):
            self.assertEqual(found.path, executable)
            self.assertEqual(events, [("acquire", old), ("release", old), ("acquire", new)])
            self.assert_target_lease(new, lease)
            return 0

        with mock.patch.object(build_cache, "target_use", publish_before_acquisition), \
                mock.patch.object(test_job_rust, "run_executable", side_effect=execute) as run:
            self.assertEqual(test_job_rust.run(self.root, "fixture", "seeddesk-ui", "lib:seeddesk_ui",
                                              [], [], None, []), 0)
        run.assert_called_once()
        self.assertEqual(events[-1], ("release", new))

    def test_a_continually_moving_record_refuses_without_running_or_retaining_a_lease(self):
        import build_cache
        document = test_job_rust.read_record(self.root, "fixture")
        target_use = build_cache.target_use
        acquired, released = [], []

        @contextlib.contextmanager
        def publish_before_acquisition(root, target):
            document["target_directory"] = os.fspath(self.root / "target" / f"replacement-{len(acquired)}")
            test_job_rust.write_record(root, "fixture", document)
            with target_use(root, target) as lease:
                acquired.append(target)
                try:
                    yield lease
                finally:
                    released.append(target)

        with mock.patch.object(build_cache, "target_use", publish_before_acquisition), \
                mock.patch.object(test_job_rust, "run_executable") as run:
            with self.assertRaisesRegex(test_job_rust.RustJobError, "kept changing target directories"):
                test_job_rust.run(self.root, "fixture", "seeddesk-ui", "lib:seeddesk_ui", [], [], None, [])
        self.assertEqual(len(acquired), 3)
        self.assertEqual(released, acquired)
        run.assert_not_called()

    def test_rust_handoff_keeps_the_planned_capabilities_and_skip_receipt_key(self):
        import test_capabilities as caps
        document = test_job_rust.read_record(self.root, "fixture")
        executable = test_job_rust.find_executable(document, "seeddesk-ui", "lib", "seeddesk_ui")
        outer = {caps.CONTEXT_ENV: '{"host_absent":{"fixture-device":"fixture absent"}}',
                 caps.REPORT_KEY_ENV: "1" * 64, "SEEDDESK_TEST_FIXTURE_IDENTITIES": "1"}
        environment = test_job_rust.test_environment(self.root, document, executable, "fixture", outer)
        self.assertEqual(environment[caps.CONTEXT_ENV], outer[caps.CONTEXT_ENV])
        self.assertEqual(environment[caps.REPORT_KEY_ENV], outer[caps.REPORT_KEY_ENV])
        self.assertNotIn("SEEDDESK_TEST_FIXTURE_IDENTITIES", environment)

    def test_a_rust_job_runs_its_executable_through_the_runtime_and_is_counted(self) -> None:
        environment = {**self.environment, gate_plan.STORE_ENVIRONMENT: "/must/not/leak"}
        result = self.run_rust_ok(environment=environment)
        self.assertEqual(result.executed, 3)
        outcomes = test_job_runner.executed_checks(
            result.output_directory / test_job_runner.PROGRESS_NAME / test_job_runner.EVENTS_NAME)
        self.assertEqual(outcomes["root:seeddesk-ui::alpha::one"], "passed")
        self.assertEqual(outcomes["root:seeddesk-ui::beta::slow"], "skipped")
        seen = self.seen_env()
        self.assertEqual(seen["CARGO_PKG_NAME"], "seeddesk-ui")
        self.assertEqual(seen["CARGO_MANIFEST_DIR"], os.fspath(self.manifest.parent))
        self.assertEqual(seen["SEEDDESK_BUILD_ID"], self.checkout.head)
        self.assertEqual(seen["SEEDDESK_APP_CATALOG_JSON"],
                         os.fspath(self.root / "target" / test_job_rust.APP_CATALOG_JSON),
                         "the catalog the recorded build generated into its own target")
        self.assertNotIn(gate_plan.STORE_ENVIRONMENT, seen)
        self.assertNotIn("SEEDDESK_GATE_PROGRESS_DIRECTORY", seen)
        self.assertNotEqual(seen["HOME"], os.environ.get("HOME"))

    def test_a_rust_job_names_writable_failure_evidence_below_its_run_and_removes_it_unused(self) -> None:
        import rust_test_runtime
        self.assertEqual(test_job_rust.FAILURE_EVIDENCE_NAME, test_job_runner.FAILURE_EVIDENCE_NAME)
        self.assertEqual(rust_test_runtime.FAILURE_EVIDENCE_ENV, test_job_rust.FAILURE_EVIDENCE_ENV)
        self.assertIn(test_job_rust.FAILURE_EVIDENCE_ENV, test_job_runner.STRIPPED_ENVIRONMENT)
        # An enclosing scheduler job's SEEDDESK_TEST_FAILURE_EVIDENCE is stripped by
        # test_job_runner so inner runs still use their own output directory.
        outer_env = {**self.environment, test_job_rust.FAILURE_EVIDENCE_ENV: "/mnt/sds/worktree/.artifacts/failure-evidence"}
        unused = self.run_rust_ok(environment=outer_env)
        evidence = unused.output_directory / test_job_runner.FAILURE_EVIDENCE_NAME
        self.assertEqual(self.seen_env()[test_job_rust.FAILURE_EVIDENCE_ENV], os.fspath(evidence))
        self.assertFalse(evidence.exists(), "a run whose tests kept nothing leaves no directory")
        # The checkout, and the run's output in it, is read-only to a test;
        # only the evidence directory stays writable, and what a test kept
        # there outlives the job.
        kept = self.run_rust(only=("betamax::three",), environment=outer_env)
        self.assertTrue(kept.passed, self.job_log(kept))
        self.assertEqual(
            (kept.output_directory / test_job_runner.FAILURE_EVIDENCE_NAME / "kept").read_text(),
            "betamax::three")

    def test_a_rust_job_honors_preset_absolute_failure_evidence_over_job_output_directory(self) -> None:
        # On SDScheduler runs, SEEDDESK_JOB_OUTPUT_DIRECTORY is /mnt/sds/work (outside
        # .artifacts/) while SEEDDESK_TEST_FAILURE_EVIDENCE names the private per-run
        # bind strictly below <checkout>/.artifacts/.
        bound = "/mnt/sds/worktree/.artifacts/failure-evidence"
        self.assertEqual(
            test_job_rust.failure_evidence_directory({
                test_job_rust.JOB_OUTPUT_ENV: "/mnt/sds/work",
                test_job_rust.FAILURE_EVIDENCE_ENV: bound,
            }),
            Path(bound),
        )
        # A relative SEEDDESK_TEST_FAILURE_EVIDENCE is ignored in favor of JOB_OUTPUT_ENV.
        self.assertEqual(
            test_job_rust.failure_evidence_directory({
                test_job_rust.JOB_OUTPUT_ENV: "/checkout/.artifacts/test-jobs/runs/job/1",
                test_job_rust.FAILURE_EVIDENCE_ENV: ".artifacts/failure-evidence",
            }),
            Path("/checkout/.artifacts/test-jobs/runs/job/1/failure-evidence"),
        )
        self.assertIsNone(test_job_rust.failure_evidence_directory({
            test_job_rust.JOB_OUTPUT_ENV: "relative/work",
            test_job_rust.FAILURE_EVIDENCE_ENV: "relative/evidence",
        }))

        # End-to-end through test_job_rust.py + rust_test_runtime.py: with
        # SEEDDESK_JOB_OUTPUT_DIRECTORY outside .artifacts/ and
        # SEEDDESK_TEST_FAILURE_EVIDENCE strictly below <checkout>/.artifacts/,
        # the checkout stays read-only while the bound directory stays writable.
        work_outside = self.root.parent / "sds-work"
        work_outside.mkdir()
        bound_dir = self.root / ".artifacts" / "failure-evidence"
        bound_dir.mkdir(parents=True)
        # Verify the path satisfies seeddesk-test-seal's acceptable() /
        # checkout_artifact_directory() invariants (absolute, no `..`, real
        # non-symlink directory strictly below <checkout>/.artifacts/).
        self.assertTrue(bound_dir.is_absolute())
        self.assertNotIn("..", bound_dir.parts)
        self.assertEqual(bound_dir.parent, self.root / ".artifacts")
        self.assertFalse(bound_dir.parent.is_symlink())
        self.assertFalse(bound_dir.is_symlink())
        self.assertTrue(bound_dir.is_dir())

        base_env = {
            **self.environment,
            test_job_rust.JOB_OUTPUT_ENV: os.fspath(work_outside),
            test_job_rust.FAILURE_EVIDENCE_ENV: os.fspath(bound_dir),
        }
        # Passing run writes nothing into bound_dir or work_outside.
        passing = subprocess.run(
            [PYTHON, "-B", os.fspath(ROOT / "scripts/test_job_rust.py"),
             "--root", os.fspath(self.root), "run", "--record", "fixture",
             "--package", "seeddesk-ui", "--target", "lib:seeddesk_ui"],
            cwd=self.root, env={**base_env, test_job_rust.ONLY_ENV: "alpha::one"},
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(passing.returncode, 0, passing.stdout + passing.stderr)
        self.assertEqual(self.seen_env()[test_job_rust.FAILURE_EVIDENCE_ENV], os.fspath(bound_dir))
        self.assertEqual(list(bound_dir.iterdir()), [])
        self.assertFalse((work_outside / test_job_rust.FAILURE_EVIDENCE_NAME).exists())

        # Evidence-writing run writes into bound_dir while leaving work_outside untouched.
        completed = subprocess.run(
            [PYTHON, "-B", os.fspath(ROOT / "scripts/test_job_rust.py"),
             "--root", os.fspath(self.root), "run", "--record", "fixture",
             "--package", "seeddesk-ui", "--target", "lib:seeddesk_ui"],
            cwd=self.root, env={**base_env, test_job_rust.ONLY_ENV: "betamax::three"},
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(self.seen_env()[test_job_rust.FAILURE_EVIDENCE_ENV], os.fspath(bound_dir))
        self.assertEqual((bound_dir / "kept").read_text(), "betamax::three")
        self.assertFalse((work_outside / test_job_rust.FAILURE_EVIDENCE_NAME).exists())

    def test_a_rust_job_hands_its_tests_the_contention_seed_it_was_given_or_a_new_one(self) -> None:
        # The Flake Gate gives each pass a seed, and a person reproducing a
        # failure names one; the job's sanitized environment must carry it.
        variable = "SEEDDESK_LOCK_CONTENTION_SEED"
        self.run_rust_ok(environment={**self.environment, variable: "77"})
        self.assertEqual(self.seen_env()[variable], "77")
        self.run_rust_ok(environment={name: value for name, value in self.environment.items() if name != variable})
        self.assertTrue(self.seen_env()[variable].isdigit())

    def test_a_module_selects_by_path_never_by_substring(self) -> None:
        self.run_rust_ok("--module", "beta")
        arguments = self.seen_argv()
        self.assertEqual(arguments[:3], ["--exact", "beta::two", "beta::slow"])
        self.assertNotIn("betamax::three", arguments)
        self.run_rust("--except-module", "beta")
        self.assertEqual(self.seen_argv()[:3], ["--exact", "alpha::one", "betamax::three"])

    def test_a_selection_that_matches_nothing_or_only_ignored_tests_fails(self) -> None:
        refused = self.run_rust("--module", "gamma")
        self.assertFalse(refused.passed)
        self.assertIn("matched no test", self.job_log(refused))
        quiet = self.run_rust("--module", "beta", "--", "--skip", "beta::two")
        self.assertEqual(quiet.executed, 0)
        self.assertFalse(quiet.passed)

    def test_a_test_name_filter_is_refused_rather_than_ignored(self) -> None:
        # The selection reaches the executable as --exact names, where a
        # filter would be one more exact name matching nothing.
        for libtest in (("beta",), ("--exact", "beta::two"), ("--nocapture", "beta::two")):
            with self.subTest(libtest=libtest):
                refused = self.run_rust("--module", "beta", "--", *libtest)
                self.assertEqual((refused.exit_status, refused.executed), (2, 0))
                log = self.job_log(refused)
                self.assertIn("takes no test-name filter or --exact", log)
                self.assertIn("make job ID=tests-fixture ONLY=", log)
        self.assertEqual(test_job_rust.libtest_filters(["--skip", "beta::two", "--test-threads", "2"]), [])

    def test_only_narrows_a_rust_job_within_its_own_selection(self) -> None:
        result = self.run_rust_ok("--module", "beta", only=("beta::two",))
        self.assertEqual(result.executed, 1)
        self.assertEqual(self.seen_argv()[:2], ["--exact", "beta::two"])
        self.run_rust_ok(only=("alpha",))
        self.assertEqual(self.seen_argv()[:2], ["--exact", "alpha::one"])
        outside = self.run_rust("--module", "beta", only=("alpha",))
        self.assertFalse(outside.passed, "a narrowing never widens the job's own selection")
        self.assertEqual((outside.exit_status, outside.executed), (2, 0))
        log = self.job_log(outside)
        self.assertIn("matched no test", log)
        self.assertNotIn("    alpha::one", log, "suggest only tests within the job's own selection")

    def test_a_rust_focus_runs_its_tests_and_one_that_names_none_runs_the_whole_selection(self) -> None:
        self.run_rust_ok(focus=("beta",))
        self.assertEqual(self.seen_argv()[:3], ["--exact", "beta::two", "beta::slow"],
                         "the changed module's tests, never a module whose name merely starts the same")
        whole = self.run_rust_ok("--module", "beta", focus=("gamma",))
        self.assertEqual(self.seen_argv()[:3], ["--exact", "beta::two", "beta::slow"],
                         "a focus naming no test runs the job's own whole selection")
        self.assertIn("names no test of this job", self.job_log(whole))

    def test_a_focus_leaves_out_a_graph_holding_none_of_its_tests(self) -> None:
        directories = self.shared_record()
        write_script(directories[1] / "fake-tests", FAKE_EXECUTABLE.replace('"alpha::one", ', ""))
        self.run_ok(job("tests-shared-fixture", "tests", self.shared_command()), focus=("alpha",))
        self.assertEqual(self.seen_argv(directories[0])[:2], ["--exact", "alpha::one"])
        self.assertFalse((directories[1] / "argv.json").exists(), "a graph without a focused test is left out")

    def test_an_empty_rust_only_names_full_paths_without_running_the_executable(self) -> None:
        definition = job("tests-fixture", "tests", self.command("--module", "beta"))
        for entry in ("two", "beta::twp", "workspace::tests::sandbox::two"):
            with self.subTest(entry=entry):
                refused = self.run_job(definition, only=(entry,))
                self.assertFalse(refused.passed)
                self.assertEqual((refused.exit_status, refused.executed), (2, 0))
                log = self.job_log(refused)
                self.assertIn("matched no test", log)
                self.assertIn("full test paths or path prefixes", log)
                self.assertIn("    beta::two", log)
                self.assertNotIn("alpha::one", log)
                self.assertNotIn("betamax::three", log)
                self.assertFalse((self.bin / "argv.json").exists(), "listing tests never executes them")
        result = self.run_ok(definition, only=("beta::two", "missing"))
        self.assertEqual(result.executed, 1)
        self.assertEqual(self.seen_argv()[:2], ["--exact", "beta::two"])

    def test_an_empty_rust_job_selection_has_no_only_suggestions(self) -> None:
        refused = self.run_rust("--module", "gamma", only=("alpha",))
        self.assertEqual((refused.exit_status, refused.executed), (2, 0))
        log = self.job_log(refused)
        self.assertIn("selection contains no tests to suggest", log)
        self.assertNotIn("alpha::one", log)

    def test_a_rust_test_runs_with_its_jobs_admission_and_lease(self) -> None:
        """A sealed test refuses to start a copy of its executable outside a
        job the Test Worker Pool admitted, so the runner hands the test the
        job's admission and lease, and nothing of the narrowing."""

        environment = {**self.environment, ADMITTED_ENV: "7",
                       LEASE_ENV: "1:3760:1024:1024:c0ffee:/a/lease",
                       test_job_runner.ONLY_ENVIRONMENT: "alpha"}
        self.run_rust_ok(environment=environment)
        seen = self.seen_env()
        self.assertEqual(seen[ADMITTED_ENV], "7")
        self.assertEqual(seen[LEASE_ENV], "1:3760:1024:1024:c0ffee:/a/lease")
        self.assertNotIn(test_job_runner.ONLY_ENVIRONMENT, seen)

    def test_a_test_list_runs_exactly_what_it_registers(self) -> None:
        listing = self.root / "target" / "list.toml"
        atomic_file.write_text(listing, '[[target]]\nkind = "bin"\nname = "listed"\ntests = ["alpha::one"]\n')
        result = self.run_rust_ok("--test-list", "target/list.toml", target="bin:listed")
        self.assertEqual(result.executed, 1)
        atomic_file.write_text(listing, '[[target]]\nkind = "bin"\nname = "listed"\ntests = ["alpha::gone"]\n')
        refused = self.run_rust("--test-list", "target/list.toml", target="bin:listed")
        self.assertFalse(refused.passed)
        self.assertIn("does not have: alpha::gone", self.job_log(refused))
        unregistered = self.run_rust("--test-list", "target/list.toml")
        self.assertFalse(unregistered.passed)
        self.assertIn("registers no test of the lib target seeddesk_ui", self.job_log(unregistered))
        atomic_file.write_text(listing, '[[target]]\nkind = "library"\nname = "listed"\ntests = ["alpha::one"]\n')
        malformed = self.run_rust("--test-list", "target/list.toml", target="bin:listed")
        self.assertFalse(malformed.passed)
        self.assertIn("is unusable", self.job_log(malformed))

    def shared_record(self, *, failing: int | None = None) -> list[Path]:

        manifest = ROOT / "crates" / "apps" / "seeddesk-app-ui" / "Cargo.toml"
        directories = []
        entries = []
        for index in range(2):
            directory = self.root / "target" / f"graph-{index}"
            executable = write_script(directory / "fake-tests",
                                      FAILING_EXECUTABLE if index == failing else FAKE_EXECUTABLE)
            directories.append(directory)
            entries.append({"invocation": 0, "graph": index, "package": "seeddesk-app-ui",
                            "manifest_path": os.fspath(manifest), "kind": "lib", "name": "seeddesk_app_ui",
                            "executable": os.fspath(executable)})
        write_json(test_job_rust.record_path(self.root, "shared-fixture"), {
            "schema": test_job_rust.RECORD_SCHEMA, "app": None, "shared": "seeddesk-app-ui",
            "target_directory": os.fspath(self.root / "target"), "invocations": ["-p seeddesk-app-ui"],
            "library_paths": [],
            "graphs": [{"identity": "a" * 64, "apps": ["calculator", "notepad"]},
                       {"identity": "b" * 64, "apps": ["seedterm"]}],
            "executables": entries,
        }, indent=None)
        return directories

    def shared_command(self) -> str:
        return " ".join([
            PYTHON, "-B", shlex.quote(os.fspath(ROOT / "scripts/test_job_rust.py")),
            "--root", shlex.quote(os.fspath(self.root)), "run", "--record", "shared-fixture",
            "--package", "seeddesk-app-ui", "--target", "lib:seeddesk_app_ui",
        ])

    def test_a_shared_crates_tests_run_once_in_every_graph_as_an_app_runs_them(self) -> None:
        directories = self.shared_record()
        result = self.run_ok(job("tests-shared-fixture", "tests", self.shared_command()))
        log = self.job_log(result)
        self.assertIn("Graph 1 of 2, as calculator, notepad build seeddesk-app-ui:", log)
        self.assertIn("Graph 2 of 2, as seedterm builds seeddesk-app-ui:", log)
        outcomes = test_job_runner.executed_checks(
            result.output_directory / test_job_runner.PROGRESS_NAME / test_job_runner.EVENTS_NAME)
        self.assertEqual(outcomes["app:seeddesk-app-ui::alpha::one"], "passed")
        for directory in directories:
            seen = self.seen_env(directory)
            self.assertEqual(seen["SEEDDESK_APP_BUILD_ID"], self.checkout.head,
                             "each graph runs with the environment an app's run of it had")
            self.assertEqual(seen["SEEDDESK_SHARED_BUILD_ID"], self.checkout.head,
                             "a shared crate's tests are told the SeedDesk commit they were compiled from")
            self.assertNotIn("SEEDDESK_APP_CATALOG_JSON", seen)

    def test_a_graph_that_fails_fails_the_job_and_every_other_graph_still_runs(self) -> None:
        directories = self.shared_record(failing=0)
        result = self.run_job(job("tests-shared-fixture", "tests", self.shared_command()))
        self.assertFalse(result.passed)
        self.assertTrue((directories[1] / "argv.json").is_file(), "the graph after a failing one still runs")

    def test_every_graph_of_a_shared_record_holds_the_target(self) -> None:
        self.shared_record()
        document = test_job_rust.read_record(self.root, "shared-fixture")
        found = test_job_rust.find_executables(document, "seeddesk-app-ui", "lib", "seeddesk_app_ui")
        self.assertEqual([apps for apps, _executable in found], [("calculator", "notepad"), ("seedterm",)])
        document["executables"] = [entry for entry in document["executables"] if entry["graph"] == 0]
        with self.assertRaisesRegex(test_job_rust.RustJobError, "in the graph of seedterm: the record holds no lib "
                                                                "target 'seeddesk_app_ui'"):
            test_job_rust.find_executables(document, "seeddesk-app-ui", "lib", "seeddesk_app_ui")
        # Any other record is one executable, built in no graph of its own.
        plain = test_job_rust.read_record(self.root, "fixture")
        self.assertEqual([apps for apps, _executable in test_job_rust.find_executables(
            plain, "seeddesk-ui", "lib", "seeddesk_ui")], [()])

    def test_a_record_must_name_one_executable_that_exists(self) -> None:
        document = test_job_rust.read_record(self.root, "fixture")
        with self.assertRaisesRegex(test_job_rust.RustJobError, "more than one"):
            test_job_rust.find_executable(document, "seeddesk-ui", "bin", "twice")
        with self.assertRaisesRegex(test_job_rust.RustJobError, "no lib target"):
            test_job_rust.find_executable(document, "seeddesk-ui", "lib", "absent")
        with self.assertRaisesRegex(test_job_rust.RustJobError, "has not run"):
            test_job_rust.read_record(self.root, "never-built")

    def test_selection_rules(self) -> None:
        names = ["a::x", "a::y", "ab::z", "c::a::w"]
        self.assertIsNone(test_job_rust.select(names, [], [], None))
        self.assertEqual(test_job_rust.select(names, ["a"], [], None), ["a::x", "a::y"])
        self.assertEqual(test_job_rust.select(names, [], ["a"], None), ["ab::z", "c::a::w"])
        self.assertEqual(test_job_rust.select(names, ["c::a"], [], None), ["c::a::w"])
        with self.assertRaises(test_job_rust.RustJobError):
            test_job_rust.select(names, [], [], ["a::x", "missing"])


class OnlySuggestionTests(unittest.TestCase):
    def test_short_names_from_the_reported_jobs_name_the_full_paths(self) -> None:
        names = ["frontend::tests::hosted_app_gates::with_worktree",
                 "frontend::tests::hosted_app_gates::without_worktree",
                 "workspace::app_worktrees_tests::opens_at_clone_tip",
                 "manager::tests::daemon::a_moved_out_app_lands_as_the_first_commit"]
        for entry in ("hosted_app_gates", "app_worktrees_tests", "a_moved_out_app"):
            with self.subTest(entry=entry):
                message = only_suggestions.hints(names, [entry], "::")
                suggested = [line.strip() for line in message.splitlines() if line.startswith("    ")]
                self.assertEqual(suggested, sorted(name for name in names if entry in name))

    def test_suggestions_are_bounded_unique_and_deterministic(self) -> None:
        names = [f"module::test_status_{index:02}" for index in range(14)]
        forward = only_suggestions.hints(names, ["status", "status"], "::")
        backward = only_suggestions.hints([*reversed(names), names[0]], ["status"], "::")
        self.assertEqual(forward, backward)
        suggested = [line.strip() for line in forward.splitlines() if line.startswith("    ")]
        self.assertEqual(suggested, names[:10])
        self.assertIn("showing 10 of 14", forward)

    def test_a_typo_ranks_the_closest_test_first_by_edit_distance(self) -> None:
        names = ["other::completely_different", "frontend::tests::hosted_app_gates::with_worktree"]
        message = only_suggestions.hints(names, ["hosted_app_gats"], "::")
        self.assertIn("closest full paths by edit distance", message)
        suggested = [line.strip() for line in message.splitlines() if line.startswith("    ")]
        self.assertEqual(suggested[0], names[1])

    def test_each_entry_gets_its_own_suggestions(self) -> None:
        message = only_suggestions.hints(["one::alpha", "two::beta"], ["alpha", "beta"], "::")
        self.assertIn("ONLY=alpha:", message)
        self.assertIn("ONLY=beta:", message)
        self.assertIn("    one::alpha", message)
        self.assertIn("    two::beta", message)


class ToolTests(unittest.TestCase):
    def test_persistent_filesystem_custody_only_forwards_to_the_runtime(self):
        self.assertIn(persistent_fs.ROOT_ENV, test_job_rust.PASSED_THROUGH)
        self.assertIn(persistent_fs.ROOT_ENV, test_job_runner.STRIPPED_ENVIRONMENT)
        self.assertNotIn(persistent_fs.REQUEST_ENV, test_job_rust.PASSED_THROUGH)

    def test_a_checked_test_build_never_compiles_where_a_production_build_does(self) -> None:
        # A checked `cargo test --no-run` links the package's executables too,
        # and would replace the production ones a VM job boots and a gate
        # hands over; an app's payload target would lose its payload the same way.
        import app_catalog

        apps = app_catalog.load_catalog(ROOT)
        self.assertTrue(apps)
        checked = ROOT / test_job_rust.CHECKED_TARGET_DIRECTORY
        self.assertEqual(test_job_rust.target_directory(ROOT, None), checked / "root")
        for app in apps[:3]:
            with self.subTest(app=app.identifier):
                directory = test_job_rust.target_directory(ROOT, app.identifier)
                # Apart from the `app-<id>` target its Clippy job and doctests
                # compile in under the checkout's own name.
                self.assertEqual(directory, checked / f"test-app-{app.identifier}")
                self.assertNotEqual(directory, app_catalog.app_target_directory(ROOT / "target", app))
        self.assertEqual(test_job_rust.target_directory(ROOT, None, "root-mutator"), checked / "root-mutator")
        for refused in ("mutator", "root-", "rootx", "root-a/b", "app-calculator"):
            with self.subTest(target_name=refused), self.assertRaises(test_job_rust.RustJobError):
                test_job_rust.target_directory(ROOT, None, refused)
        with self.assertRaises(test_job_rust.RustJobError):
            test_job_rust.target_directory(ROOT, apps[0].identifier, "root-mutator")
        definitions = test_job_model.definitions_document(ROOT)
        for entry in definitions["jobs"]:
            command = entry["command"]
            if " clippy" in command or " test " in command:
                with self.subTest(job=entry["id"]):
                    self.assertIn("/target/seeddesk-checked-tests/", command,
                                  "checked compilations share their own target, apart from production")

    def test_no_root_test_build_waits_for_another_compilation_on_a_shared_target(self) -> None:
        # Cargo locks each target directory exclusively, so each test build gets its own target
        # separate from the shared workspace Clippy target and per-crate
        # private-text/client-input/filesystem Clippy targets.
        parser = test_job_rust.argument_parser()
        builds: dict[str, Path] = {}
        checked = ROOT / test_job_rust.CHECKED_TARGET_DIRECTORY
        clippy: set[Path] = set()
        for entry in test_job_model.definitions_document(ROOT)["jobs"]:
            words = shlex.split(entry["command"])
            if "scripts/test_job_rust.py" in words and "build" in words:
                arguments = words[words.index("scripts/test_job_rust.py") + 1:]
                arguments = arguments[:next((index for index, word in enumerate(arguments)
                                             if word in ("&&", "||", ";")), len(arguments))]
                parsed = parser.parse_args(arguments)
                if parsed.app is None and parsed.shared is None:
                    builds[entry["id"]] = test_job_rust.target_directory(ROOT, None, parsed.target_name)
            elif "./scripts/cargo.sh" in words and "clippy" in words and "--app-directory" not in words \
                    and "--manifest-path" not in words:
                target = Path(words[words.index("--target-dir") + 1].replace("$PWD", os.fspath(ROOT)))
                package = words[words.index("-p") + 1]
                expected = {
                    "seeddesk-private-text": "root-private-text-clippy",
                    "seeddesk-client-input": "root-client-input-clippy",
                    "seeddesk-filesystem": "root-filesystem-clippy",
                    "seeddesk-tool-sandbox": "root-tool-sandbox-clippy",
                }.get(package, "root-clippy")
                self.assertEqual(target, checked / expected, entry["id"])
                clippy.add(target)
        self.assertGreaterEqual(len(builds), 5)
        self.assertEqual(len(set(builds.values())), len(builds), f"root test builds share a target: {builds}")
        self.assertEqual(clippy, {
            checked / "root-clippy", checked / "root-private-text-clippy",
            checked / "root-client-input-clippy",
            checked / "root-filesystem-clippy",
            checked / "root-tool-sandbox-clippy",
        })
        self.assertTrue(
            clippy.isdisjoint(builds.values()),
            f"Clippy and test builds share a target: {clippy & set(builds.values())}",
        )

    def _run_checkpoint_module(self, filename: str, source: str, env: dict[str, str]) -> None:
        directory = temp_dir(self)
        write_file(directory / filename, textwrap.dedent(source))
        completed = subprocess.run(
            [PYTHON, "-B", os.fspath(ROOT / "scripts/checkpoint_unittest.py"),
             "--start-directory", os.fspath(directory), "--pattern", filename],
            env=env, capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)

    def test_test_runners_hide_the_proof_store_from_tests(self) -> None:
        import checkpoint_unittest
        import rust_test_runtime

        self.assertEqual(rust_test_runtime.PROOF_STORE_ENV, gate_plan.STORE_ENVIRONMENT)
        self.assertEqual(checkpoint_unittest.PROOF_STORE_ENV, gate_plan.STORE_ENVIRONMENT)
        self.assertEqual(rust_test_runtime.COMPONENT_STORE_ENV, component_store.STORE_ENVIRONMENT)
        self.assertEqual(checkpoint_unittest.COMPONENT_STORE_ENV, component_store.STORE_ENVIRONMENT)
        self.assertEqual(rust_test_runtime.COMPONENT_STORE_READ_ONLY_ENV,
                         component_store.READ_ONLY_STORE_ENVIRONMENT)
        self.assertEqual(checkpoint_unittest.COMPONENT_STORE_READ_ONLY_ENV,
                         component_store.READ_ONLY_STORE_ENVIRONMENT)
        self.assertIn(component_store.READ_ONLY_STORE_ENVIRONMENT, rust_test_runtime.OBSERVER_ENVIRONMENT)
        self.assertIn(gate_plan.STORE_ENVIRONMENT, rust_test_runtime.OBSERVER_ENVIRONMENT)
        self.assertIn(gate_plan.STORE_ENVIRONMENT, test_job_runner.STRIPPED_ENVIRONMENT)
        env = clean_environ(
            drop_names=tuple(n for n in test_job_runner.STRIPPED_ENVIRONMENT if n != gate_plan.STORE_ENVIRONMENT),
            extra={gate_plan.STORE_ENVIRONMENT: "/must/not/leak",
                   component_store.STORE_ENVIRONMENT: "/must/not/leak/either"},
        )
        self._run_checkpoint_module("test_store.py", f"""\
            import os, unittest

            class Store(unittest.TestCase):
                def test_the_store_is_hidden(self):
                    self.assertNotIn({gate_plan.STORE_ENVIRONMENT!r}, os.environ)
                    self.assertNotIn({component_store.STORE_ENVIRONMENT!r}, os.environ)
        """, env)

    def test_python_tests_do_not_inherit_the_persons_agent_provider_state(self) -> None:
        import checkpoint_unittest

        names = ("CLAUDE_CONFIG_DIR", "CODEX_HOME")
        self.assertEqual(checkpoint_unittest.PROVIDER_STATE_ENV, names)
        child = f"import os; assert not any(n in os.environ for n in {names!r})"
        self._run_checkpoint_module("test_provider_state.py", f"""\
            import os, subprocess, sys, unittest

            class ProviderState(unittest.TestCase):
                def test_no_provider_state_is_inherited(self):
                    for name in {names!r}:
                        self.assertNotIn(name, os.environ)
                    subprocess.run([sys.executable, '-c', {child!r}], check=True)
        """, {**os.environ, **{name: "/must/not/leak/" + name for name in names}})

    def test_python_fixtures_and_children_do_not_inherit_the_outer_chats_pool_identity(self) -> None:
        import checkpoint_unittest

        name = MUTATOR_BRANCH_ENV
        self.assertEqual(checkpoint_unittest.MUTATOR_BRANCH_ENV, name)
        self._run_checkpoint_module("test_identity.py", f"""\
            import os, subprocess, sys, unittest

            class Identity(unittest.TestCase):
                def test_only_the_fixture_supplies_a_chat(self):
                    self.assertNotIn({name!r}, os.environ)
                    subprocess.run([sys.executable, '-c',
                        {('import os; assert ' + repr(name) + ' not in os.environ')!r}], check=True)
        """, {**os.environ, name: "mutator/" + "a" * 32 + "/chat-1"})

    def test_a_job_learns_its_cgroup_and_no_test_inherits_it(self) -> None:
        """The pool names a job its divided cgroup so the Rust test runtime can
        give each test a cgroup of its own; a test that started a runtime or
        a gate of its own would otherwise make cgroups in the real job's."""

        import checkpoint_unittest
        import rust_test_runtime

        name = JOB_TEST_CGROUP_ENV
        self.assertEqual(rust_test_runtime.TEST_CGROUP_ENV, name)
        self.assertEqual(checkpoint_unittest.TEST_CGROUP_ENV, name)
        self.assertIn(name, rust_test_runtime.OBSERVER_ENVIRONMENT)
        self.assertNotIn(name, test_job_runner.STRIPPED_ENVIRONMENT, "the job's own runtime needs it")
        self.assertIn(name, test_job_rust.PASSED_THROUGH,
                      "a Rust tests job hands its runtime a sanitized environment")
        job_ = test_job_model.Job(id="tests-fixture", kind="tests", command="true", description="A job.")
        directory = temp_dir(self)
        environment = test_job_runner.job_environment({name: "/cgroup/job-3"}, job_, directory, directory)
        self.assertEqual(environment[name], "/cgroup/job-3")
        env = clean_environ(drop_names=tuple(test_job_runner.STRIPPED_ENVIRONMENT), extra={name: "/must/not/leak"})
        self._run_checkpoint_module("test_cgroup.py", f"""\
            import os, unittest

            class Cgroup(unittest.TestCase):
                def test_the_jobs_cgroup_is_hidden(self):
                    self.assertNotIn({name!r}, os.environ)
        """, env)

    def test_a_job_command_lowers_its_parallelism_and_never_raises_it(self) -> None:
        """A job whose memory grows with how much of it runs at once declares
        a ceiling in its command; where the pool admitted fewer, or the
        process may use fewer CPUs, it keeps that."""

        for name in (test_job_rust.TEST_THREADS_ENV, test_job_rust.CARGO_JOBS_ENV):
            for admitted, expected in (("24", "12"), ("12", "12"), ("8", "8")):
                with self.subTest(name=name, admitted=admitted):
                    environment = {name: admitted}
                    test_job_rust.at_most(environment, name, 12)
                    self.assertEqual(environment[name], expected)
            environment = {}
            with mock.patch.object(test_job_rust.os, "sched_getaffinity", return_value=set(range(6))):
                test_job_rust.at_most(environment, name, 12)
            self.assertEqual(environment[name], "6", "with nothing admitted, the CPUs this process may use")
            environment = {"SEEDDESK_TEST_WORKER_CPUS": "3"}
            with mock.patch.object(test_job_rust.os, "sched_getaffinity", return_value=set(range(6))):
                test_job_rust.at_most(environment, name, 12)
            self.assertEqual(environment[name], "3", "worker CPU admission caps parallelism below host affinity")
            environment = {name: "24"}
            test_job_rust.at_most(environment, name, None)
            self.assertEqual(environment, {name: "24"}, "a command without a ceiling changes nothing")
        gib = 1024 * 1024 * 1024
        self.assertEqual(test_job_rust.effective_build_cargo_jobs_ceiling(None, total_ram_bytes=8 * gib), 2)
        self.assertEqual(test_job_rust.effective_build_cargo_jobs_ceiling(12, total_ram_bytes=8 * gib), 2)
        self.assertEqual(
            test_job_rust.effective_build_cargo_jobs_ceiling(None, fault_executables=True, total_ram_bytes=8 * gib),
            1,
        )
        self.assertEqual(
            test_job_rust.effective_build_cargo_jobs_ceiling(12, fault_executables=True, total_ram_bytes=8 * gib),
            1,
        )
        self.assertIsNone(test_job_rust.effective_build_cargo_jobs_ceiling(None, total_ram_bytes=16 * gib))
        self.assertEqual(
            test_job_rust.effective_build_cargo_jobs_ceiling(12, fault_executables=True, total_ram_bytes=16 * gib),
            12,
        )
        parser = test_job_rust.argument_parser()
        self.assertEqual(parser.parse_args(["build", "--record", "r", "--cargo-jobs-at-most", "12",
                                            "--invocation", "-p x"]).cargo_jobs_at_most, 12)
        self.assertEqual(parser.parse_args(["run", "--record", "r", "--package", "p", "--target", "bin:p",
                                            "--test-threads-at-most", "12"]).test_threads_at_most, 12)
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            parser.parse_args(["run", "--record", "r", "--package", "p", "--target", "bin:p",
                               "--test-threads-at-most", "0"])

    def test_only_a_build_job_learns_where_the_runtime_component_store_is(self) -> None:
        base = {component_store.STORE_ENVIRONMENT: "/store", gate_plan.STORE_ENVIRONMENT: "/proofs"}
        with tempfile.TemporaryDirectory() as directory:
            for kind, told in (("build", True), ("tests", False), ("vm", False), ("check", False)):
                with self.subTest(kind=kind):
                    job = test_job_model.Job(id=f"job-{kind}", kind=kind, command="true", description="A job.")
                    environment = test_job_runner.job_environment(base, job, Path(directory), Path(directory))
                    self.assertEqual(component_store.STORE_ENVIRONMENT in environment, told)
                    self.assertNotIn(gate_plan.STORE_ENVIRONMENT, environment)

    def test_a_checkouts_build_identity_is_its_head_marked_when_edited(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            checkout = Checkout(Path(directory))
            self.assertEqual(test_job_rust.checkout_build_id(checkout.root), checkout.head)
            atomic_file.write_text(checkout.root / "edited.txt", "edit\n")
            self.assertEqual(test_job_rust.checkout_build_id(checkout.root), checkout.head + "-dirty")
            (checkout.root / "edited.txt").unlink()
            (checkout.root / ".artifacts").mkdir()
            atomic_file.write_text(checkout.root / ".artifacts" / "log", "output\n")
            self.assertEqual(test_job_rust.checkout_build_id(checkout.root), checkout.head)


class AppProbeTests(unittest.TestCase):
    """Verifies which payload, target directory, and build identity test_job_apps.py probe passes to
    catalog checks (the catalog checks themselves are tested elsewhere).
    """

    def test_the_probe_holds_the_catalogued_payload_to_this_checkouts_identity(self) -> None:
        app = mock.Mock(identifier="calculator")
        root = Path("/checkout")
        payload = root / "target" / "seeddesk-app-targets" / "calculator" / "release" / "calculator"
        catalog = test_job_apps.app_catalog
        with mock.patch.object(catalog, "load_changed_apps", return_value=(app,)) as load, \
                mock.patch.object(catalog, "validate_artifacts") as artifacts, \
                mock.patch.object(catalog, "validate_artifact_build_identity") as identity, \
                mock.patch.object(catalog, "app_artifact", return_value=payload), \
                mock.patch.object(test_job_apps, "shared_identity_problem", return_value=None) as shared, \
                mock.patch.object(test_job_apps, "checkout_build_id", return_value="abc-dirty"):
            test_job_apps.probe(root, "calculator")
        load.assert_called_once_with(root, {"calculator"})
        artifacts.assert_called_once_with(root / "target", (app,))
        identity.assert_called_once_with(root, root / "target", app, "abc-dirty")
        # Its shared crates are this checkout's, whichever repository the app is.
        shared.assert_called_once_with(payload, "abc-dirty")

    @staticmethod
    def _elf_with_section(directory: Path, name: str, section_name: str, data: bytes | None) -> Path:
        executable = directory / name
        if data is None:
            subprocess.run(["/usr/bin/objcopy", "/bin/true", os.fspath(executable)], check=True)
            return executable
        contents = write_file(directory / f"{name}.section", data)
        subprocess.run(["/usr/bin/objcopy", "--add-section", f"{section_name}={contents}",
                        "/bin/true", os.fspath(executable)], check=True)
        return executable

    def shared_payload(self, directory: Path, name: str, identity: str | None) -> Path:

        build_identity = test_job_apps.build_identity
        data = None if identity is None else (
            build_identity.SHARED_MARKER + identity.encode("ascii").ljust(build_identity.FIELD_BYTES, b"\0"))
        return self._elf_with_section(directory, name, build_identity.SHARED_SECTION_NAME, data)

    def test_a_payload_must_name_this_checkout_as_the_source_of_its_shared_crates(self) -> None:
        here = "1" * 40
        directory = temp_dir(self)
        self.assertIsNone(test_job_apps.shared_identity_problem(
            self.shared_payload(directory, "here", here), here))
        # An app that links no shared crate's slot has nothing to name.
        self.assertIsNone(test_job_apps.shared_identity_problem(
            self.shared_payload(directory, "plain", None), here))
        for name, carried in (("elsewhere", "2" * 40), ("unstamped", "")):
            problem = test_job_apps.shared_identity_problem(
                self.shared_payload(directory, name, carried), here)
            self.assertIsNotNone(problem, name)
            self.assertIn(f"not this checkout's '{here}'", problem)
            self.assertIn("--shared-build-id", problem)

    def test_an_app_the_catalog_does_not_hold_fails_with_a_plain_reason(self) -> None:
        catalog = test_job_apps.app_catalog
        artifacts = mock.Mock()
        with patch_attrs(catalog, load_changed_apps=lambda *a, **kw: (), validate_artifacts=artifacts), \
                mock.patch("sys.stderr", new_callable=io.StringIO) as stderr:
            status = test_job_apps.main(["probe", "nothing"])
        self.assertEqual(status, 1)
        self.assertEqual(stderr.getvalue(),
                         "App release check: app 'nothing' is not a catalogued repository app\n")
        artifacts.assert_not_called()

    def payload(self, directory: Path, name: str, section: bytes | None) -> Path:

        return self._elf_with_section(directory, name, test_job_apps.FRAME_STALL_SECTION.decode(), section)

    def test_the_probe_looks_for_the_mark_the_shared_crate_keeps(self) -> None:
        # The probe and `seeddesk-app-ui` name the one section and mark; a
        # drift between them would refuse every app that draws a window.
        source = (ROOT / "crates/apps/seeddesk-app-ui/src/stall.rs").read_text(encoding="utf-8")
        self.assertIn(f'#[link_section = "{test_job_apps.FRAME_STALL_SECTION.decode()}"]', source)
        self.assertIn(f'b"{test_job_apps.FRAME_STALL_MARKER.decode()}"', source)
        self.assertEqual(len(test_job_apps.FRAME_STALL_MARKER), 32)
        self.assertIn("[u8; 32]", source)

    def test_a_payload_records_its_frame_stalls_only_with_the_mark_in_its_section(self) -> None:
        directory = temp_dir(self)
        marked = self.payload(directory, "marked", test_job_apps.FRAME_STALL_MARKER)
        self.assertTrue(test_job_apps.records_frame_stalls(marked))
        self.assertFalse(test_job_apps.records_frame_stalls(
            self.payload(directory, "other", b"SEEDDESK_SOMETHING_ELSE_ALTOGETH")))
        self.assertFalse(test_job_apps.records_frame_stalls(self.payload(directory, "plain", None)))
        write_file(directory / "script", b"#!/bin/sh\n")
        with self.assertRaisesRegex(test_job_apps.app_catalog.CatalogError, "cannot be read as an executable"):
            test_job_apps.records_frame_stalls(directory / "script")

    def test_an_app_that_draws_a_window_must_record_its_frame_stalls(self) -> None:
        catalog = test_job_apps.app_catalog
        directory = temp_dir(self)
        payloads = {"marked": self.payload(directory, "marked", test_job_apps.FRAME_STALL_MARKER),
                    "plain": self.payload(directory, "plain", None)}
        for payload, noninteractive, unlisted, passes in (
            ("marked", False, False, True),
            ("plain", False, False, False),
            # Nothing to measure: no window, or only SeedDesk's own checks start it.
            ("plain", True, False, True),
            ("plain", False, True, True),
        ):
            with self.subTest(payload=payload, noninteractive=noninteractive, unlisted=unlisted):
                app = mock.Mock(identifier="calculator", noninteractive=noninteractive, unlisted=unlisted)
                with patch_attrs(
                    catalog,
                    load_changed_apps=lambda *a, **kw: (app,),
                    validate_artifacts=lambda *a, **kw: None,
                    validate_artifact_build_identity=lambda *a, **kw: None,
                    app_artifact=lambda *a, **kw: payloads[payload],
                ), mock.patch.object(test_job_apps, "checkout_build_id", return_value="abc"), \
                        mock.patch("sys.stdout", new_callable=io.StringIO), \
                        mock.patch("sys.stderr", new_callable=io.StringIO) as stderr:
                    status = test_job_apps.main(["probe", "calculator"])
                self.assertEqual(status, 0 if passes else 1)
                if not passes:
                    self.assertIn("records no frame stalls", stderr.getvalue())


class AppWorkloadTests(unittest.TestCase):
    """What `test_job_apps.py workloads` holds an app's declared performance
    workloads to: ignored tests its own recorded test executable really has."""

    def setUp(self) -> None:
        self.root = temp_dir(self)
        self.app = self.root / "apps" / "demo"
        write_files(self.app, {
            "src/paint.rs": "",
            "Cargo.toml": '[package]\nname = "demo"\n[[bin]]\nname = "demo"\npath = "src/main.rs"\n',
        })
        self.executable = write_script(self.root / "demo-test", textwrap.dedent("""\
            #!/bin/sh
            test "$1 $2" = "--list --ignored" || exit 3
            echo 'performance::redraw: test'
            echo 'performance::ignored_bench: bench'
            echo '2 tests, 0 benchmarks'
            """))
        test_job_rust.write_record(self.root, "app-demo", {
            "schema": test_job_rust.RECORD_SCHEMA, "app": "demo",
            "target_directory": os.fspath(self.root / "target"), "library_paths": [],
            "executables": [{"package": "demo", "kind": "bin", "name": "demo",
                             "manifest_path": os.fspath(self.app / "Cargo.toml"),
                             "executable": os.fspath(self.executable)}],
        })

    def declare(self, *tests: str) -> None:
        atomic_file.write_text(self.app / "performance.json", json.dumps({"cases": [
            {"id": f"demo.{index}", "package": "app:demo", "test": test, "component": "app:demo",
             "units": "frames", "description": "Draw", "sources": ["src/paint.rs"], "tags": []}
            for index, test in enumerate(tests)]}))

    def check(self) -> int:
        with mock.patch.object(test_job_apps, "test_environment", return_value={"PATH": "/usr/bin:/bin"}), \
                mock.patch.object(test_job_apps, "checkout_build_id", return_value="abc"):
            return test_job_apps.check_workloads(self.root, "app-demo", self.app)

    def test_an_app_without_workloads_has_nothing_to_hold(self) -> None:
        # Not even a record: an app that declares no workload needs no executable.
        (test_job_rust.record_path(self.root, "app-demo")).unlink()
        self.assertEqual(self.check(), 0)

    def test_every_declared_workload_is_an_ignored_test_of_the_apps_bin_target(self) -> None:
        self.declare("performance::redraw")
        self.assertEqual(self.check(), 1)
        for test in ("performance::removed", "performance::ignored_bench"):
            with self.subTest(test=test):
                self.declare("performance::redraw", test)
                with self.assertRaisesRegex(test_job_apps.UnitError, r"demo\.1; mark each #\[test\]"):
                    self.check()

    def test_a_record_without_the_bin_target_says_so(self) -> None:
        self.declare("performance::redraw")
        atomic_file.write_text(self.app / "Cargo.toml",
                               '[package]\nname = "demo"\n[[bin]]\nname = "other"\npath = "src/main.rs"\n')
        with self.assertRaisesRegex(test_job_apps.UnitError, "hold 0 of bin target 'other'"):
            self.check()



class AppUnitTests(unittest.TestCase):
    """What `test_job_apps.py unit` says an app's unit goal runs: the
    invocations its `standard_jobs` declare, which its gate job compiles too."""

    def unit(self, document) -> tuple[int, str, str]:
        with tempfile.TemporaryDirectory() as directory:
            if document is not None:
                atomic_file.write_text(Path(directory) / test_job_model.DEFINITIONS_FILE,
                                       document if isinstance(document, str) else json.dumps(document))
            with mock.patch("sys.stdout", new_callable=io.StringIO) as stdout, \
                    mock.patch("sys.stderr", new_callable=io.StringIO) as stderr:
                status = test_job_apps.main(["unit", directory])
        return status, stdout.getvalue(), stderr.getvalue()

    def test_the_declared_invocations_are_printed_in_order(self) -> None:
        declared = {"standard_jobs": {"unit": ["--all-targets", "--all-targets -p demo-probe", "-p shared"]}}
        self.assertEqual(self.unit(declared), (0, "--all-targets\n--all-targets -p demo-probe\n-p shared\n", ""))

    def test_an_app_without_a_readable_unit_goal_fails_with_a_plain_reason(self) -> None:
        for document in (None, "{not json", {"jobs": []}, {"standard_jobs": {"unit": []}},
                         {"standard_jobs": {"unit": ["--all-targets; reboot"]}}):
            with self.subTest(document=document):
                status, out, err = self.unit(document)
                self.assertEqual((status, out), (1, ""))
                self.assertTrue(err.startswith("App unit goal: "), err)

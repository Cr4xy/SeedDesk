"""The real command boundary is identical with and without the progress observer."""
from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
from repo_test_support import (
    ManagedPipe, ROOT, clean_environ, enter_patches, read_json, read_jsonl,
    retire_process, temp_dir, write_file, write_script,
)

from contextlib import contextmanager
import errno
import itertools
import json
import os
from pathlib import Path
import select
import selectors
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

from process_scope import current_children, descendant_scope, subreaper, supervise
import process_scope
import rust_test_runtime
from rust_test_runtime import (
    CONTENTION_SEED_ENV, JOB_SCRATCH_ENV, OBSERVER_ENVIRONMENT, TEMPORARY_NAME, PerTestPlan,
    PrivateDirectories, per_test_plan,
)
import checkpoint_unittest
import python_test_cgroup as cgroup_fixture


def _enter_process_scope(case: unittest.TestCase) -> None:
    case.enterContext(subreaper())
    case.enterContext(descendant_scope())


def _receipt_file(case: unittest.TestCase, payload: bytes = b"inherited receipt"):
    receipt = case.enterContext(tempfile.TemporaryFile())
    receipt.write(payload)
    receipt.flush()
    return receipt


def _runtime_environment(
    progress_dir: Path | None = None, *, drop_names: tuple[str, ...] = (),
    drop_prefixes: tuple[str, ...] = ("SEEDDESK_RESOURCE_",), progress_parent: str = "fixture",
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    updates = dict(extra or {})
    if progress_dir is not None:
        progress_dir.mkdir(parents=True, exist_ok=True)
        (progress_dir / "events.jsonl").touch()
        updates.update(SEEDDESK_GATE_PROGRESS_DIRECTORY=str(progress_dir),
                       SEEDDESK_GATE_PROGRESS_PARENT=progress_parent)
    return clean_environ(drop_names=(*OBSERVER_ENVIRONMENT, "CARGO_MAKEFLAGS", "MAKEFLAGS", *drop_names),
                         drop_prefixes=drop_prefixes, extra=updates)


def _await_pipe_message(
    case: unittest.TestCase, fd: int, expected: bytes, message: str, *, timeout: float = 30,
) -> None:
    with selectors.DefaultSelector() as selector:
        selector.register(fd, selectors.EVENT_READ)
        case.assertTrue(selector.select(timeout), message)
    # Every writer gone without a word reads as the end instead.
    case.assertEqual(os.read(fd, max(len(expected), 64)), expected, message)


def _start_session_leader(case: unittest.TestCase, script: str) -> subprocess.Popen[str]:
    leader = subprocess.Popen(["bash", "-c", script], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True, start_new_session=True)
    case.addCleanup(leader.wait)
    case.addCleanup(leader.kill)
    return leader


# What a login gives a run nobody declared a world for: another search path, locale and time zone, a
# group-writable file mask (`FOREIGN_MASK`), and no hash seed.
FOREIGN_WORLD = {"PATH": "/opt/somewhere/bin:/usr/bin:/bin", "LANG": "de_DE.UTF-8", "LANGUAGE": "de:en",
                 "LC_ALL": "tr_TR.UTF-8", "LC_TIME": "de_DE.UTF-8", "TZ": "Pacific/Kiritimati"}
FOREIGN_MASK = 0o002
# The world every job is declared (sdscheduler/src/host.cpp, `test_job_runner.JOB_UMASK`), in
# this file's own words: what a test must see whoever started its runner.
DECLARED_WORLD = {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "LANG": "C.UTF-8",
                  "LANGUAGE": None, "LC_ALL": None, "LC_TIME": None, "TZ": "UTC"}
DECLARED_MASK = 0o022
SET_DECLARED_WORLD = {name: value for name, value in DECLARED_WORLD.items() if value is not None}


class ExecutionTests(unittest.TestCase):
    def setUp(self):
        self.root = temp_dir(self)
        _enter_process_scope(self)

    def environment(self, directory: Path, *, progress=False):
        return _runtime_environment(directory if progress else None, extra={"SEEDDESK_NATIVE_TEST_CEILING": "2"})

    def executable(self, directory: Path, source: str) -> Path:
        return write_script(directory / "fixture", "#!/usr/bin/python3\n" + source)

    def start(self, command, **options):
        process = subprocess.Popen(command, **options)
        self.addCleanup(retire_process, process)
        return process

    def run_python(self, source: str, *, env=None) -> bytes:
        child = self.start([sys.executable, "-B", "-c", source], env=env,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        output, error = child.communicate(timeout=30)
        self.assertEqual(child.returncode, 0, (output + error).decode())
        return output

    def run_resource_test(self, executable: Path, *arguments: str, env, pass_fds=(), input=None):
        return subprocess.run(
            [sys.executable, "-B", str(ROOT / "scripts/resource_rust_test.py"), str(executable), *arguments],
            env=env, pass_fds=pass_fds, input=input, capture_output=True, text=True, timeout=30,
        )

    def test_namespace_profile_entry_preserves_interpreter_arguments_pid_and_descriptors(self):
        helper = write_script(self.root / "namespace-exec", '#!/bin/sh\nexec "$@"\n')
        receipt = _receipt_file(self)
        source = f'''
import json, os, sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / "scripts")!r})
import rust_test_runtime
rust_test_runtime.USER_NAMESPACE_EXEC = Path({str(helper)!r})
rust_test_runtime.enter_namespace_profile()
assert os.pread({receipt.fileno()}, 64, 0) == b"inherited receipt"
assert sys.flags.isolated and sys.flags.dont_write_bytecode
assert rust_test_runtime.USER_NAMESPACE_REEXEC not in os.environ
assert os.environ["FIXTURE"] == "preserved"
print(json.dumps([os.getpid(), sys.argv[1:]]))
sys.exit(37)
'''
        environment = clean_environ(drop_names=(rust_test_runtime.USER_NAMESPACE_REEXEC,), extra={"FIXTURE": "preserved"})
        arguments = ["space ' quote $ literal", "--exact", "a::test"]
        child = self.start(
            [sys.executable, "-I", "-B", "-c", source, *arguments],
            env=environment, pass_fds=(receipt.fileno(),),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        output, error = child.communicate(timeout=30)
        self.assertEqual(child.returncode, 37, error.decode())
        self.assertEqual(json.loads(output), [child.pid, arguments])

    def test_a_namespace_entry_this_account_may_not_run_leaves_the_runtime_as_it_is(self):
        # The host package grants only its desktop account execute access; for
        # every other account the installed entry is like these.
        unexecutable = write_file(self.root / "namespace-exec", '#!/bin/sh\nexec "$@"\n')
        unexecutable.chmod(0o644)
        for entry in (unexecutable, self.root / "absent", self.root):
            with self.subTest(entry=entry), \
                    mock.patch.object(rust_test_runtime, "USER_NAMESPACE_EXEC", entry), \
                    mock.patch.dict(os.environ), \
                    mock.patch.object(rust_test_runtime.os, "execve",
                                      side_effect=AssertionError("ran an entry this account may not run")):
                os.environ.pop(rust_test_runtime.USER_NAMESPACE_REEXEC, None)
                rust_test_runtime.enter_namespace_profile()
                self.assertNotIn(rust_test_runtime.USER_NAMESPACE_REEXEC, os.environ)

    def test_installed_session_services_are_hidden_from_tests_and_their_children(self):
        service = self.root / "installed-service"
        marker = write_file(service / "protocol-v1", "installed on the host\n")
        homes = self.root / "homes"
        homes.mkdir()
        source = f'''
import subprocess, sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / "scripts")!r})
import rust_test_runtime as runtime
runtime.SESSION_SERVICE_DIRECTORIES = (Path({str(service)!r}), Path({str(self.root / "absent")!r}))
plan = runtime.write_plan(sys.executable, {{}}, Path({str(homes)!r}))
runtime.enter_write_plan(plan)
assert list(Path({str(service)!r}).iterdir()) == [], "the installed service marker reached a test"
probe = "from pathlib import Path; assert not Path(" + repr({str(marker)!r}) + ").exists()"
subprocess.run([sys.executable, "-c", probe], check=True)
'''
        self.run_python(source)
        self.assertEqual(marker.read_text(), "installed on the host\n")

    def test_tests_get_a_temporary_directory_of_the_accounts_own_carrying_what_the_run_needs(self):
        # User namespaces map no root, so host root-owned /tmp appears owned by the overflow user,
        # breaking root/account ancestor-ownership checks on host gates; runs creating roots under
        # /tmp (e.g. cargo.sh) still remove them.
        named = self.root / "named"
        named.mkdir()
        source = f'''
import json, os, sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / "scripts")!r})
import rust_test_runtime as runtime
from process_scope import cancellation_scope
import atomic_file
with cancellation_scope(), runtime.private_root({{}}) as directories:
    plan = runtime.write_plan(
        sys.executable, {{"FIXTURE_OUTPUT": {str(named)!r}}}, directories.root)
    runtime.enter_write_plan(plan)
    temporary = os.stat("/tmp")
    assert temporary.st_uid == os.getuid(), temporary
    assert not temporary.st_mode & 0o022, oct(temporary.st_mode)
    atomic_file.write_text(Path({str(named)!r}) / "written", "from a test\\n")
    atomic_file.write_text(directories.root / "made", "by a test\\n")
    print(json.dumps(str(directories.root)))
'''
        output = self.run_python(source, env=dict(os.environ, TMPDIR="/tmp"))
        self.assertEqual((named / "written").read_text(), "from a test\n")
        own_root = Path(json.loads(output))
        self.assertEqual(own_root.parent, Path("/tmp"))
        self.assertFalse(own_root.exists(), f"the run left its own root {own_root}")

    def test_sticky_tmp_job_scratch_keeps_its_underlying_filesystem_and_size(self):
        # SDScheduler mounts sticky 1777 /tmp for SEEDDESK_JOB_SCRATCH_DIRECTORY=/tmp; covering /tmp
        # with a 0755 private tmpfs must carry a short root below /tmp across the mount to keep the
        # underlying scratch filesystem and size limit.
        declared_size = 8208 * 1024 * 1024
        source = f'''
import ctypes, os, sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / "scripts")!r})
import rust_test_runtime as runtime
from process_scope import cancellation_scope
import atomic_file
uid, gid = os.getuid(), os.getgid()
os.unshare(os.CLONE_NEWUSER | os.CLONE_NEWNS)
for path, contents in (("/proc/self/setgroups", "deny"),
                       ("/proc/self/uid_map", f"{{uid}} {{uid}} 1\\n"),
                       ("/proc/self/gid_map", f"{{gid}} {{gid}} 1\\n")):
    descriptor = os.open(path, os.O_WRONLY | os.O_CLOEXEC)
    try:
        os.write(descriptor, contents.encode())
    finally:
        os.close(descriptor)
libc = ctypes.CDLL(None, use_errno=True)
libc.mount.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_ulong, ctypes.c_void_p)
assert libc.mount(None, b"/", None, runtime._MS_REC | runtime._MS_PRIVATE, None) == 0
assert libc.mount(b"tmpfs", b"/tmp", b"tmpfs", runtime._MS_NOSUID | runtime._MS_NODEV,
                  f"mode=1777,size={declared_size}".encode()) == 0
outer_fd = os.open("/tmp", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
try:
    outer_stat = os.fstat(outer_fd)
    outer_vfs = os.fstatvfs(outer_fd)
    outer_size = outer_vfs.f_blocks * outer_vfs.f_frsize
    assert outer_size == {declared_size}, outer_size
    env = {{runtime.JOB_SCRATCH_ENV: "/tmp"}}
    with cancellation_scope(), runtime.private_root(env) as directories:
        assert directories.root.parent == Path("/tmp"), directories.root
        assert len(str(directories.root)) <= runtime.LONGEST_ROOT, directories.root
        plan = runtime.write_plan(sys.executable, env, directories.root)
        runtime.enter_write_plan(plan)
        temporary = os.stat("/tmp")
        assert temporary.st_uid == os.getuid(), temporary
        assert not temporary.st_mode & 0o022, oct(temporary.st_mode)
        root_stat = os.stat(directories.root)
        root_vfs = os.statvfs(directories.root)
        assert root_stat.st_dev == outer_stat.st_dev, (root_stat.st_dev, outer_stat.st_dev)
        assert root_vfs.f_blocks * root_vfs.f_frsize == {declared_size}, root_vfs
        atomic_file.write_text(directories.root / "made", "by a test\\n")
    assert os.listdir(outer_fd) == [], os.listdir(outer_fd)
finally:
    os.close(outer_fd)
'''
        self.run_python(source)

    def test_rendering_tests_are_given_only_the_software_vulkan_driver(self):
        # A host's cards would be preferred over lavapipe, and their rounding
        # differs from it: rendering tests passed in a sandbox, which shows no
        # card, and failed on a host.
        drivers = self.root / "icd.d"
        manifests = {}
        for name, library in (("nvidia_icd.json", "libGLX_nvidia.so.0"),
                              ("lvp_icd.json", "/usr/lib/x86_64-linux-gnu/libvulkan_lvp.so"),
                              ("radeon_icd.json", "libvulkan_radeon.so"),
                              ("broken.json", None)):
            manifests[name] = write_file(
                drivers / name,
                "{" if library is None else json.dumps(
                    {"file_format_version": "1.0.1", "ICD": {"library_path": library}}),
            )
        environment = {"VK_DRIVER_FILES": ":".join(str(path) for path in manifests.values())}
        self.assertEqual(rust_test_runtime.software_vulkan_drivers(environment),
                         [str(manifests["lvp_icd.json"])])
        environment = {"VK_DRIVER_FILES": str(manifests["nvidia_icd.json"])}
        self.assertEqual(rust_test_runtime.software_vulkan_drivers(environment), [])

    def test_private_provider_home_isolates_outer_files_tools_and_preserves_exit_status(self):
        for observed, status in itertools.product((False, True), (0, 23)):
            with self.subTest(observed=observed, status=status):
                directory = self.root / f"home-{observed}-{status}"
                outer = directory / "person"
                variables = ("HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "XDG_CONFIG_HOME",
                             "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
                             "CARGO_HOME", "RUSTUP_HOME")
                environment = self.environment(directory, progress=observed)
                sentinels = {}
                for name in variables:
                    path = outer / name
                    sentinel = write_file(path / "accounts.json", b'{"configured":true}\n')
                    sentinels[sentinel] = (sentinel.read_bytes(), sentinel.stat().st_mtime_ns)
                    environment[name] = str(path)
                tools = directory / "tools"
                write_file(tools / "available", "tool cache")
                receipt = _receipt_file(self)
                environment.update(CARGO_HOME=str(tools), RUSTUP_HOME=str(tools))
                executable = self.executable(directory, f'''
import json, os, subprocess, sys
from pathlib import Path
def publish(path, text):
    staged = path.with_name(path.name + ".partial")
    staged.write_text(text)
    staged.replace(path)
home = Path(os.environ["HOME"])
assert not home.is_relative_to({str(outer)!r})
assert home.stat().st_mode & 0o777 == 0o700
for name in {variables!r}:
    path = Path(os.environ[name])
    assert path == home or path.is_relative_to(home)
    assert not (path / "accounts.json").exists()
    publish(path / "accounts.json", "test-owned write")
for name in (".cargo", ".rustup"):
    assert (home / name).is_dir() and not (home / name).is_symlink()
    assert not (home / name / "available").exists()
assert os.pread({receipt.fileno()}, 64, 0) == b"inherited receipt"
subprocess.run([sys.executable, "-c",
    'import os; from pathlib import Path; t = Path(os.environ["CODEX_HOME"], "child.partial"); '
    't.write_text("private"); t.replace(t.with_name("child"))'], check=True)
publish(Path({str(directory / "home")!r}), str(home))
print(json.dumps(dict(type="suite", event="ok")), flush=True)
sys.exit({status})
''')
                result = self.run_resource_test(executable, env=environment, pass_fds=(receipt.fileno(),))
                self.assertEqual(result.returncode, status, result.stderr)
                home = Path((directory / "home").read_text())
                self.assertFalse(home.exists(), "a completed test retained its provider state")
                for path, original in sentinels.items():
                    self.assertEqual((path.read_bytes(), path.stat().st_mtime_ns), original)

    def test_process_relative_toolchain_homes_are_replaced_before_nested_children(self):
        # Cargo supplies live cache descriptors, while Test Jobs builds a
        # sanitized environment. Both meet the same runtime boundary.
        import test_job_rust
        store = temp_dir(self)
        write_file(store / "developer-state", "never copy")
        descriptor = os.open(store, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, descriptor)
        for entry, observed in itertools.product(("cargo", "job"), (False, True)):
            with self.subTest(entry=entry, observed=observed):
                directory = self.root / f"nested-{entry}-{observed}"
                environment = self.environment(directory, progress=observed)
                variables = ("CARGO_HOME", "RUSTUP_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR")
                environment.update({name: f"/proc/self/fd/{descriptor}" for name in variables})
                receipt = _receipt_file(self)
                executable = self.executable(directory, f"""
import os, subprocess, sys
from pathlib import Path
assert os.pread({receipt.fileno()}, 32, 0) == b"inherited receipt"
probe = {('from pathlib import Path; import os; '
          'home = Path(os.environ["HOME"]); '
          'variables = ' + repr(variables) + '; '
          'assert all(Path(os.environ[v]).is_relative_to(home) and '
          'Path(os.environ[v]).is_dir() and not '
          '(Path(os.environ[v]) / "developer-state").exists() for v in variables); '
          'assert all(not os.environ[v].startswith("/proc/") for v in variables)')!r}
# No descriptors survive this exec. State paths must still be usable.
subprocess.run([sys.executable, "-c", probe], close_fds=True, check=True)
print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out')
""")
                if entry == "job":
                    document = {"target_directory": str(directory)}
                    unit = test_job_rust.Executable(
                        "fixture", ROOT / "crates/seeddesk-ui/Cargo.toml",
                        "bin", "fixture", executable)
                    environment = test_job_rust.test_environment(
                        ROOT, document, unit, "fixture", environment)
                    # Observer state is metadata of the runner, not
                    # of the executable, as in an ordinary job.
                    if observed:
                        environment.update(SEEDDESK_GATE_PROGRESS_DIRECTORY=str(directory),
                                           SEEDDESK_GATE_PROGRESS_PARENT="fixture")
                result = self.run_resource_test(executable, env=environment, pass_fds=(descriptor, receipt.fileno()))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_private_rustup_keeps_only_the_pinned_read_only_compiler(self):
        directory = self.root / "private-toolchain"
        outer = directory / "developer-rustup"
        tools = directory / "compiler-image"
        write_file(tools / "bin/rustc", "compiler files")
        (outer / "toolchains").mkdir(parents=True)
        (outer / "toolchains/9.8.7-fixture").symlink_to(tools, target_is_directory=True)
        write_file(outer / "settings.toml", "developer settings")
        write_file(outer / "toolchains/9.8.6-fixture/bin/rustc", "another compiler")
        descriptor = os.open(outer, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, descriptor)
        environment = self.environment(directory)
        environment.update(RUSTUP_HOME=f"/proc/self/fd/{descriptor}",
                           RUSTUP_TOOLCHAIN="9.8.7")
        executable = self.executable(directory, """
import errno, os, subprocess, sys
from pathlib import Path
state = Path(os.environ["RUSTUP_HOME"])
assert state == Path(os.environ["HOME"]) / ".rustup"
assert not state.is_symlink()
assert not (state / "settings.toml").exists()
assert sorted(path.name for path in (state / "toolchains").iterdir()) == ["9.8.7-fixture"]
compiler = state / "toolchains/9.8.7-fixture/bin/rustc"
assert compiler.read_text() == "compiler files"
try:
    compiler.write_text("must be read-only")  # atomic-write: exempt a deliberately refused write
except OSError as error:
    assert error.errno == errno.EROFS, error
else:
    raise AssertionError("the test could change the installed compiler")
subprocess.run([sys.executable, "-c", 'import os; from pathlib import Path; '
                'assert Path(os.environ["RUSTUP_HOME"], "toolchains/9.8.7-fixture/bin/rustc").read_text() '
                '== "compiler files"'], close_fds=True, check=True)
print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out')
""")
        result = self.run_resource_test(executable, env=environment, pass_fds=(descriptor,))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((tools / "bin/rustc").read_text(), "compiler files")

    def test_the_observer_preserves_topology_inputs_and_descendant_ownership(self):
        topologies = []
        for progress in (False, True):
            with self.subTest(progress=progress):
                directory = self.root / f"{int(progress)}"
                environment = self.environment(directory, progress=progress)
                receipt = _receipt_file(self, b"receipt inherited unchanged")
                with ManagedPipe(flags=os.O_CLOEXEC | os.O_NONBLOCK) as pipe:
                    executable = self.executable(directory, f'''
import json, os, subprocess, sys
from pathlib import Path
assert os.pread({receipt.fileno()}, 64, 0) == b"receipt inherited unchanged"
assert sys.stdin.readline() == "original stdin\\n"
assert sys.argv[1:4] == ["--exact", "fixture::case", "--nocapture"]
assert os.environ["RUST_TEST_THREADS"] == str(min(2, len(os.sched_getaffinity(0))))
assert not any(name in os.environ for name in {OBSERVER_ENVIRONMENT!r})
ancestor = os.getppid()
topology = []
for _ in range(2):
    args = Path(f"/proc/{{ancestor}}/cmdline").read_bytes().split(b"\\0")
    topology.append([Path(value.decode()).name for value in args if value.endswith(b".py")])
    ancestor = int(Path(f"/proc/{{ancestor}}/stat").read_text().rpartition(")")[2].split()[1])
staged = Path({str(directory / "topology.json.partial")!r})
staged.write_text(json.dumps(topology))
staged.replace({str(directory / "topology.json")!r})
ready, publish = os.pipe()
# The escaped descendant keeps BOTH stdout and the inherited lifetime pipe.
child = subprocess.Popen([sys.executable, "-c",
    "import os,signal; os.write(" + str(publish) + ", b'x'); signal.pause()"],
    pass_fds=(publish, {pipe.write_fd}), start_new_session=True)
os.close(publish)
assert os.read(ready, 1) == b"x"
os.close(ready)
print(json.dumps(dict(type="test", event="started", name="fixture::case")), flush=True)
print(json.dumps(dict(type="test", event="ok", name="fixture::case", exec_time=0.01)), flush=True)
''')
                    result = self.run_resource_test(
                        executable, "--exact", "fixture::case", "--nocapture",
                        env=environment, pass_fds=(receipt.fileno(), pipe.write_fd),
                        input="original stdin\n",
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    pipe.close_write()
                    self.assertEqual(os.read(pipe.read_fd, 1), b"", "an escaped child retained its inherited descriptor")
                topologies.append(read_json(directory / "topology.json"))
                self.assertEqual(topologies[-1], [["rust_test_runtime.py"], ["resource_rust_test.py"]])
                if progress:
                    events = read_jsonl(directory / "events.jsonl")
                    self.assertTrue(any(event.get("name") == "fixture::case" for event in events))
        self.assertTrue(all(topology == topologies[0] for topology in topologies))

    def test_with_or_without_the_observer_an_adopted_zombie_is_reaped_while_the_principal_runs(self):
        for progress in (False, True):
            with self.subTest(progress=progress):
                directory = self.root / f"{int(progress)}"
                executable = self.executable(directory, '''
import json, os, signal, subprocess, sys, time
from pathlib import Path
orphan = int(subprocess.run([sys.executable, "-c",
    "import subprocess,sys; p=subprocess.Popen([sys.executable,'-c','import signal; signal.pause()'],"
    "stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); print(p.pid)"],
    capture_output=True, text=True, check=True).stdout)
os.kill(orphan, signal.SIGKILL)
deadline = time.monotonic() + 20
while Path(f"/proc/{orphan}").exists():
    assert time.monotonic() < deadline, "the live test is waiting for its own supervisor to reap"
    time.sleep(0.01)
print(json.dumps(dict(type="suite", event="ok")))
''')
                result = self.run_resource_test(executable, env=self.environment(directory, progress=progress))
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_cancellation_retires_descendants_before_returning(self):
        for progress in (False, True):
            with self.subTest(progress=progress):
                directory = self.root / f"{int(progress)}"
                with ManagedPipe(flags=os.O_CLOEXEC | os.O_NONBLOCK) as pipe:
                    executable = self.executable(directory, f'''
import os, signal, subprocess, sys
from pathlib import Path
staged = Path({str(directory / "home.partial")!r})
staged.write_text(os.environ["HOME"])
staged.replace({str(directory / "home")!r})
ready, publish = os.pipe()
child = subprocess.Popen([sys.executable, "-c",
    "import os,signal; os.write(" + str(publish) + ", b'x'); signal.pause()"],
    pass_fds=(publish, {pipe.write_fd}), start_new_session=True)
os.close(publish)
assert os.read(ready, 1) == b"x"
os.close(ready)
os.write({pipe.write_fd}, b"ready")
signal.pause()
''')
                    environment = self.environment(directory, progress=progress)
                    # Cancel the runtime itself; an enclosing resource runner
                    # must not be needed to rescue its children or output pipe.
                    process = self.start(
                        [sys.executable, "-B", str(ROOT / "scripts/rust_test_runtime.py"), str(executable)],
                        env=environment, pass_fds=(pipe.write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                    )
                    pipe.close_write()
                    _await_pipe_message(self, pipe.read_fd, b"ready", "the child never declared readiness")
                    process.terminate()
                    stdout, stderr = process.communicate(timeout=30)
                    self.assertEqual(process.returncode, 143, (stdout, stderr))
                    self.assertEqual(os.read(pipe.read_fd, 1), b"", "cancellation left a descriptor holder alive")
                    self.assertFalse(Path((directory / "home").read_text()).exists(),
                                     "cancellation retained the private provider home")

    def test_an_observer_failure_retires_the_command_and_propagates_its_error(self):
        ready = self.root / "ready"
        source = f'''
import os, signal, subprocess, sys
from pathlib import Path
child = subprocess.Popen([sys.executable, "-c", "import signal; signal.pause()"], start_new_session=True)
staged = Path({str(ready.with_name("ready.partial"))!r})
staged.write_text(str(child.pid))
staged.replace({str(ready)!r})
print("observe", flush=True)
signal.pause()
'''
        before = current_children()
        def failed(_line):
            raise RuntimeError("injected observer failure")
        execution = supervise([sys.executable, "-c", source], output=failed)
        self.assertEqual(execution.termination, "observer_failed")
        self.assertEqual(execution.exit_code, 1)
        self.assertIsInstance(execution.preceding_error, RuntimeError)
        self.assertIn("injected observer failure", str(execution.preceding_error))
        self.assertEqual(current_children(), before)
        self.assertFalse(Path(f"/proc/{ready.read_text()}").exists())

    def test_an_existing_sibling_is_not_reaped_or_stopped(self):
        sibling = self.start([sys.executable, "-c", "import signal; signal.pause()"])
        execution = supervise([sys.executable, "-c", "raise SystemExit(7)"])
        self.assertEqual(execution.returncode, 7)
        self.assertIsNone(sibling.poll())

    def test_a_proc_stat_opened_before_reap_can_disappear_without_granting_signal_authority(self):
        with subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE) as child, \
             subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE) as sibling:
            stat = Path(f"/proc/{child.pid}/stat")
            original_read = Path.read_text
            original_pidfd_open = os.pidfd_open
            descriptors = []
            observed_errors = []

            def pin(pid, *args):
                descriptor = original_pidfd_open(pid, *args)
                descriptors.append(descriptor)
                return descriptor

            def read_across_exit(path, *args, **kwargs):
                if path != stat:
                    return original_read(path, *args, **kwargs)
                with path.open("r") as opened:
                    child.stdin.close()
                    child.wait()
                    try:
                        return opened.read()
                    except ProcessLookupError as error:
                        # The exception is produced by this real proc read,
                        # after the pidfd pin and completed child reap.
                        observed_errors.append(error.errno)
                        raise

            with mock.patch.object(process_scope.os, "pidfd_open", pin), \
                 mock.patch.object(Path, "read_text", read_across_exit), \
                 mock.patch.object(process_scope.signal, "pidfd_send_signal", wraps=signal.pidfd_send_signal) as sent:
                process_scope._kill_tree(child.pid)
            self.assertEqual(observed_errors, [3])  # ESRCH, from the kernel.
            self.assertEqual(len(descriptors), 1)
            with self.assertRaises(OSError) as closed:
                os.fstat(descriptors[0])
            self.assertEqual(closed.exception.errno, 9)  # EBADF: the pin was closed.
            sent.assert_not_called()
            self.assertIsNone(sibling.poll())

    def test_cancellation_during_scope_entry_returns_its_signal_without_launching(self):
        marker = self.root / "must-not-run"
        previous = signal.getsignal(signal.SIGTERM)

        @contextmanager
        def cancelled_scope():
            os.kill(os.getpid(), signal.SIGTERM)
            yield

        with mock.patch.object(process_scope, "subreaper", cancelled_scope), self.assertRaises(process_scope.CommandCancelled) as caught:
            execution = supervise([sys.executable, "-c", f"import pathlib; pathlib.Path({str(marker)!r}).touch()"])
        execution = caught.exception.execution
        self.assertEqual(execution.exit_code, 143)
        self.assertEqual(execution.cancelled_signal, signal.SIGTERM)
        self.assertFalse(marker.exists())
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)

    def test_cancellation_after_wait4_reaps_the_principal_preserves_its_status(self):
        original_wait4 = os.wait4
        reaped = []

        def cancel_after_reap(pid, options):
            result = original_wait4(pid, options)
            if result[0]:
                reaped.append(pid)
                os.kill(os.getpid(), signal.SIGTERM)
            return result

        with mock.patch.object(process_scope.os, "wait4", cancel_after_reap), self.assertRaises(process_scope.CommandCancelled) as caught:
            execution = supervise([sys.executable, "-c", "pass"])
        self.assertEqual(len(reaped), 1)
        execution = caught.exception.execution
        self.assertEqual(execution.exit_code, 143)
        self.assertEqual(execution.cancelled_signal, signal.SIGTERM)

    def test_cancellation_while_draining_output_finishes_cleanup_and_retains_the_signal(self):
        original_join = process_scope.threading.Thread.join
        lines = []

        def cancel_then_join(reader, *args, **kwargs):
            # The principal and all descendants have exited before this join.
            os.kill(os.getpid(), signal.SIGTERM)
            return original_join(reader, *args, **kwargs)

        with mock.patch.object(process_scope.threading.Thread, "join", cancel_then_join), self.assertRaises(process_scope.CommandCancelled) as caught:
            execution = supervise([sys.executable, "-c", "print('complete')"], output=lines.append)
        execution = caught.exception.execution
        self.assertEqual(execution.exit_code, 143)
        self.assertEqual(lines, ["complete\n"])

    def test_nonfinite_poll_intervals_are_rejected_before_launch(self):
        for interval in (float("inf"), float("nan"), 0, -1):
            with self.subTest(interval=interval), self.assertRaises(ValueError):
                supervise([sys.executable, "-c", "raise AssertionError('must not launch')"], interval=interval)


# Stands in for a Cargo test target, whose libtest harness reads RUST_TEST_THREADS.
# It answers libtest's listing and, for one exact test, libtest's JSON records.
PER_TEST_TARGET = r"""#!/usr/bin/python3
# Like libtest, this harness reads RUST_TEST_THREADS.
import errno, json, os, signal, subprocess, sys, time
from pathlib import Path
def publish(path, text):
    # Every target carries this process's PID, and so does its staged name,
    # which ends in ".partial": no "*.json" or "*.together" glob matches it.
    staged = path.with_name(path.name + ".partial")
    staged.write_text(text)
    staged.replace(path)
state = Path(os.environ["FIXTURE_STATE"])
# The world this test process was started in: its file mask and what its environment names of it.
mask = os.umask(0)
os.umask(mask)
WORLD_NAMES = ("PATH", "LANG", "LANGUAGE", "LC_ALL", "LC_TIME", "TZ", "PYTHONHASHSEED")
NAMES = ["alpha::one", "alpha::two", "alpha::three", "alpha::four", "beta::crash", "beta::escape"]
NAMES += [f"many::test_{index:04}" for index in range(int(os.environ.get("FIXTURE_MANY", "0")))]
if os.environ.get("FIXTURE_NESTED"):
    NAMES.append("gamma::nested")
if os.environ.get("FIXTURE_OUT_DIR"):
    NAMES.append("delta::keeps_its_fixture_in_out_dir")
VALUED = {"--skip", "--format", "--test-threads", "-Z", "--color"}
arguments = sys.argv[1:]
filters, skips, exact = [], [], "--exact" in arguments
remaining = iter(arguments)
for argument in remaining:
    option = argument.partition("=")[0]
    if option in VALUED:
        value = argument.partition("=")[2] if "=" in argument else next(remaining)
        if option == "--skip":
            skips.append(value)
    elif not argument.startswith("-"):
        filters.append(argument)
chosen = [name for name in NAMES
          if (not filters or any(name == wanted if exact else wanted in name for wanted in filters))
          and not any(skipped in name for skipped in skips)]
if "--list" in arguments:
    for name in chosen:
        print(f"{name}: test")
    sys.exit(0)
assert len(chosen) == 1, arguments
name = chosen[0]
runs = state / "runs"
runs.mkdir(exist_ok=True)
scratch = os.environ.get("SEEDDESK_TEST_SCRATCH_DIRECTORY")
if scratch:
    # What a test helper does with it: a directory per process and category.
    written = Path(scratch, str(os.getpid()), "category", "0")
    written.mkdir(parents=True)
    publish(written / "output", name)
temporary = os.environ.get("TMPDIR")
if temporary:
    # What `std::env::temp_dir()` gives a test: somewhere it writes.
    publish(Path(temporary, f"{os.getpid()}.written"), name)
# Where the test tries to write, and what came of each attempt.
probes = {}
for path in json.loads(os.environ.get("FIXTURE_PROBES", "[]")):
    try:
        Path(path).write_text(name)  # atomic-write: exempt a write-permission probe: the runtime must refuse a write at this exact path
        probes[path] = "written"
    except OSError as error:
        probes[path] = errno.errorcode[error.errno]
if os.environ.get("FIXTURE_NAMESPACED_PROBE"):
    # What a sealed test does first: a user and mount namespace of its own,
    # holding every capability in it, from which it asks for a read-only
    # directory writable again, to be rid of it, and to write there.
    program, directory = json.loads(os.environ["FIXTURE_NAMESPACED_PROBE"])
    probes["namespaced"] = subprocess.run([sys.executable, program, directory],
                                          capture_output=True, text=True).stdout.split()
peaks = os.environ.get("FIXTURE_CGROUP_PEAKS")
if peaks:
    # What the kernel counts in the cgroup this test runs in, the newest
    # one below the job's: a run of one test at a time makes each test's
    # cgroup the newest while it runs.
    newest = max(Path(peaks).glob("test-*"), key=lambda path: int(path.name.partition("-")[2]))
    publish(newest / "memory.peak", str((NAMES.index(name) + 1) << 20))
handed = os.environ.get("FIXTURE_HANDED")
if handed:
    # Gate-owned state a test reaches through the descriptor it inherited.
    with open(f"/proc/self/fd/{handed}", "a") as stream:
        stream.write(f"{name}\n")
publish(runs / f"{os.getpid()}.json", json.dumps(dict(
    name=name, arguments=arguments, home=os.environ["HOME"], scratch=scratch,
    job_scratch=os.environ.get("SEEDDESK_JOB_SCRATCH_DIRECTORY"), tmpdir=temporary,
    tmp=os.environ.get("TMP"), temp=os.environ.get("TEMP"), probes=probes,
    contention_seed=os.environ.get("SEEDDESK_LOCK_CONTENTION_SEED"),
    mask=mask, world={name: os.environ.get(name) for name in WORLD_NAMES},
    job_cgroup=os.environ.get("SEEDDESK_TEST_JOB_CGROUP"))))
if name == "delta::keeps_its_fixture_in_out_dir":
    # A fixture below the build's OUT_DIR is shared by every running copy
    # of the executable and must be refused even without concurrent runs.
    fixture = Path(os.environ["FIXTURE_OUT_DIR"], "store", name)
    fixture.mkdir(parents=True, exist_ok=True)
    (fixture / "entries.json").write_text("[]")  # atomic-write: exempt imitates a test keeping its fixture in OUT_DIR in place, which the runtime must refuse
if name == "gamma::nested":
    # A test that runs a test executable through the runtime itself.
    receipt = int(os.environ["FIXTURE_RECEIPT"])
    subprocess.run([sys.executable, "-B", os.environ["FIXTURE_RUNTIME"], sys.argv[0],
                    "--exact", "alpha::one"], pass_fds=(receipt,), check=True,
                   stdout=subprocess.DEVNULL)
print(json.dumps(dict(type="suite", event="started", test_count=1)), flush=True)
print(json.dumps(dict(type="test", event="started", name=name)), flush=True)
if os.environ.get("FIXTURE_ANNOUNCE"):
    # Tells the test it runs, then runs until the run is cancelled.
    os.write(int(os.environ["FIXTURE_ANNOUNCE"]), b"started")
    signal.pause()
if name == "beta::crash":
    os.kill(os.getpid(), signal.SIGKILL)
if name == "beta::escape":
    holder = int(os.environ["FIXTURE_HOLDER"])
    # Keeps this test's output and the holder descriptor open past its exit.
    subprocess.Popen([sys.executable, "-c", "import signal; signal.pause()"],
                     pass_fds=(holder,), start_new_session=True)
if name.startswith("alpha::"):
    receipt = int(os.environ["FIXTURE_RECEIPT"])
    assert os.pread(receipt, 64, 0) == b"inherited receipt", "the inherited descriptor was lost"
    active = state / "active"
    active.mkdir(exist_ok=True)
    mine = active / str(os.getpid())
    mine.touch()
    publish(runs / f"{os.getpid()}.together", str(len(list(active.iterdir()))))
    time.sleep(0.2)
    mine.unlink()
passing_stdout = os.environ.get("FIXTURE_PASSING_STDOUT", "")
passing_stderr = os.environ.get("FIXTURE_PASSING_STDERR", "")
record = dict(type="test", event="ok", name=name, exec_time=0.2)
if "--nocapture" in arguments:
    if passing_stdout:
        print(passing_stdout, flush=True)
    if passing_stderr:
        print(passing_stderr, file=sys.stderr, flush=True)
elif passing_stdout or passing_stderr:
    if "--show-output" in arguments or os.environ.get("FIXTURE_FORCE_OK_STDOUT"):
        record["stdout"] = "".join(f"{line}\n" for line in (passing_stdout, passing_stderr) if line)
print(json.dumps(record), flush=True)
print(json.dumps(dict(type="suite", event="ok", passed=1, failed=0, ignored=0,
                      measured=0, filtered_out=0, exec_time=0.2)), flush=True)
"""
# Run by the fixture in a process of its own: a namespace made inside the
# runtime's, as every sealed test makes one. Prints what came of asking for
# the directory it names writable again, of unmounting it, and of writing in it.
NAMESPACED_PROBE = r"""
import ctypes, errno, os, sys
directory = sys.argv[1]
uid, gid = os.getuid(), os.getgid()
os.unshare(os.CLONE_NEWUSER | os.CLONE_NEWNS)
for path, contents in (("/proc/self/setgroups", "deny"), ("/proc/self/uid_map", f"{uid} {uid} 1\n"),
                       ("/proc/self/gid_map", f"{gid} {gid} 1\n")):
    with open(path, "w") as stream:  # atomic-write: exempt kernel files below /proc/self, written once in place
        stream.write(contents)
libc = ctypes.CDLL(None, use_errno=True)
libc.mount.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_ulong, ctypes.c_void_p)
outcome = lambda result: "done" if result == 0 else errno.errorcode[ctypes.get_errno()]
# MS_REMOUNT | MS_BIND without MS_RDONLY, then MNT_DETACH.
print(outcome(libc.mount(None, os.fsencode(directory), None, 0x20 | 0x1000, None)))
print(outcome(libc.umount2(os.fsencode(directory), 2)))
try:
    open(os.path.join(directory, "namespaced"), "w").close()  # atomic-write: exempt a write-permission probe: writing in the read-only directory is what must fail
    print("written")
except OSError as error:
    print(errno.errorcode[error.errno])
"""
ALPHA = {"alpha::one", "alpha::two", "alpha::three", "alpha::four"}


class PrivateHomeMaskTests(unittest.TestCase):

    def test_no_directory_of_a_test_home_takes_the_callers_group_writable_mask(self):
        # A shell's usual mask (002) once left `<home>/.local` group-writable; the
        # Mutator's account runtime then refused that home and a provider restart
        # failed in every hand-run test that reached it, never in a gate job (022).
        homes = PrivateDirectories(temp_dir(self))
        previous = os.umask(0o002)
        try:
            home = homes.make()
            environment = rust_test_runtime.home_environment({}, home, homes.root)
        finally:
            os.umask(previous)
        self.assertEqual(environment["XDG_DATA_HOME"], str(home / ".local/share"))
        shared = [str(directory.relative_to(home)) or "."
                  for directory in (home, *(path for path in home.rglob("*") if path.is_dir() and not path.is_symlink()))
                  if directory.stat().st_mode & 0o022]
        self.assertEqual(shared, [], "a directory of the test's home is writable by group or others")


class PerTestProcessTests(unittest.TestCase):

    MODES = (("per-test", ["alpha", "--test-threads=2"], 4), ("whole", ["--exact", "alpha::one", "--format=pretty"], 1))

    def setUp(self):
        self.root = temp_dir(self)
        _enter_process_scope(self)
        self.target = write_script(self.root / "target/debug/deps/fixture-0123456789abcdef", PER_TEST_TARGET)
        self.receipt = _receipt_file(self)

    def target_environment(self, name, *, progress=False, **extra):
        state = self.root / name
        state.mkdir()
        self.outer_temporary(name).mkdir()
        return _runtime_environment(
            state if progress else None, drop_names=(JOB_SCRATCH_ENV, CONTENTION_SEED_ENV),
            extra={"FIXTURE_STATE": str(state), "FIXTURE_RECEIPT": str(self.receipt.fileno()),
                   "TMPDIR": str(self.outer_temporary(name)), **extra},
        )

    def outer_temporary(self, name) -> Path:
        return self.root / f"{name}.tmp"

    def runs(self, name):
        state = self.root / name
        return {int(path.stem): read_json(path)
                for path in (state / "runs").glob("*.json")} if (state / "runs").exists() else {}

    def run_target(self, name, arguments, *, progress=False, pass_fds=(), preexec=None, **extra):
        state = self.root / name
        environment = self.target_environment(name, progress=progress, **extra)
        result = subprocess.run(
            [sys.executable, "-B", str(ROOT / "scripts/rust_test_runtime.py"), str(self.target),
             *arguments],
            env=environment, pass_fds=(self.receipt.fileno(), *pass_fds),
            capture_output=True, text=True, timeout=120, preexec_fn=preexec,
        )
        runs = self.runs(name)
        together = [int(path.read_text()) for path in (state / "runs").glob("*.together")] \
            if (state / "runs").exists() else []
        events = read_jsonl(state / "events.jsonl") if progress else []
        return result, runs, together, events

    def assert_alpha_events(self, events):
        started = {event["key"]: event["name"] for event in events
                   if event.get("event") == "start" and event.get("name") in ALPHA}
        self.assertEqual(set(started.values()), ALPHA, events)
        finished = {event["key"] for event in events
                    if event.get("event") == "finish" and event.get("success") is True}
        self.assertTrue(set(started) <= finished, events)

    def test_every_test_process_runs_in_the_declared_world_whoever_started_the_runtime(self):
        # Cargo's wrapper and the Rust job each build the runtime's environment from nothing, with a search path
        # and a locale but no time zone, and neither sets a mask: a test's local time followed the machine's
        # zone, and its files the mask of whoever started the run.
        foreign = {**FOREIGN_WORLD, "PYTHONHASHSEED": "random"}
        for name, extra, expected in (
                ("login", {"LC_ALL": "tr_TR.UTF-8"}, {"LC_ALL": None, "PYTHONHASHSEED": "0"}),
                # What Cargo's wrapper and the Rust job declare stays. The seed of the lock contention a run is
                # handed is another thing: nothing a run is handed varies the hash seed.
                ("wrapper", {"LC_ALL": "C.UTF-8", CONTENTION_SEED_ENV: str((1 << 32) + 77)},
                 {"LC_ALL": "C.UTF-8", "PYTHONHASHSEED": "0"}),
                # A number the caller named, as a person looking into a failure by hand does, stands.
                ("named", {"LC_ALL": "C.UTF-8", CONTENTION_SEED_ENV: "77", "PYTHONHASHSEED": "5"},
                 {"LC_ALL": "C.UTF-8", "PYTHONHASHSEED": "5"})):
            with self.subTest(name=name):
                result, runs, _, _ = self.run_target(f"world-{name}", ["alpha::one", "--exact"],
                                                     preexec=lambda: os.umask(FOREIGN_MASK), **{**foreign, **extra})
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                (run,) = runs.values()
                self.assertEqual(run["mask"], DECLARED_MASK,
                                 "the test process kept the mask of whoever started the runtime")
                self.assertEqual(run["world"], {**DECLARED_WORLD, **expected}, output)

    def test_each_selected_test_runs_alone_in_its_own_process_home_and_descriptors(self):
        for progress in (False, True):
            with self.subTest(progress=progress):
                result, runs, together, events = self.run_target(
                    f"alone-{int(progress)}", ["alpha", "--test-threads=2"], progress=progress)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                self.assertEqual({run["name"] for run in runs.values()}, ALPHA, output)
                self.assertEqual(len(runs), 4, "one process ran more than one test")
                for run in runs.values():
                    self.assertEqual(run["arguments"],
                                     ["--exact", run["name"], "--test-threads=1", "-Z",
                                      "unstable-options", "--report-time", "--format=json"])
                homes = {run["home"] for run in runs.values()}
                self.assertEqual(len(homes), 4, "two tests shared a home")
                self.assertFalse(any(Path(home).exists() for home in homes), "a test home remained")
                self.assertLessEqual(max(together), 2, "more tests ran at once than the harness threads")
                self.assertIn("running 4 tests", result.stdout)
                self.assertIn("test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; "
                              "2 filtered out", result.stdout)
                if progress:
                    self.assert_alpha_events(events)

    def test_per_test_show_output_and_nocapture_surface_passing_output_while_default_hides_it(self):
        stdout_marker = "SYNTHETIC_PER_TEST_STDOUT_MARKER"
        stderr_marker = "SYNTHETIC_PER_TEST_STDERR_MARKER"
        common = dict(FIXTURE_PASSING_STDOUT=stdout_marker, FIXTURE_PASSING_STDERR=stderr_marker)

        # Default per-test capture hides passing output, even if a passing JSON
        # record carried a stdout payload without --show-output.
        result, runs, _, _ = self.run_target(
            "output-default", ["--exact", "alpha::one"],
            FIXTURE_FORCE_OK_STDOUT="1", **common,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(runs), 1)
        self.assertIn("test alpha::one ... ok", result.stdout)
        self.assertNotIn(stdout_marker, result.stdout + result.stderr)
        self.assertNotIn(stderr_marker, result.stdout + result.stderr)

        for progress in (False, True):
            with self.subTest(mode="show-output", progress=progress):
                result, runs, _, events = self.run_target(
                    f"output-show-{int(progress)}", ["--exact", "alpha::one", "--show-output"],
                    progress=progress, **common,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                (run,) = runs.values()
                self.assertIn("--show-output", run["arguments"])
                self.assertIn(f"test alpha::one ... ok\n{stdout_marker}\n{stderr_marker}\n", result.stdout)
                if progress:
                    self.assertTrue(any(event.get("event") == "finish" and event.get("success") is True
                                        for event in events), events)

            with self.subTest(mode="nocapture", progress=progress):
                result, runs, _, events = self.run_target(
                    f"output-nocapture-{int(progress)}", ["--exact", "alpha::one", "--nocapture"],
                    progress=progress, **common,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                (run,) = runs.values()
                self.assertIn("--nocapture", run["arguments"])
                self.assertIn(stdout_marker, result.stdout)
                self.assertIn(stderr_marker, result.stderr)
                self.assertIn("test alpha::one ... ok", result.stdout)
                if progress:
                    self.assertTrue(any(event.get("event") == "finish" and event.get("success") is True
                                        for event in events), events)

    def test_every_test_process_writes_below_a_scratch_directory_removed_with_its_home(self):
        # Covers both per-test mode and whole-invocation mode (via --format, which per-test planning
        # does not reproduce) so helpers cannot write into build OUT_DIR, which outlives test
        # processes.
        for label, arguments, count in self.MODES:
            with self.subTest(label):
                outer = self.root / f"outer-scratch-{label}"
                result, runs, _, _ = self.run_target(
                    f"scratch-{label}", arguments, SEEDDESK_TEST_SCRATCH_DIRECTORY=str(outer))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(len(runs), count)
                scratches = {run["scratch"] for run in runs.values()}
                self.assertEqual(len(scratches), count, "two test processes shared a scratch directory")
                for run in runs.values():
                    scratch = Path(run["scratch"])
                    self.assertNotEqual(scratch, outer, "the outer scratch directory reached a test")
                    self.assertTrue(scratch.is_relative_to(run["home"]), run)
                    self.assertFalse(scratch.exists(), "a test's scratch directory remained")
                self.assertFalse(outer.exists())

    def test_every_test_process_home_is_below_the_jobs_scratch_directory(self):
        # A runtime killed before it removed its homes leaves them where the
        # job runner removes everything when the job ends, never in /tmp.
        for label, arguments, count in self.MODES:
            with self.subTest(label):
                job = self.root / f"job-{label}"
                job.mkdir()
                result, runs, _, _ = self.run_target(
                    f"job-homes-{label}", arguments, SEEDDESK_JOB_SCRATCH_DIRECTORY=str(job))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(len(runs), count)
                for run in runs.values():
                    self.assertEqual(Path(run["home"]).parent, job, "not directly below the job's scratch")
                    self.assertIsNone(run["job_scratch"], "the job's scratch directory reached a test")
                self.assertEqual(list(job.iterdir()), [], "the run left something in the job's scratch")
                self.assertEqual(list(self.outer_temporary(f"job-homes-{label}").iterdir()), [],
                                 "inside a job the runtime made something in its own temporary directory")

    def test_every_test_process_has_its_own_temporary_directory_removed_with_its_home(self):
        for label, arguments, count in self.MODES:
            for in_job in (False, True):
                with self.subTest(label, in_job=in_job):
                    name = f"temporary-{label}-{int(in_job)}"
                    extra = {}
                    if in_job:
                        job = self.root / f"{name}-job"
                        job.mkdir()
                        extra[JOB_SCRATCH_ENV] = str(job)
                    result, runs, _, _ = self.run_target(name, arguments, **extra)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(len(runs), count)
                    temporaries = {run["tmpdir"] for run in runs.values()}
                    self.assertEqual(len(temporaries), count, "two test processes shared a TMPDIR")
                    outer = self.outer_temporary(name)
                    for run in runs.values():
                        temporary = Path(run["tmpdir"])
                        self.assertEqual(temporary, Path(run["home"]) / TEMPORARY_NAME, run)
                        self.assertEqual((run["tmp"], run["temp"]), (run["tmpdir"], run["tmpdir"]))
                        self.assertNotEqual(temporary, outer, "the outer TMPDIR reached a test")
                        self.assertFalse(temporary.exists(), "a test's temporary directory remained")
                    if in_job:
                        self.assertEqual(list(outer.iterdir()), [],
                                         "a test wrote into the runtime's own TMPDIR")

    def test_a_run_hands_every_test_one_seed_and_a_failing_run_names_it(self):
        # The seed of the lock contention a Rust test build injects: one for
        # the whole run, so a failure names one seed that reproduces every
        # test's schedule, and a new one for every run handed none.
        seeds = set()
        for label, arguments, count in (("per-test", ["--exact", "beta::crash", "alpha::one",
                                                      "alpha::two"], 3),
                                        ("whole", ["--exact", "beta::crash", "--format=pretty"], 1)):
            for attempt in range(2):
                with self.subTest(label, attempt=attempt):
                    result, runs, _, _ = self.run_target(f"seed-{label}-{attempt}", arguments)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(len(runs), count)
                    handed = {run["contention_seed"] for run in runs.values()}
                    self.assertEqual(len(handed), 1, handed)
                    seed = handed.pop()
                    self.assertTrue(seed.isdigit() and int(seed) < 1 << 64, seed)
                    self.assertIn(f"lock contention seed: {seed}; rerun with "
                                  f"{CONTENTION_SEED_ENV}={seed}", result.stdout)
                    seeds.add(seed)
        self.assertEqual(len(seeds), 4, "two runs handed none were given the same seed")

    def test_a_run_handed_a_seed_hands_exactly_that_on_and_a_passing_run_names_none(self):
        for seed in ("1234", "off"):
            with self.subTest(seed=seed):
                result, runs, _, _ = self.run_target(
                    f"given-seed-{seed}", ["alpha", "--test-threads=2"], **{CONTENTION_SEED_ENV: seed})
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual({run["contention_seed"] for run in runs.values()}, {seed})
                self.assertNotIn("lock contention seed", result.stdout)

    def test_each_test_runs_in_a_cgroup_of_its_own_and_the_run_names_what_they_held(self):
        """Under a divided job cgroup, each test moves into its own cgroup before exec so the kernel
        accounts concurrent tests separately, reporting each in the trace and naming the largest.
        """

        parent = self.root / "job-cgroup"
        write_file(parent / "cgroup.subtree_control", "cpu memory\n")
        result, runs, _, events = self.run_target(
            "cgroups", ["alpha", "--test-threads=1"], progress=True,
            SEEDDESK_TEST_JOB_CGROUP=str(parent), FIXTURE_CGROUP_PEAKS=str(parent))
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertEqual(len(runs), 4, output)
        self.assertEqual({run["job_cgroup"] for run in runs.values()}, {None},
                         "no test learns where the job's cgroup is")
        made = sorted(path.name for path in parent.iterdir() if path.is_dir())
        # A real cgroup goes once its test has; one here still shows the
        # files the test and the move into it wrote, as one a process
        # outliving its test still held would.
        self.assertEqual(made, ["test-0", "test-1", "test-2", "test-3"])
        for name in made:
            self.assertEqual((parent / name / "cgroup.procs").read_text(), "0\n",
                             "the test moved itself into its cgroup before it became the test")
        peaks = {event["key"]: event.get("memory_peak_bytes") for event in events
                 if event.get("event") == "finish" and event.get("success") is True}
        started = {event["key"]: event["name"] for event in events if event.get("event") == "start"}
        self.assertEqual({started[key]: peak for key, peak in peaks.items() if key in started
                          and started[key] in ALPHA},
                         {"alpha::one": 1 << 20, "alpha::two": 2 << 20, "alpha::three": 3 << 20,
                          "alpha::four": 4 << 20})
        self.assertIn("memory: the tests that held the most", result.stdout)
        named = result.stdout.split("memory: the tests that held the most", 1)[1].splitlines()[1:5]
        self.assertEqual([line.split()[-1] for line in named],
                         ["alpha::four", "alpha::three", "alpha::two", "alpha::one"])

        # Without a divided cgroup, or with none named, every test runs where
        # the runtime does and nothing is measured.
        for label, extra in (("undivided", {"SEEDDESK_TEST_JOB_CGROUP": str(self.root / "plain")}),
                             ("unnamed", {})):
            with self.subTest(label):
                write_file(self.root / "plain/cgroup.subtree_control", "cpu\n")
                result, runs, _, events = self.run_target(f"no-cgroups-{label}", ["alpha", "--test-threads=2"],
                                                          progress=True, **extra)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(len(runs), 4)
                self.assertNotIn("memory:", result.stdout)
                self.assertFalse(any("memory_peak_bytes" in event for event in events))
                self.assertEqual([path.name for path in (self.root / "plain").iterdir()], ["cgroup.subtree_control"])

    def test_a_tests_cgroup_holds_it_to_its_ceiling_and_a_test_ended_there_fails_named(self):
        """Each test's cgroup holds it to its memory ceiling, and the kernel
        ends every process the test started together once it reaches it: a
        test that drew two billion frames reached 35 GiB."""

        cgroup = self.root / "test-0"
        cgroup.mkdir()
        self.assertIsNone(rust_test_runtime.TestCgroups.limit(cgroup, "alpha::one"),
                          "a cgroup without memory control holds the test to nothing")
        self.assertEqual(sorted(path.name for path in cgroup.iterdir()), [], "and nothing is written there")
        # The kernel makes these files with the cgroup where memory control is handed down.
        write_file(cgroup / "memory.max", "max\n")
        write_file(cgroup / "memory.oom.group", "0\n")
        self.assertEqual(rust_test_runtime.TestCgroups.limit(cgroup, "alpha::one"), 2 << 30)
        self.assertEqual((cgroup / "memory.max").read_text(), f"{2 << 30}\n")
        self.assertEqual((cgroup / "memory.oom.group").read_text(), "1\n", "the test ends with all it started")
        with mock.patch.dict(rust_test_runtime.TEST_MEMORY_CEILINGS, {"alpha::two": 3 << 30}):
            self.assertEqual(rust_test_runtime.TestCgroups.limit(cgroup, "alpha::two"), 3 << 30,
                             "a test named with a ceiling of its own")

        self.assertFalse(rust_test_runtime.TestCgroups.reached(cgroup), "nothing to read")
        write_file(cgroup / "memory.events", "low 0\nhigh 0\nmax 4\noom 1\noom_kill 0\n")
        self.assertFalse(rust_test_runtime.TestCgroups.reached(cgroup), "the kernel ended nothing there")
        write_file(cgroup / "memory.events", "low 0\nhigh 0\nmax 4\noom 1\noom_kill 3\n")
        self.assertTrue(rust_test_runtime.TestCgroups.reached(cgroup))

        # Ended at its ceiling: a failure that names it, whether its process
        # died before reporting or after it reported a pass.
        for status, result in ((-signal.SIGKILL, None),
                               (0, {"type": "test", "event": "ok", "name": "alpha::one"})):
            with self.subTest(status=status):
                test = rust_test_runtime.TestProcess("alpha::one", None, -1, self.root, cgroup, 2 << 30,
                                                     ceiling_reached=True, memory_peak=2050 << 20,
                                                     result=result, exit_status=status)
                record = rust_test_runtime.outcome_record(test)
                self.assertEqual(record["event"], "failed")
                self.assertIn("Test alpha::one reached its memory ceiling of 2048 MiB, every process it started "
                              "counted, and the kernel ended it with all of them; it held at most 2050 MiB.",
                              record["stdout"])
                self.assertIn("TEST_MEMORY_CEILINGS (scripts/rust_test_runtime.py)", record["stdout"])
        unheld = rust_test_runtime.TestProcess("alpha::one", None, -1, self.root, cgroup, None,
                                               ceiling_reached=True, exit_status=-signal.SIGKILL)
        self.assertNotIn("memory ceiling", rust_test_runtime.outcome_record(unheld)["stdout"],
                         "a test no ceiling held was killed by something else")

    def test_a_runtime_a_test_starts_makes_its_homes_beside_its_parents_never_in_its_tmpdir(self):
        # Nested below the outer test's TMPDIR, every level of runtime would
        # lengthen the temporary directory its tests size socket paths against.
        for in_job in (False, True):
            with self.subTest(in_job=in_job):
                name = f"nested-{int(in_job)}"
                extra = dict(FIXTURE_NESTED="1",
                             FIXTURE_RUNTIME=str(ROOT / "scripts/rust_test_runtime.py"))
                if in_job:
                    job = self.root / f"{name}-job"
                    job.mkdir()
                    extra[JOB_SCRATCH_ENV] = str(job)
                result, runs, _, _ = self.run_target(name, ["--exact", "gamma::nested"], **extra)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                by_name = {run["name"]: run for run in runs.values()}
                self.assertEqual(set(by_name), {"gamma::nested", "alpha::one"}, runs)
                outer, inner = by_name["gamma::nested"], by_name["alpha::one"]
                self.assertEqual(Path(inner["home"]).parent, Path(outer["home"]).parent,
                                 "the inner runtime made its homes elsewhere than its parent's")
                if in_job:
                    self.assertEqual(Path(inner["home"]).parent, job)
                self.assertFalse(Path(inner["tmpdir"]).is_relative_to(outer["tmpdir"]), runs)
                self.assertLessEqual(len(inner["tmpdir"]), len(outer["tmpdir"]) + 1, runs)
                if in_job:
                    self.assertEqual(list(job.iterdir()), [], "a nested run left a home behind")
                self.assertEqual(list(self.outer_temporary(name).iterdir()), [],
                                 "a nested run left its root behind")

    def test_the_longest_root_homes_are_made_below_and_the_last_home_number(self):
        # A job's scratch directory as the job runner names it, and the
        # runtime's own root under cargo.sh's TMPDIR=/tmp: `/tmp/` and a
        # `tempfile.mkdtemp` name of one letter and its random characters.
        made = Path(tempfile.mkdtemp(prefix="j", dir=self.root))
        root = Path("/tmp") / made.name
        self.assertEqual(len(str(root)), rust_test_runtime.LONGEST_ROOT)
        directories = PrivateDirectories(self.root)
        directories.created = rust_test_runtime.HOME_NUMBER_LIMIT
        with self.assertRaises(RuntimeError):
            directories.make()

    def test_outside_a_job_the_runtime_owns_the_root_it_makes_them_below_and_removes_it(self):
        for label, arguments, status in (
                ("per-test", ["--exact", "beta::crash", "alpha::one"], 101),
                ("whole", ["--exact", "alpha::one", "--format=pretty"], 0)):
            with self.subTest(label):
                result, runs, _, _ = self.run_target(f"outside-{label}", arguments)
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                outer = self.outer_temporary(f"outside-{label}")
                roots = {Path(run["home"]).parent for run in runs.values()}
                self.assertEqual(len(roots), 1, runs)
                self.assertEqual(next(iter(roots)).parent, outer, "not below the runtime's own root")
                self.assertEqual(list(outer.iterdir()), [], "the runtime's own root outlived the run")

    def test_a_cancelled_run_removes_the_root_it_made(self):
        name = "cancelled"
        with ManagedPipe(flags=os.O_CLOEXEC | os.O_NONBLOCK) as pipe:
            process = subprocess.Popen(
                [sys.executable, "-B", str(ROOT / "scripts/rust_test_runtime.py"), str(self.target),
                 "--exact", "alpha::one"],
                env=self.target_environment(name, FIXTURE_ANNOUNCE=str(pipe.write_fd)),
                pass_fds=(self.receipt.fileno(), pipe.write_fd),
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            pipe.close_write()
            try:
                _await_pipe_message(self, pipe.read_fd, b"started", "the test never started")
                process.send_signal(signal.SIGTERM)
                self.assertEqual(process.wait(timeout=120), 128 + signal.SIGTERM)
            finally:
                retire_process(process, terminate=False)
        [run] = self.runs(name).values()
        self.assertTrue(Path(run["home"]).is_relative_to(self.outer_temporary(name)), run)
        self.assertEqual(list(self.outer_temporary(name).iterdir()), [],
                         "a cancelled run left its root behind")

    def test_a_test_process_that_dies_without_a_result_fails_by_name_and_the_rest_still_run(self):
        from flake_hunt import failing_check_names

        for progress in (False, True):
            with self.subTest(progress=progress):
                result, runs, _, events = self.run_target(
                    f"crash-{int(progress)}", ["--exact", "beta::crash", "alpha::one"],
                    progress=progress)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 101, output)
                self.assertEqual({run["name"] for run in runs.values()}, {"beta::crash", "alpha::one"})
                self.assertIn("test alpha::one ... ok", result.stdout)
                self.assertIn("test beta::crash ... FAILED", result.stdout)
                self.assertRegex(result.stdout, r"Test beta::crash ended by SIGKILL \(9\) after [0-9.]+s elapsed and [0-9.]+s CPU")
                self.assertIn("signal termination, not an assertion failure", result.stdout)
                self.assertIn("1 passed; 1 failed", result.stdout)
                self.assertEqual(failing_check_names("tests", result.stdout), ["beta::crash"])
                if progress:
                    key = next(event["key"] for event in events
                               if event.get("event") == "start" and event.get("name") == "beta::crash")
                    self.assertTrue(any(event.get("event") == "finish" and event.get("key") == key
                                        and event.get("success") is False for event in events), events)

    def test_shared_invocation_reports_signal_and_explicitly_unattributable_cpu(self):
        for observed in (False, True):
            result, _, _, _ = self.run_target(
                f"shared-signal-{observed}", ["--exact", "beta::crash", "--format=pretty"],
                progress=observed)
            self.assertEqual(result.returncode, 137, result.stdout + result.stderr)
            self.assertRegex(result.stdout, r"shared test executable ended by SIGKILL \(9\) after [0-9.]+s elapsed and [0-9.]+s accounted CPU")
            self.assertIn("CPU cannot be attributed to an individual test", result.stdout)
            if observed:
                self.assertIn("Test beta::crash was still running", result.stdout)
            else:
                self.assertIn("supplied no active test identity", result.stdout)

    def test_an_escaped_descendant_holding_a_tests_output_is_retired_with_the_run(self):
        with ManagedPipe(flags=os.O_CLOEXEC | os.O_NONBLOCK) as pipe:
            result, runs, _, _ = self.run_target("escape", ["--exact", "beta::escape"],
                                                 pass_fds=(pipe.write_fd,), FIXTURE_HOLDER=str(pipe.write_fd))
            pipe.close_write()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual([run["name"] for run in runs.values()], ["beta::escape"])
            self.assertEqual(os.read(pipe.read_fd, 1), b"", "the escaped descendant outlived the run")

    def test_a_binary_with_more_tests_than_descriptors_runs_every_one(self):
        import resource

        def few_descriptors():
            resource.setrlimit(resource.RLIMIT_NOFILE, (64, resource.getrlimit(resource.RLIMIT_NOFILE)[1]))

        result, runs, _, _ = self.run_target("many", ["many::", "--test-threads=4"],
                                             preexec=few_descriptors, FIXTURE_MANY="300")
        self.assertEqual(result.returncode, 0, result.stdout[-2000:] + result.stderr[-2000:])
        self.assertEqual(len(runs), 300)
        self.assertIn("test result: ok. 300 passed; 0 failed", result.stdout)

    def test_only_a_cargo_test_target_with_reproducible_options_runs_per_test(self):
        plan = per_test_plan(str(self.target), [
            "--exact", "a", "b", "--skip", "c", "--nocapture", "--test-threads", "3",
            "--color=never", "--include-ignored"], {})
        self.assertEqual(plan, PerTestPlan(("--exact", "a", "b", "--skip", "c", "--include-ignored"),
                                           ("--nocapture", "--color=never", "--include-ignored"), 3))
        self.assertEqual(per_test_plan(str(self.target), [], {"RUST_TEST_THREADS": "5"}).workers, 5)
        for arguments in (["--format=pretty"], ["-q"], ["--test-threads=0"], ["--skip"], ["--bench"]):
            with self.subTest(arguments=arguments):
                self.assertIsNone(per_test_plan(str(self.target), arguments, {}))
        doctest = write_file(self.root / "rustdoctest/rust_out", PER_TEST_TARGET)
        unhashed = write_file(self.target.with_name("fixture"), PER_TEST_TARGET)
        no_harness = write_file(
            self.target.with_name("plain-0123456789abcdef"),
            "#!/usr/bin/python3\nprint('a harness = false program')\n",
        )
        for path in (doctest, unhashed, no_harness):
            with self.subTest(path=path.name):
                self.assertIsNone(per_test_plan(str(path), [], {}))

    def package_checkout(self) -> Path:
        """The checkout the tested package lies in, as an asset repository's
        worktree is: its `.git` names a Git directory outside it, whose
        common directory lies above that."""
        checkout = self.root / "package"
        (checkout / "crate").mkdir(parents=True)
        directory = self.root / "storage/worktrees/package"
        write_file(directory / "commondir", "../..\n")
        write_file(checkout / ".git", f"gitdir: {directory}\n")
        return checkout

    def out_dir(self) -> Path:
        out_dir = self.root / "target" / "debug" / "build" / "fixture-0123456789abcdef" / "out"
        out_dir.mkdir(parents=True)
        return out_dir

    def test_a_test_writes_its_scratch_and_tmpdir_and_nothing_of_its_checkout_or_build(self):
        # The fixture writes below its scratch and its TMPDIR and fails if it
        # cannot, so a passing run is the proof that those stay writable.
        checkout = self.package_checkout()
        refused = [self.out_dir() / "fixture", self.target.with_name("beside-the-executable"),
                   checkout / "crate" / "fixture", self.root / "storage" / "config",
                   self.root / "storage" / "worktrees" / "package" / "index",
                   ROOT / f".rust-test-runtime-probe-{os.getpid()}"]
        # Only a runtime that let the probe through leaves it in this checkout.
        # A read-only checkout refuses even the removal of a probe it never
        # held, so only a probe that exists is removed.
        probe = refused[-1]
        self.addCleanup(lambda: probe.exists() and probe.unlink())
        for label, arguments in (("per-test", ["--exact", "alpha::one"]),
                                 ("whole", ["--exact", "alpha::one", "--format=pretty"])):
            with self.subTest(label):
                result, runs, _, _ = self.run_target(
                    f"writes-{label}", arguments, CARGO_MANIFEST_DIR=str(checkout / "crate"),
                    FIXTURE_PROBES=json.dumps([str(path) for path in refused]))
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                (run,) = runs.values()
                self.assertEqual(run["probes"], {str(path): "EROFS" for path in refused}, output)
                self.assertFalse(any(path.exists() for path in refused))

    def test_a_test_keeping_its_fixture_in_the_builds_out_dir_fails_on_its_first_run(self):
        out_dir = self.out_dir()
        result, runs, _, _ = self.run_target("out-dir", ["delta", "--test-threads=1"],
                                             FIXTURE_OUT_DIR=str(out_dir))
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, rust_test_runtime.LIBTEST_FAILED, output)
        self.assertEqual(len(runs), 1, output)
        self.assertIn("test delta::keeps_its_fixture_in_out_dir ... FAILED", result.stdout)
        self.assertIn("Read-only file system", output)
        self.assertEqual(list(out_dir.iterdir()), [])

    def test_a_namespace_a_test_makes_of_its_own_cannot_make_its_build_writable(self):
        # Every sealed test makes one, holding every capability in it.
        program = write_file(self.root / "namespaced.py", NAMESPACED_PROBE)
        result, runs, _, _ = self.run_target(
            "namespaced", ["--exact", "alpha::one"],
            FIXTURE_NAMESPACED_PROBE=json.dumps([str(program), str(self.root / "target")]))
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        (run,) = runs.values()
        remounted, unmounted, written = run["probes"]["namespaced"]
        self.assertNotEqual(remounted, "done", "the build was mounted writable again")
        self.assertNotEqual(unmounted, "done", "the read-only build was unmounted")
        self.assertEqual(written, "EROFS")
        self.assertFalse((self.root / "target" / "namespaced").exists())

    def test_gate_state_in_the_read_only_checkout_still_reaches_tests_and_the_observer(self):
        # The gate's progress directory lies in the checkout it gates, and a
        # descriptor it hands a test may name a file there.
        checkout = self.package_checkout()
        progress = checkout / ".artifacts/progress"
        write_file(progress / "events.jsonl", "")
        handed = write_file(checkout / ".artifacts/handed", "")
        descriptor = os.open(handed, os.O_WRONLY | os.O_APPEND | os.O_CLOEXEC)
        self.addCleanup(os.close, descriptor)
        result, _, _, _ = self.run_target(
            "gate-state", ["alpha", "--test-threads=2"], pass_fds=(descriptor,),
            CARGO_MANIFEST_DIR=str(checkout / "crate"), FIXTURE_HANDED=str(descriptor),
            SEEDDESK_GATE_PROGRESS_DIRECTORY=str(progress), SEEDDESK_GATE_PROGRESS_PARENT="fixture")
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertEqual(sorted(handed.read_text().split()), sorted(ALPHA))
        self.assert_alpha_events(read_jsonl(progress / "events.jsonl"))

    def test_a_run_whose_test_homes_would_lie_in_the_read_only_build_runs_no_test(self):
        job = self.root / "target" / "job"
        job.mkdir(parents=True)
        result, runs, _, _ = self.run_target("homes-in-build", ["--exact", "alpha::one"],
                                             SEEDDESK_JOB_SCRATCH_DIRECTORY=str(job))
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("runs no test with the checkout writable", result.stderr)
        self.assertEqual(runs, {})

    def test_the_write_plan_holds_both_checkouts_their_git_storage_and_the_builds(self):
        checkout = self.package_checkout()
        elsewhere = self.root / "elsewhere-target"
        elsewhere.mkdir()
        coverage = checkout / ".artifacts" / "coverage" / "raw"
        frames = self.root / "target" / "frames"
        evidence = checkout / ".artifacts" / "test-jobs" / "runs" / "job" / "1" / "failure-evidence"
        environment = {
            "CARGO_MANIFEST_DIR": str(checkout / "crate"), "CARGO_TARGET_DIR": str(elsewhere),
            "LLVM_PROFILE_FILE": str(coverage / "%m-%p.profraw"), "SEEDDESK_APP_FRAME_DIR": str(frames),
            "SEEDDESK_TEST_FAILURE_EVIDENCE": str(evidence),
        }
        plan = rust_test_runtime.write_plan(str(self.target), environment, self.root / "homes")
        protected = {Path(os.path.realpath(path)) for path in (
            ROOT, *rust_test_runtime.git_storage(ROOT), checkout, self.root / "storage", elsewhere,
            self.root / "target")}
        self.assertEqual(set(plan.read_only), {
            path for path in protected
            if not any(path != other and path.is_relative_to(other) for other in protected)})
        # Output the person or the job's runner named stays writable inside
        # them, made for it.
        self.assertEqual(set(plan.writable), {coverage.resolve(), frames.resolve(), evidence.resolve()})
        self.assertTrue(coverage.is_dir() and frames.is_dir() and evidence.is_dir())
        # Never output holding what is read-only.
        with self.assertRaises(rust_test_runtime.WritesUnrestricted):
            rust_test_runtime.write_plan(str(self.target), dict(
                environment, SEEDDESK_APP_FRAME_DIR=str(self.root / "target")), self.root / "homes")


class RealCargoTests(unittest.TestCase):
    """Verifies with real Cargo and rustdoc that scripts/cargo.sh gives the invocation a private
    home and scripts/rust_test_runtime.py gives each native and doctest executable its own ephemeral
    home.
    """

    def setUp(self):
        self.directory = temp_dir(self)
        _enter_process_scope(self)

    @staticmethod
    def commit_fixture(root: Path, fixture_run) -> None:
        fixture_run(["git", "add", "--all"], cwd=root, check=True, capture_output=True)
        fixture_run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "commit", "-qm", "fixture"], cwd=root, check=True, capture_output=True)

    def test_the_fixtures_cargo_compiles_in_the_tests_own_admission_and_asks_no_pool_of_the_machine(self):
        from test_dependency_security import fixture_run, write_attempt_project

        root = self.directory / "checkout"
        root.mkdir()
        write_attempt_project(root)
        write_file(root / "scripts/compiler_cache.py", (
            "import json, os\n"
            "print('ADMISSION ' + json.dumps({'cpus': os.environ.get('SEEDDESK_TEST_WORKER_CPUS'), "
            "'placed': os.environ.get('SEEDDESK_SDSCHEDULER_PLACED'), "
            "'lease': os.environ.get('SEEDDESK_TEST_WORKER_LEASE')}))\n"))
        self.commit_fixture(root, fixture_run)
        base = _runtime_environment(
            drop_names=("SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_TEST_WORKER_LEASE"), drop_prefixes=(),
            extra={"SEEDDESK_GATE_PROGRESS_DIRECTORY": "", "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": "",
                   "SEEDDESK_RESOURCE_CLASS": "background"},
        )
        ended_job = {"SEEDDESK_TEST_WORKER_CPUS": "8",
                     "SEEDDESK_TEST_WORKER_LEASE": f"1:0:0:0:token:{root / 'ended-job.lock'}"}
        for outer in ({}, ended_job):
            with self.subTest(inside_a_job=bool(outer)):
                result = fixture_run([str(root / "scripts/cargo.sh"), "build", "--release", "--locked"],
                                     cwd=root, env={**base, **outer}, text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                admissions = [json.loads(line.removeprefix("ADMISSION "))
                              for line in result.stdout.splitlines() if line.startswith("ADMISSION ")]
                self.assertEqual(len(admissions), 1, result.stdout + result.stderr)
                self.assertEqual(admissions[0]["cpus"], "4")
                self.assertEqual(admissions[0]["placed"], "1")
                self.assertIsNone(admissions[0]["lease"])

    def test_real_cargo_gives_tests_and_doctests_private_homes_and_keeps_selection_and_descriptors(self):
        from dependency_security_attempt import descriptor_clear_of_the_locator
        from test_dependency_security import fixture_run, real_cargo_bound, write_attempt_project

        root = self.directory / "checkout"
        root.mkdir()
        write_attempt_project(root)
        copy_gate_scripts(root, "job_trace.py", "gate_test_progress.py",
                          stand_ins=("app_catalog.py",))
        artifacts = root / ".artifacts"
        artifacts.mkdir()
        # What the fixture's tests record lies outside its checkout, which
        # is read-only to them.
        records = self.directory / "records"
        records.mkdir()
        marker = records / "executed"
        receipt = _receipt_file(self, b"receipt crossed the wrapper and the runtime")
        descriptor = descriptor_clear_of_the_locator(os.dup(receipt.fileno()))
        self.addCleanup(os.close, descriptor)
        write_file(root / "src/lib.rs", f'''#[test]
fn inherited_receipt() {{
    check_home();
    assert_eq!(std::fs::read_to_string("/proc/self/fd/{descriptor}").unwrap(),
               "receipt crossed the wrapper and the runtime");
    let arguments: Vec<_> = std::env::args().collect();
    assert!(arguments.windows(2).any(|pair| pair == ["--exact", "inherited_receipt"]));
    // Every test runs in a process of its own, with one harness thread.
    assert!(arguments.iter().any(|argument| argument == "--test-threads=1"));
    std::fs::write({json.dumps(str(marker))}, "executed once").unwrap();
}}
#[test]
fn unselected_test_must_not_run() {{ panic!("exact test selection was lost") }}
#[test]
fn native_home() {{ check_home(); }}
/// ```
/// fixture::check_home();
/// ```
pub fn check_home() {{
    use std::path::PathBuf;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_ne!(home, PathBuf::from({json.dumps(os.path.expanduser("~"))}));
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "XDG_CONFIG_HOME",
                 "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {{
        let state = PathBuf::from(std::env::var_os(name).unwrap());
        assert!(state.starts_with(&home));
        assert!(state.is_dir());
        // A home of its own: no other executable's test wrote here.
        assert!(!state.join("fixture-write").exists());
        std::fs::write(state.join("fixture-write"), "private state").unwrap();
    }}
    assert!(home.join(".cargo").is_dir());
    assert!(home.join(".rustup").is_dir());
    let record = PathBuf::from({json.dumps(str(records))})
        .join(format!("home-{{}}", std::process::id()));
    std::fs::write(record, home.to_str().unwrap()).unwrap();
}}
''')
        # A build script runs under Cargo's own environment, which is
        # the private home the wrapper gives the whole invocation.
        write_file(root / "build.rs", f'''fn main() {{
    let home = std::env::var("HOME").unwrap();
    assert_ne!(home, {json.dumps(os.path.expanduser("~"))});
    std::fs::write({json.dumps(str(artifacts / "invocation-home"))}, home).unwrap();
}}
''')
        write_file(root / ".gitignore", "/target/\n/.artifacts/\n")
        self.commit_fixture(root, fixture_run)
        progress = artifacts / "progress"
        environment = _runtime_environment(
            progress, drop_prefixes=(), progress_parent="real-cargo-fixture",
            extra={"SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": ""},
        )
        command = [str(root / "scripts/cargo.sh"), "test", "--release", "--locked", "--",
                   "--exact", "inherited_receipt", "--test-threads=2"]
        listed = fixture_run([*command, "--list"], cwd=root, env=environment, pass_fds=(descriptor,),
                             text=True, capture_output=True, timeout=real_cargo_bound())
        self.assertEqual(listed.returncode, 0, listed.stdout + listed.stderr)
        self.assertIn("inherited_receipt: test", listed.stdout)
        self.assertNotIn("unselected_test_must_not_run: test", listed.stdout)
        self.assertFalse(marker.exists(), "listing executed a selected test")
        result = fixture_run(command, cwd=root, env=environment, pass_fds=(descriptor,),
                             text=True, capture_output=True, timeout=real_cargo_bound())
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        selected = set(records.glob("home-*"))
        self.assertEqual(len(selected), 1, "the selected test did not run the home check")
        both = fixture_run([str(root / "scripts/cargo.sh"), "test", "--release", "--locked", "--",
                            "native_home", "check_home"],
                           cwd=root, env=environment, text=True, capture_output=True,
                           timeout=real_cargo_bound())
        self.assertEqual(both.returncode, 0, both.stdout + both.stderr)
        invocation = [Path(path.read_text()) for path in set(records.glob("home-*")) - selected]
        self.assertEqual(len(invocation), 2, "the native test and the doctest must both run the home check")
        # Each executable's home was a fresh one: `check_home` found no
        # other executable's writes in it, wherever its home lay.
        homes = [*invocation, Path(next(iter(selected)).read_text())]
        invocation_home = Path((artifacts / "invocation-home").read_text())
        self.assertNotIn(invocation_home, homes, "a test executable ran in the invocation's own home")
        self.assertTrue(all(not path.exists() for path in [*homes, invocation_home]),
                        "test homes were not removed")
        self.assertEqual(marker.read_text(), "executed once")
        events = read_jsonl(progress / "events.jsonl")
        started = [value for value in events
                   if str(value.get("name", "")).endswith("inherited_receipt") and value.get("event") == "start"]
        self.assertEqual(len(started), 1, events)
        self.assertTrue(any(value.get("event") == "finish" and value.get("success") is True
                            and value.get("key") == started[0]["key"] for value in events), events)


RUNNER_SUITE = r"""
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time
import unittest

RECORD = Path(__file__).with_name("record.jsonl")


def record(**values):
    with RECORD.open("a") as stream:
        stream.write(json.dumps(values) + "\n")


def identity(pid):
    return pid, int(Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()[19])


class Case(unittest.TestCase):
    def test_a_leaks_a_child(self):
        child = subprocess.Popen(["sleep", "infinity"])
        record(test="child", process=identity(child.pid))

    def test_b_leaks_an_orphan(self):
        orphan = int(subprocess.run(["sh", "-c", "sleep infinity > /dev/null 2>&1 & echo $!"],
                                    capture_output=True, text=True, check=True).stdout)
        record(test="orphan", process=identity(orphan))

    def test_c_cleans_up(self):
        child = subprocess.Popen(["sleep", "infinity"])
        child.kill()
        child.wait()
        orphan = int(subprocess.run(["sh", "-c", "sleep infinity > /dev/null 2>&1 & echo $!"],
                                    capture_output=True, text=True, check=True).stdout)
        os.kill(orphan, signal.SIGKILL)
        # Nobody but the runner can reap an orphan: it is gone once the
        # runner did, while the test still runs.
        deadline = time.monotonic() + 60
        while Path(f"/proc/{orphan}").exists():
            self.assertLess(time.monotonic(), deadline, "the adopted orphan was never reaped")
        record(test="clean")

    def test_d_keeps_its_own_children_for_itself(self):
        child = subprocess.Popen([sys.executable, "-c", "raise SystemExit(7)"])
        handle = os.pidfd_open(child.pid)
        select.select([handle], [], [])
        os.close(handle)
        forked = os.fork()
        if forked == 0:
            os._exit(9)
        handle = os.pidfd_open(forked)
        select.select([handle], [], [])
        os.close(handle)
        # Both exited, and their exits reached the runner's handler first.
        signal.raise_signal(signal.SIGCHLD)
        self.assertEqual(child.wait(), 7)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(forked, 0)[1]), 9)
        record(test="own")

    def test_e_writes_temporaries(self):
        made = tempfile.mkdtemp()
        staged = Path(made, "file.partial")
        staged.write_text("x")
        staged.replace(Path(made, "file"))
        record(test="temporaries", tempdir=tempfile.gettempdir(), environment=os.environ["TMPDIR"],
               made=made)

    def test_f_leaves_a_writer_in_its_temporaries(self):
        writer = subprocess.Popen(
            ["bash", "-c", 'i=0; : > "$TMPDIR/w0"; echo ready; '
                           'while :; do i=$(((i + 1) % 64)); : > "$TMPDIR/w$i"; done'],
            stdout=subprocess.PIPE, text=True)
        self.assertEqual(writer.stdout.readline(), "ready\n")
        writer.stdout.close()
        record(test="writer", tempdir=tempfile.gettempdir(), process=identity(writer.pid))
"""


class PythonRunnerOwnershipTests(unittest.TestCase):
    """`checkpoint_unittest.py` owns what each test leaves behind: the
    processes it left running and its temporary directory."""

    def setUp(self):
        self.root = temp_dir(self)
        self.suite = self.root / "suite"
        write_file(self.suite / "test_fixture.py", RUNNER_SUITE)
        self.scratch = self.root / "scratch"
        self.scratch.mkdir()

    def checkpoint_env(self, *, scratch=None, drop_names=(), **extra):
        return clean_environ(
            drop_names=drop_names, drop_prefixes=("SEEDDESK_",),
            extra={"SEEDDESK_JOB_SCRATCH_DIRECTORY": str(self.scratch if scratch is None else scratch), **extra},
        )

    def run_checkpoint(self, suite=None, *, scratch=None, drop_names=(), **extra):
        return subprocess.run(
            [sys.executable, "-B", str(ROOT / "scripts/checkpoint_unittest.py"),
             "--start-directory", str(self.suite if suite is None else suite)],
            env=self.checkpoint_env(scratch=scratch, drop_names=drop_names, **extra),
            cwd=self.root, capture_output=True, text=True, timeout=300,
        )

    def run_suite(self):
        result = self.run_checkpoint()
        records = {}
        for value in read_jsonl(self.suite / "record.jsonl"):
            records[value.pop("test")] = value
        return result, records

    def test_the_runner_retires_what_each_test_leaves_and_fails_only_that_test(self):
        result, records = self.run_suite()
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 1, output)
        errors = {line.split(" ", 2)[1] for line in output.splitlines() if line.startswith("ERROR: ")}
        self.assertEqual(errors, {"test_a_leaks_a_child", "test_b_leaks_an_orphan",
                                  "test_f_leaves_a_writer_in_its_temporaries"}, output)
        # Named by executable, never by command line.
        for test, name in (("test_a_leaks_a_child", "sleep"), ("test_b_leaks_an_orphan", "sleep"),
                           ("test_f_leaves_a_writer_in_its_temporaries", "bash")):
            self.assertIn(f"{test} left 1 process running after it ended: {name}\n", output)
        self.assertNotIn("unremovable", output)
        for name in ("child", "orphan", "writer"):
            self.assertFalse(process_scope.process_runs(*records[name]["process"]),
                             f"the {name} a test left still runs")
        self.assertLessEqual({"clean", "own"}, records.keys(), "the tests that clean up ran to their end")

    def test_each_test_gets_its_own_temporary_directory_removed_after_it(self):
        _, records = self.run_suite()
        temporaries, writer = records["temporaries"], records["writer"]
        self.assertEqual(temporaries["tempdir"], temporaries["environment"])
        self.assertNotEqual(temporaries["tempdir"], writer["tempdir"])
        for directory in (temporaries["tempdir"], writer["tempdir"]):
            # Directly below the scratch directory, under the shortest name:
            # tests size Unix socket paths against their temporary directory.
            self.assertEqual(Path(directory).parent, self.scratch)
            self.assertTrue(Path(directory).name.isdigit(), directory)
            self.assertFalse(Path(directory).exists(), "a test's temporary directory outlived it")
        self.assertEqual(Path(temporaries["made"]).parent, Path(temporaries["tempdir"]))
        self.assertEqual(list(self.scratch.iterdir()), [])

    def test_a_run_whose_scratch_lies_under_dev_is_refused_before_any_test(self):
        # Tests' own sandboxes mount a fresh /dev (`bwrap --dev /dev`), so files of a scratch below /dev vanish
        # inside them: such a run would pass or fail by where its scratch was put, not by the commit.
        result = self.run_checkpoint(scratch="/dev")
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertIn("This run's scratch directory /dev lies under /dev", output)
        self.assertIn("use a TMPDIR under /tmp", output)
        self.assertFalse((self.suite / "record.jsonl").exists(), "a test ran with its scratch under /dev")

    def test_a_cancelled_run_ends_although_its_test_left_a_thread_running(self):
        """unittest re-raises cancellation (KeyboardInterrupt) without running tearDown/cleanups,
        leaving non-daemon threads alive to hang interpreter exit forever (seen in
        py-scheduler-runtime capture tests); one SIGTERM must still end the run.
        """
        suite = self.root / "cancelled"
        write_file(suite / "test_cancelled.py", CANCELLED_SUITE)
        pipe = self.enterContext(ManagedPipe(flags=os.O_CLOEXEC))
        environment = self.checkpoint_env(FIXTURE_ANNOUNCE=str(pipe.write_fd))
        output = self.root / "cancelled.log"
        try:
            with output.open("wb") as stream:  # atomic-write: exempt the runner's own live output, read after it ends
                process = subprocess.Popen(
                    [sys.executable, "-B", str(ROOT / "scripts/checkpoint_unittest.py"), "--start-directory", str(suite)],
                    env=environment, cwd=self.root, pass_fds=(pipe.write_fd,), stdout=stream, stderr=subprocess.STDOUT)
        finally:
            pipe.close_write()
        self.addCleanup(retire_process, process, terminate=False)
        words = self.announcements(pipe.read_fd)
        self.assertEqual(next(words, None), "waiting", output.read_text(errors="replace"))
        process.send_signal(signal.SIGTERM)
        # The runner either ends, which closes the last writer, or its exit
        # begins to join the threads that are no daemons.
        word = next(words, None)
        if word == "joining":
            status = dict(line.split(":\t", 1) for line in Path(f"/proc/{process.pid}/status").read_text().splitlines()
                          if line.split(":\t", 1)[0] in ("Threads", "SigPnd", "ShdPnd", "SigBlk", "SigIgn", "SigCgt"))
            process.send_signal(signal.SIGTERM)
            second = process.wait(timeout=RUNNER_STALL_SECONDS)
            self.fail("after its cancellation the runner's exit waits for ever for the thread its test left; "
                      f"its signal state then: {status}; a second TERM ended it with {second}\n"
                      + output.read_text(errors="replace"))
        self.assertIsNone(word, output.read_text(errors="replace"))
        self.assertEqual(process.wait(timeout=RUNNER_STALL_SECONDS), -signal.SIGTERM, output.read_text(errors="replace"))
        text = output.read_text(errors="replace")
        self.assertIn("CommandCancelled: command cancelled by signal 15", text)
        self.assertEqual([line for line in text.splitlines() if line.startswith("LeftRunning: ")],
                         ["LeftRunning: the run was cancelled by signal 15 while 1 thread a test started "
                          "still ran: fixture-loop"], text)

    def test_the_runner_disables_git_background_maintenance_by_default(self):
        suite = self.root / "git_maintenance"
        record = suite / "git_policy.json"
        write_file(
            suite / "test_git_policy.py",
            """import json, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

NATIVE = Path("/run/seeddesk-native-git")


def native_git() -> str:
    if NATIVE.is_file() and os.access(NATIVE, os.X_OK):
        return str(NATIVE)
    return shutil.which("git") or "/usr/bin/git"


class GitPolicyCase(unittest.TestCase):
    def test_commit_sees_disabled_background_maintenance(self):
        git = native_git()
        repo = Path(tempfile.mkdtemp())
        for args in (
            ["init", "-q", "-b", "main"],
            ["config", "user.name", "Fixture"],
            ["config", "user.email", "fixture@example.invalid"],
        ):
            subprocess.run([git, "-C", str(repo), *args], check=True)
        staged_file = repo / "file.txt.partial"
        staged_file.write_text("content\\n", encoding="utf-8")
        staged_file.replace(repo / "file.txt")
        subprocess.run([git, "-C", str(repo), "add", "-A"], check=True)
        policy = {
            "gc_auto": subprocess.run(
                [git, "--no-pager", "-C", str(repo), "config", "--get", "gc.auto"],
                check=True, capture_output=True, text=True).stdout.strip(),
            "maintenance_auto": subprocess.run(
                [git, "--no-pager", "-C", str(repo), "config", "--get", "maintenance.auto"],
                check=True, capture_output=True, text=True).stdout.strip(),
            "cli_override": subprocess.run(
                [git, "--no-pager", "-C", str(repo), "-c", "maintenance.auto=true",
                 "config", "--get", "maintenance.auto"],
                check=True, capture_output=True, text=True).stdout.strip(),
        }
        staged = Path(__file__).with_name("git_policy.json.partial")
        staged.write_text(json.dumps(policy), encoding="utf-8")
        staged.replace(Path(__file__).with_name("git_policy.json"))
        if os.environ.get("FIXTURE_COMMIT") == "1":
            subprocess.run([git, "-C", str(repo), "commit", "-qm", "fixture"], check=True)
""",
        )
        git_env = {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
        for extra, drop, expected_auto in (
            ({"FIXTURE_COMMIT": "1"}, (checkpoint_unittest.GIT_CONFIG_PARAMETERS_ENV,), "false"),
            ({checkpoint_unittest.GIT_CONFIG_PARAMETERS_ENV: "'maintenance.auto=true'"}, (), "true"),
        ):
            result = self.run_checkpoint(suite, drop_names=drop, **git_env, **extra)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(read_json(record),
                             {"gc_auto": "0", "maintenance_auto": expected_auto, "cli_override": "true"})

    def announcements(self, descriptor):
        pending = b""
        with selectors.DefaultSelector() as selector:
            selector.register(descriptor, selectors.EVENT_READ)
            while True:
                while b"\n" not in pending:
                    self.assertTrue(selector.select(RUNNER_STALL_SECONDS), "the runner neither spoke nor ended")
                    chunk = os.read(descriptor, 4096)
                    if not chunk:
                        return
                    pending += chunk
                line, _, pending = pending.partition(b"\n")
                yield line.decode()


# How long a real runner may stay silent before the test calls it stalled. It
# only detects a stall; every outcome is decided by what the runner does.
RUNNER_STALL_SECONDS = 120

# Read by every interpreter that starts with this directory on its module path: one line per start, so a test
# counts how often a program's interpreter started and reads the world each start found.
START_PROBE = r"""
import json, os, sys
_mask = os.umask(0)
os.umask(_mask)
with open(os.environ["FIXTURE_STARTS"], "a") as _stream:
    _stream.write(json.dumps(dict(pid=os.getpid(), mask=_mask, seed=os.environ.get("PYTHONHASHSEED"),
                                  zone=os.environ.get("TZ"), command=sys.orig_argv)) + "\n")
"""

WORLD_SUITE = r"""
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time
import unittest

NAMES = ("PATH", "LANG", "LANGUAGE", "LC_ALL", "LC_TIME", "TZ", "PYTHONHASHSEED")


class Case(unittest.TestCase):
    def test_reads_its_world(self):
        mask = os.umask(0)
        os.umask(mask)
        made = Path(tempfile.mkdtemp(), "made")
        made.touch()
        child = subprocess.run(
            [sys.executable, "-c", "import os, sys; print(os.environ.get('PYTHONHASHSEED'), hash('seeddesk'))"],
            capture_output=True, text=True, check=True).stdout.split()
        record = Path(__file__).with_name("world.json")
        staged = record.with_name(record.name + ".partial")
        staged.write_text(json.dumps(dict(
            mask=mask, made=stat.S_IMODE(made.stat().st_mode), world={name: os.environ.get(name) for name in NAMES},
            randomized=sys.flags.hash_randomization, hashed=str(hash("seeddesk")), child=child,
            zone=time.strftime("%Z"))))
        staged.replace(record)
        self.assertNotIn("FIXTURE_FAIL", os.environ, "the fixture was asked to fail")
"""


class PythonRunnerWorldTests(unittest.TestCase):
    """Whoever starts `checkpoint_unittest.py`, its tests run in the one declared world: the job's file mask,
    search path, locale and time zone, and a hash seed that has a name.

    A test's result must not follow what differs between two runs of one commit and nobody set. The pool's job
    runner sets a job's mask and its Worker the environment, but a run started any other way (a proof run by
    hand, a stage tool) inherited its login's: under a shell's mask 002 a fixture made by a plain create was
    group-writable and a check of installed files refused it, and under Python's random hash seed the order of a
    set decided a test in one run of a dozen. The seed is one fixed number in every run: a number that varied
    between runs, however it was drawn and named, would again be something a result can follow."""

    def setUp(self):
        self.root = temp_dir(self)
        self.suite = self.root / "suite"
        write_file(self.suite / "test_world.py", WORLD_SUITE)
        self.scratch = self.root / "scratch"
        self.scratch.mkdir()
        probe = self.root / "probe"
        write_file(probe / "sitecustomize.py", START_PROBE)
        self.starts = self.root / "starts.jsonl"
        self.base = {name: os.environ[name] for name in ("HOME", "USER", "LOGNAME") if name in os.environ}
        self.base.update(PYTHONPATH=str(probe), FIXTURE_STARTS=str(self.starts),
                         SEEDDESK_JOB_SCRATCH_DIRECTORY=str(self.scratch))

    def run_runner(self, world, *, flags=("-B",), command=None, mask=FOREIGN_MASK, executable=None, **extra):
        record = self.suite / "world.json"
        record.unlink(missing_ok=True)
        self.starts.unlink(missing_ok=True)
        if command is None:
            command = [sys.executable, *flags, str(ROOT / "scripts/checkpoint_unittest.py"),
                       "--start-directory", str(self.suite)]
        process = subprocess.Popen(command, env={**self.base, **world, **extra}, cwd=self.root, umask=mask,
                                   executable=executable, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        output, _ = process.communicate()  # The runner's own end, however long the machine takes.
        starts = read_jsonl(self.starts, missing_ok=True)
        return (process.returncode, output, [start for start in starts if start["pid"] == process.pid],
                read_json(record) if record.exists() else None)

    def test_both_runners_declare_the_one_world_the_pool_gives_a_job(self):
        # Each runner names the world for itself, so that a fixture can copy it alone and the Python runner can
        # enter it before it imports anything: here the copies are held to each other and the shared declaration.
        import test_job_runner

        for runner in (checkpoint_unittest, rust_test_runtime):
            with self.subTest(runner=runner.__name__):
                self.assertEqual(runner.WORLD_UMASK, test_job_runner.JOB_UMASK)
                self.assertEqual(runner.WORLD_ENVIRONMENT, SET_DECLARED_WORLD)
        self.assertEqual((checkpoint_unittest.HASH_SEED_ENV, checkpoint_unittest.FIXED_HASH_SEED),
                         (rust_test_runtime.HASH_SEED_ENV, rust_test_runtime.FIXED_HASH_SEED))
        largest = (1 << 32) - 1
        for started_in, seed in (
                ({}, "0"), (FOREIGN_WORLD, "0"), ({"PYTHONHASHSEED": "random"}, "0"), ({"PYTHONHASHSEED": ""}, "0"),
                ({"PYTHONHASHSEED": str(largest)}, str(largest)), ({"PYTHONHASHSEED": "05"}, "5"),
                ({"PYTHONHASHSEED": str(largest + 1)}, "0"),
                ({CONTENTION_SEED_ENV: "7"}, "0"), ({CONTENTION_SEED_ENV: "9", "PYTHONHASHSEED": "5"}, "5"),
                ({"LC_ALL": "C.UTF-8", "HOME": "/home/someone", "LC_MESSAGES": "C.UTF-8"}, "0")):
            with self.subTest(started_in=started_in):
                world = checkpoint_unittest.world_environment(started_in)
                self.assertEqual(world, rust_test_runtime.world_environment(started_in))
                self.assertEqual(world, checkpoint_unittest.world_environment(world), "entering it twice changes it")
                self.assertEqual(world["PYTHONHASHSEED"], seed)
                kept = {name: value for name, value in started_in.items()
                        if name in ("HOME", CONTENTION_SEED_ENV) or (name, value) == ("LC_ALL", "C.UTF-8")}
                self.assertEqual(world, {**kept, **SET_DECLARED_WORLD, "PYTHONHASHSEED": seed})

    def test_the_runner_gives_its_tests_the_declared_world_whoever_started_it(self):
        status, output, _, read = self.run_runner(FOREIGN_WORLD)
        self.assertEqual(status, 0, output)
        self.assertEqual((read["mask"], read["made"]), (DECLARED_MASK, 0o644), output)
        self.assertEqual(read["world"], {**DECLARED_WORLD, "PYTHONHASHSEED": "0"}, output)
        self.assertEqual(read["zone"], "UTC", "the interpreter's own local time is not the declared zone")
        self.assertEqual(read["randomized"], 0, "the interpreter runs under a seed nobody named")
        self.assertEqual(read["child"], ["0", read["hashed"]], "a program the test starts hashes text otherwise")
        self.assertIn("Python hash seed 0 (the one fixed seed of every run)", output)

    def test_the_seed_is_the_one_fixed_number_unless_the_caller_names_another(self):
        # Nothing a run is handed varies it: not the seed of a Flake Gate pass's lock contention, which a job
        # carries beside it. Only a caller's own PYTHONHASHSEED, a person looking into a failure by hand, names
        # another, and the run says so.
        for world, seed, words in (
                ({**FOREIGN_WORLD, "PYTHONHASHSEED": "random"}, "0", "Python hash seed 0 (the one fixed seed"),
                ({**FOREIGN_WORLD, "SEEDDESK_LOCK_CONTENTION_SEED": "7"}, "0",
                 "Python hash seed 0 (the one fixed seed"),
                ({**FOREIGN_WORLD, "PYTHONHASHSEED": "5"}, "5", "Python hash seed 5 (named by whoever started"),
                ({**FOREIGN_WORLD, "SEEDDESK_LOCK_CONTENTION_SEED": "7", "PYTHONHASHSEED": "5"}, "5",
                 "Python hash seed 5 (named by whoever started")):
            with self.subTest(world=world):
                status, output, _, read = self.run_runner(world)
                self.assertEqual(status, 0, output)
                self.assertEqual(read["world"]["PYTHONHASHSEED"], seed, output)
                self.assertEqual(read["child"], [seed, read["hashed"]], output)
                self.assertIn(words, output)

    def test_a_failed_run_ends_by_naming_the_seed_that_repeats_it(self):
        status, output, _, _ = self.run_runner(FOREIGN_WORLD, FIXTURE_FAIL="1")
        self.assertEqual(status, 1, output)
        self.assertIn("PYTHONHASHSEED=0 repeats", output.splitlines()[-1], output)
        passed = self.run_runner(FOREIGN_WORLD)[1]
        self.assertNotIn("PYTHONHASHSEED=0 repeats", passed.splitlines()[-1], "a passing run ends as it did")

    def test_the_runner_starts_again_once_and_only_where_its_world_was_not_the_declared_one(self):
        _, output, starts, read = self.run_runner(FOREIGN_WORLD)
        self.assertEqual([(start["mask"], start["seed"], start["zone"]) for start in starts],
                         [(FOREIGN_MASK, None, FOREIGN_WORLD["TZ"]), (DECLARED_MASK, "0", "UTC")], output)
        self.assertEqual(read["mask"], DECLARED_MASK, output)
        status, output, starts, read = self.run_runner({**SET_DECLARED_WORLD, "PYTHONHASHSEED": "0"})
        self.assertEqual(status, 0, output)
        self.assertEqual(len(starts), 1, "a runner started in the declared world started again")
        self.assertEqual(read["mask"], DECLARED_MASK, "the mask is set without a second start")

    def test_the_runner_that_starts_again_keeps_its_command_line_word_for_word(self):
        # A job's command names the interpreter as `python3`; whatever reads the runner's command line (a
        # process table, a supervisor's record) must see one program, started once.
        command = ["python3", "-B", str(ROOT / "scripts/checkpoint_unittest.py"), "--start-directory", str(self.suite)]
        status, output, starts, _ = self.run_runner(FOREIGN_WORLD, command=command, executable=sys.executable)
        self.assertEqual(status, 0, output)
        self.assertEqual([start["command"] for start in starts], [command, command], output)

    def test_a_runner_that_cannot_reach_the_declared_world_refuses_and_never_starts_a_third_time(self):
        # The marker a restarted runner carries, still outside the declared world: started again, it would loop.
        status, output, starts, read = self.run_runner(FOREIGN_WORLD, _SEEDDESK_TEST_WORLD_RESTART="1")
        self.assertEqual((status, read, len(starts)), (2, None, 1), output)
        self.assertIn("was started again in the declared world and is still outside it", output)
        # An interpreter told to ignore its environment runs under a seed nobody can name.
        status, output, _, read = self.run_runner(FOREIGN_WORLD, flags=("-I", "-B"))
        self.assertEqual((status, read), (2, None), output)
        self.assertIn("ignores PYTHONHASHSEED", output)
        # So does one told to draw a seed although its environment names the fixed one (-R): the seed the run
        # would print is not the seed it runs under.
        status, output, starts, read = self.run_runner({**SET_DECLARED_WORLD, "PYTHONHASHSEED": "0"}, flags=("-R", "-B"))
        self.assertEqual((status, read), (2, None), output)
        self.assertLessEqual(len(starts), 2, "a runner whose seed cannot be named started a third time")
        self.assertIn("is still outside it", output)

    def test_a_program_that_hosts_the_runner_gets_the_world_in_place_and_must_name_the_seed(self):
        # The guest suite's component runner runs this runner inside its own process: starting that process
        # again would repeat what the host already did, so the world is put in place and the seed must be named.
        host = ("import runpy, sys; "
                f"sys.path.insert(0, {str(ROOT / 'scripts')!r}); "
                f"sys.argv = [{str(ROOT / 'scripts/checkpoint_unittest.py')!r}, '--start-directory', {str(self.suite)!r}]; "
                "runpy.run_path(sys.argv[0], run_name='__main__')")
        status, output, starts, read = self.run_runner({**FOREIGN_WORLD, "PYTHONHASHSEED": "7"},
                                                       command=[sys.executable, "-B", "-c", host])
        self.assertEqual(status, 0, output)
        self.assertEqual(len(starts), 1, "the host was started again")
        self.assertEqual((read["mask"], read["made"]), (DECLARED_MASK, 0o644), output)
        self.assertEqual(read["world"], {**DECLARED_WORLD, "PYTHONHASHSEED": "7"}, output)
        self.assertEqual(read["zone"], "UTC", "the host's own local time is not the declared zone")
        status, output, starts, read = self.run_runner(FOREIGN_WORLD, command=[sys.executable, "-B", "-c", host])
        self.assertEqual((status, read, len(starts)), (2, None, 1), output)
        self.assertIn("must start it with PYTHONHASHSEED naming a number", output)
        # A host that writes the name into its environment once it runs has named nothing: its interpreter drew
        # its seed when it started.
        late = "import os; os.environ['PYTHONHASHSEED'] = '0'; " + host
        status, output, starts, read = self.run_runner(FOREIGN_WORLD, command=[sys.executable, "-B", "-c", late])
        self.assertEqual((status, read, len(starts)), (2, None, 1), output)
        self.assertIn("must start it with PYTHONHASHSEED naming a number", output)


# A test that waits for its command inside a cancellation scope, as a test of a
# scheduler client does, while a thread it started, which only its cleanup
# stops, still runs, as the capture tests' Runtime loop does.
CANCELLED_SUITE = r"""
import os
import threading
import unittest

import process_scope

ANNOUNCE = int(os.environ["FIXTURE_ANNOUNCE"])


def announce(word):
    os.write(ANNOUNCE, word.encode() + b"\n")


class Case(unittest.TestCase):
    def test_waits_for_its_command(self):
        stopped = threading.Event()
        loop = threading.Thread(target=stopped.wait, name="fixture-loop")
        loop.start()
        self.addCleanup(loop.join)
        self.addCleanup(stopped.set)
        # The interpreter's exit calls this just before it joins every thread
        # that is not a daemon.
        threading._register_atexit(lambda: announce("joining"))
        released = threading.Event()
        with process_scope.cancellation_scope() as cancellation:
            with cancellation.defer(), cancellation.subscribe(lambda _number: released.set()):
                announce("waiting")
                released.wait()
            cancellation.checkpoint()
"""


class PythonCgroupFixtureTests(unittest.TestCase):
    """Model kernel control files; all test execution still uses real admission."""

    def setUp(self):
        self.root = temp_dir(self)
        self.parent = self.root / "admitted-model"
        write_file(self.parent / "cgroup.subtree_control", "memory\n")
        write_file(self.parent / "memory.max", "2048\n")
        self.factory = cgroup_fixture._Factory(str(self.parent))
        make = self.factory.groups.make

        def make_model_group(**options):
            root = make(**options)
            for name, value in {"memory.max": "max\n", "memory.oom.group": "0\n",
                                "cgroup.subtree_control": "", "cgroup.kill": "",
                                "cgroup.events": "populated 0\n"}.items():
                write_file(root / name, value)
            return root

        enter_patches(
            self, cgroup_fixture, _lease_standing=lambda _lease: None,
            _remove_children=self.remove_model_children,
            _runner_factory=cgroup_fixture.ContextVar("model-runner", default=self.factory),
        )
        enter_patches(self, cgroup_fixture.os, sched_getaffinity=lambda _pid: {1, 3})
        enter_patches(self, self.factory.groups, make=make_model_group)

    @staticmethod
    def remove_model_children(descriptor):
        # On cgroupfs the kernel controls are virtual and do not obstruct rmdir.
        # These ordinary files stand in for those controls in this unit model.
        with os.scandir(descriptor) as entries:
            for entry in entries:
                if entry.is_dir(follow_symlinks=False):
                    child = os.open(entry.name, cgroup_fixture._DIRECTORY, dir_fd=descriptor)
                    try:
                        PythonCgroupFixtureTests.remove_model_children(child)
                    finally:
                        os.close(child)
                    os.rmdir(entry.name, dir_fd=descriptor)
                else:
                    os.unlink(entry.name, dir_fd=descriptor)

    def test_fresh_divided_children_inherit_ceiling_and_affinity_without_touching_parent(self):
        from dataclasses import FrozenInstanceError
        with cgroup_fixture._test_scope():
            with cgroup_fixture.owned_cgroup() as first, cgroup_fixture.owned_cgroup() as second:
                self.assertNotEqual(first.root, second.root)
                self.assertEqual(first.root.parent, self.parent)
                self.assertEqual(first.main, first.root / "main")
                self.assertTrue(first.main.is_dir())
                self.assertEqual((first.device, first.inode),
                                 (first.root.stat().st_dev, first.root.stat().st_ino))
                self.assertEqual(first.ceiling, 2048)
                self.assertEqual(first.cpus, (1, 3))
                self.assertEqual((first.root / "memory.max").read_text(), "2048\n")
                self.assertEqual((first.root / "memory.oom.group").read_text(), "1\n")
                self.assertEqual((first.root / "cgroup.subtree_control").read_text(), "+memory\n")
                with self.assertRaises(FrozenInstanceError):
                    first.ceiling = 4096
            self.assertFalse(first.root.exists())
            self.assertFalse(second.root.exists())
        self.assertEqual(sorted(path.name for path in self.parent.iterdir()),
                         ["cgroup.subtree_control", "memory.max"])
        self.assertEqual((self.parent / "memory.max").read_text(), "2048\n")
        self.assertEqual((self.parent / "cgroup.subtree_control").read_text(), "memory\n")

    def test_body_failure_and_partial_setup_retire_every_acquired_child(self):
        with cgroup_fixture._test_scope():
            with self.assertRaisesRegex(ValueError, "body failed"):
                with cgroup_fixture.owned_cgroup() as group:
                    raise ValueError("body failed")
            self.assertFalse(group.root.exists())
            write = cgroup_fixture._write
            for failing_control in ("memory.max", "memory.oom.group", "cgroup.subtree_control"):
                def fail_control(descriptor, name, value):
                    if name == failing_control:
                        raise OSError("setup failed")
                    return write(descriptor, name, value)
                with self.subTest(control=failing_control), \
                        mock.patch.object(cgroup_fixture, "_write", side_effect=fail_control), \
                        self.assertRaisesRegex(OSError, "setup failed"):
                    with cgroup_fixture.owned_cgroup():
                        self.fail("partial setup executed a body")
            self.assertEqual(len(list(self.parent.iterdir())), 2)

    def test_testownership_retires_a_forgotten_context_and_revokes_copied_scope(self):
        from contextvars import copy_context
        scratch = self.root / "scratch"
        scratch.mkdir()
        ownership = checkpoint_unittest.TestOwnership(scratch)
        ownership.begin()
        forgotten = cgroup_fixture.owned_cgroup()
        group = forgotten.__enter__()
        copied = copy_context()
        self.assertEqual(ownership.end("fixture-test"), [])
        self.assertFalse(group.root.exists())
        self.assertEqual(list(scratch.iterdir()), [])
        forgotten.__exit__(None, None, None)
        with self.assertRaisesRegex(cgroup_fixture.CgroupFixtureError, "active standard"):
            copied.run(cgroup_fixture.owned_cgroup().__enter__)

    def test_worker_removed_group_is_idempotent_but_replacement_is_never_touched(self):
        with cgroup_fixture._test_scope():
            with cgroup_fixture.owned_cgroup() as group:
                descriptor = os.open(group.root, cgroup_fixture._DIRECTORY)
                try:
                    self.remove_model_children(descriptor)
                finally:
                    os.close(descriptor)
                os.rmdir(group.root)
        with cgroup_fixture._test_scope():
            context = cgroup_fixture.owned_cgroup()
            group = context.__enter__()
            moved = group.root.with_name(group.root.name + "-moved")
            group.root.rename(moved)
            group.root.mkdir()
            marker = group.root / "untouched"
            marker.touch()
            try:
                with self.assertRaisesRegex(cgroup_fixture.CgroupFixtureError, "replaced"), \
                        mock.patch.object(cgroup_fixture, "_write", side_effect=AssertionError("touched replacement")):
                    context.__exit__(None, None, None)
                self.assertTrue(marker.exists())
            finally:
                marker.unlink()
                group.root.rmdir()
                moved.rename(group.root)

    def test_retirement_waits_for_actual_empty_evidence_before_removing_the_tree(self):
        with cgroup_fixture._test_scope():
            context = cgroup_fixture.owned_cgroup()
            group = context.__enter__()
            poller = mock.Mock()
            with mock.patch.object(cgroup_fixture.os, "read", side_effect=[b"populated 1\n", b"populated 0\n"]), \
                    mock.patch.object(cgroup_fixture.select, "poll", return_value=poller):
                context.__exit__(None, None, None)
            poller.poll.assert_called_once_with(1000)
            self.assertFalse(group.root.exists())

    def test_actual_cancellation_owner_covers_mkdir_open_and_registration(self):
        for stage in ("post-mkdir", "post-open", "pre-append"):
            with self.subTest(stage=stage), cgroup_fixture._test_scope():
                owner = cgroup_fixture._test_owner.get()
                descriptors, requests = [], []
                make = self.factory.groups.make
                opening = os.open

                def request():
                    actual = process_scope.current_cancellation()
                    self.assertIs(actual, cancellation)
                    requests.append(stage)
                    actual.request(signal.SIGINT)

                def made(*args, **kwargs):
                    root = make(*args, **kwargs)
                    if stage == "post-mkdir":
                        request()
                    return root

                def opened(path, flags, *args, **kwargs):
                    descriptor = opening(path, flags, *args, **kwargs)
                    if Path(path).parent == self.parent and flags & os.O_DIRECTORY:
                        descriptors.append(descriptor)
                        if stage == "post-open":
                            request()
                    return descriptor

                class Registration(list):
                    def append(self, fixture):
                        if stage == "pre-append":
                            request()
                        super().append(fixture)

                owner.fixtures = Registration()
                with self.assertRaises(process_scope.CommandCancelled), \
                        process_scope.cancellation_scope() as cancellation, \
                        mock.patch.object(self.factory.groups, "make", side_effect=made), \
                        mock.patch.object(cgroup_fixture.os, "open", side_effect=opened):
                    with cgroup_fixture.owned_cgroup():
                        self.fail("a cancelled acquisition executed a test body")
                self.assertEqual(requests, [stage])
                self.assertEqual(cancellation.received_signals, [signal.SIGINT])
                self.assertEqual(len(descriptors), 1)
                with self.assertRaises(OSError):
                    os.fstat(descriptors[0])
                self.assertEqual(len(owner.fixtures), 1, "cancellation escaped before cleanup registration")
                self.assertTrue(all(fixture.descriptor is None for fixture in owner.fixtures))
                self.assertEqual(len(list(self.parent.iterdir())), 2, "a cancelled acquisition stranded a child")

    def test_synchronous_registration_failure_rolls_back_the_unregistered_child_and_descriptor(self):
        with cgroup_fixture._test_scope():
            owner = cgroup_fixture._test_owner.get()
            acquired = []

            class RefusedRegistration(list):
                def append(self, fixture):
                    acquired.append((fixture.group.root, fixture.descriptor))
                    raise RuntimeError("registration failed")

            owner.fixtures = RefusedRegistration()
            with self.assertRaisesRegex(RuntimeError, "registration failed"):
                with cgroup_fixture.owned_cgroup():
                    self.fail("unregistered acquisition executed a test body")
            self.assertEqual(owner.fixtures, [])
            self.assertEqual(len(acquired), 1)
            root, descriptor = acquired[0]
            self.assertFalse(root.exists())
            with self.assertRaises(OSError):
                os.fstat(descriptor)

    def test_refusals_never_allocate_and_test_authority_is_process_bound(self):
        def assert_refused(pattern, message):
            with self.assertRaisesRegex(cgroup_fixture.CgroupFixtureError, pattern):
                with cgroup_fixture.owned_cgroup():
                    self.fail(message)

        with cgroup_fixture._test_scope():
            with mock.patch.object(cgroup_fixture, "_lease_standing", return_value="admission ended"), \
                    mock.patch.object(self.factory.groups, "make", side_effect=AssertionError("allocated")):
                assert_refused("live Test Worker Pool", "invalid admission executed a body")
            with mock.patch.object(self.factory.groups, "parent", None):
                assert_refused("no delegated", "missing delegation executed a body")
            write_file(self.parent / "memory.max", "max\n")
            assert_refused("no finite memory ceiling", "unbounded parent issued a fixture")
            with mock.patch.object(cgroup_fixture.os, "getpid", return_value=-1):
                assert_refused("active standard", "a subprocess borrowed parent authority")
        # The outer test runner's scope is restored, so explicitly clear it
        # to model class/module fixtures and a non-runner entry point.
        token = cgroup_fixture._test_owner.set(None)
        try:
            assert_refused("active standard", "unowned execution acquired a child")
        finally:
            cgroup_fixture._test_owner.reset(token)


class RetireSessionTests(unittest.TestCase):
    def test_every_process_of_the_session_but_its_leader_is_ended(self):
        leader = _start_session_leader(self, "sleep infinity & sh -c 'sleep infinity' & echo $!; read -r line")
        int(leader.stdout.readline())
        members = process_scope.session_members(leader.pid)
        # The two backgrounded jobs, and the sleep the inner shell may have
        # started already.
        self.assertGreaterEqual(len(members), 2, members)
        process_scope.retire_session(leader.pid, deadline=time.monotonic() + 60)
        self.assertFalse(any(process_scope.process_runs(*member)
                             for member in process_scope.session_members(leader.pid)))
        self.assertIsNone(leader.poll(), "the session's leader is its owner's to end")

    def test_a_member_still_running_at_the_deadline_is_reported(self):
        leader = _start_session_leader(self, "sleep infinity & echo $!; read -r line")
        int(leader.stdout.readline())
        self.addCleanup(process_scope.retire_session, leader.pid, deadline=time.monotonic() + 60)
        with mock.patch.object(process_scope, "process_runs", return_value=True), \
             self.assertRaisesRegex(TimeoutError, "still run"):
            process_scope.retire_session(leader.pid, deadline=time.monotonic())


_LEADER = ("import os, signal\n"
           "member = os.fork()\n"
           "if member == 0:\n"
           "    signal.pause()\n"
           "    os._exit(0)\n"
           "print(member, flush=True)\n")
_LEADERS_PARENT = ("import subprocess, sys\n"
                   f"leader = subprocess.Popen([sys.executable, '-c', {_LEADER!r}], stdin=subprocess.DEVNULL,\n"
                   "                          stdout=subprocess.PIPE, start_new_session=True)\n"
                   "print(leader.pid, int(leader.stdout.readline()), flush=True)\n"
                   "sys.stdin.readline()\n"
                   "leader.wait()\n"
                   "print('reaped', flush=True)\n"
                   "sys.stdin.readline()\n")


class ReapedLeaderTests(unittest.TestCase):
    """Reaped session/pgrp leader whose PID remains held by a live member causes pidfd_open to
    return EINVAL on kernels <6.16 (guest 6.8) and ESRCH on >=6.16—seen in supervision_restart
    cleanup when _kill_tree pinned a just-reaped child (Errno 22). States are built
    deterministically without timers.
    """

    def setUp(self):
        _enter_process_scope(self)

    def pinned(self, pid: int) -> int:
        handle = os.pidfd_open(pid)
        self.addCleanup(os.close, handle)
        return handle

    @staticmethod
    def ended(handle: int) -> bool:
        return bool(select.select([handle], [], [], 0)[0])

    def reaped_leader_with_a_live_member(self) -> tuple[int, int]:
        """(leader, pinned member): the leader is this process's child, reaped here; the member, adopted by
        this process (a child subreaper) when its leader exited, runs on until this test's scope ends it."""
        with subprocess.Popen([sys.executable, "-c", _LEADER], stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, start_new_session=True) as leader:
            member = self.pinned(int(leader.stdout.readline()))
        self.assertEqual(leader.returncode, 0)
        return leader.pid, member

    def test_the_kernel_names_no_process_to_pin_and_pin_process_says_it_is_gone(self):
        leader, member = self.reaped_leader_with_a_live_member()
        with self.assertRaises(OSError) as raw:
            os.pidfd_open(leader)
        self.assertIn(errno.errorcode[raw.exception.errno], ("EINVAL", "ESRCH"))
        with self.assertRaises(ProcessLookupError):
            process_scope.pin_process(leader)
        self.assertFalse(self.ended(member))

    def test_draining_a_scope_past_a_reaped_leader_ends_the_member_it_left(self):
        with descendant_scope():
            leader, member = self.reaped_leader_with_a_live_member()
            # The leader's number as a stale list of this process's children names it.
            process_scope._kill_tree(leader, os.getpid())
            self.assertFalse(self.ended(member), "the member runs until the scope drains this process's children")
        self.assertTrue(self.ended(member), "draining the scope ended the member its reaped leader left")

    def test_ending_a_tree_past_a_reaped_leader_ends_the_member_of_its_group_and_session(self):
        with subprocess.Popen([sys.executable, "-c", _LEADERS_PARENT], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True) as root:
            leader, member = map(int, root.stdout.readline().split())
            member_handle = self.pinned(member)
            listed = process_scope._child_pids(root.pid)
            self.assertIn(leader, listed)
            root.stdin.write("reap\n")
            root.stdin.flush()
            self.assertEqual(root.stdout.readline(), "reaped\n")
            # The member is no child of the root's any more: its leader's exit gave it to this subreaper.
            self.assertEqual(int(Path(f"/proc/{member}/stat").read_text().rpartition(")")[2].split()[1]), os.getpid())
            walk = process_scope._child_pids
            with mock.patch.object(process_scope, "_child_pids",
                                   lambda pid: listed if pid == root.pid else walk(pid)):
                process_scope.end_process_tree(root.pid, process_scope.start_ticks(root.pid),
                                               deadline=time.monotonic() + 60)
            self.assertTrue(self.ended(member_handle), "the reaped leader's member outlived its tree")
            self.assertEqual(root.wait(), -signal.SIGKILL)

    def test_a_number_the_kernel_answers_einval_for_is_never_signalled_by_the_tree_walk(self):
        child = subprocess.Popen([sys.executable, "-c", "import signal; signal.pause()"])
        self.addCleanup(child.wait)
        self.addCleanup(child.kill)
        pin = os.pidfd_open

        def no_thread_group_leader(pid, *arguments):
            if pid == child.pid:
                raise OSError(errno.EINVAL, os.strerror(errno.EINVAL))
            return pin(pid, *arguments)

        with mock.patch.object(process_scope.os, "pidfd_open", no_thread_group_leader), \
             mock.patch.object(process_scope.signal, "pidfd_send_signal") as sent:
            process_scope._kill_tree(child.pid)
        sent.assert_not_called()
        self.assertIsNone(child.poll(), "an unpinned number is never signalled")

    def test_a_session_member_the_kernel_answers_einval_for_is_ended_on_the_next_pass(self):
        leader = _start_session_leader(self, "sleep infinity & sleep infinity & echo; read -r line")
        leader.stdout.readline()
        members = process_scope.session_members(leader.pid)
        self.assertEqual(len(members), 2, members)
        pin, answered = os.pidfd_open, []

        def reaped_once(pid, *arguments):
            if pid == members[0][0] and not answered:
                answered.append(pid)
                raise OSError(errno.EINVAL, os.strerror(errno.EINVAL))
            return pin(pid, *arguments)

        with mock.patch.object(process_scope.os, "pidfd_open", reaped_once):
            process_scope.retire_session(leader.pid, deadline=time.monotonic() + 60)
        self.assertEqual(answered, [members[0][0]])
        self.assertFalse(any(process_scope.process_runs(*member) for member in members))

    def test_pin_process_answers_gone_for_each_kernel_answer_that_means_it_and_raises_a_callers_error(self):
        handle = process_scope.pin_process(os.getpid())
        os.close(handle)
        for code in (errno.ESRCH, errno.EINVAL, errno.ENOENT):
            with self.subTest(errno.errorcode[code]), \
                 mock.patch.object(process_scope.os, "pidfd_open", side_effect=OSError(code, os.strerror(code))), \
                 self.assertRaises(ProcessLookupError):
                process_scope.pin_process(4242)
        for number in (0, -1):
            with self.subTest(number), self.assertRaises(OSError) as refused:
                process_scope.pin_process(number)
            self.assertNotIsInstance(refused.exception, ProcessLookupError)
            self.assertEqual(refused.exception.errno, errno.EINVAL)
        with mock.patch.object(process_scope.os, "pidfd_open", side_effect=OSError(errno.EMFILE, "full")), \
             self.assertRaises(OSError) as full:
            process_scope.pin_process(4242)
        self.assertEqual(full.exception.errno, errno.EMFILE)

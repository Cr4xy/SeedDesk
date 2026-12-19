"""Process-level proofs for scripts/release-builds.py: verifies the release coordinator never
builds, locks, or replaces fault executables published by checked builds
(scripts/runtime_components.py fault).
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

import ast
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import subprocess
import sys
import threading
import tomllib
import unittest
from unittest import mock

from repo_test_support import (
    ROOT,
    capture_streams,
    init_git_repo,
    load_script_module,
    patch_attrs,
    read_json,
    read_jsonl,
    retire_process,
    temp_dir,
    write_file,
    write_script,
)

# A complete fixture runs three build stubs, probes every emitted artifact and
# publishes its snapshot with real filesystem durability. Its outer wait must
# cover contention from the complete gate's simultaneous native builds.
BUILD_COMPLETION_SECONDS = 120.0
BUILD_CLEANUP_SECONDS = 30.0

RELEASE_BUILDS_SCRIPT = ROOT / "scripts/release-builds.py"
RELEASE_BUILDS = load_script_module("seeddesk_release_builds_test", RELEASE_BUILDS_SCRIPT)
import build_cache  # noqa: E402
import production_check  # noqa: E402
import rust_formatting  # noqa: E402
import runtime_components  # noqa: E402
from directory_watch import await_exit, await_path, wait_until  # noqa: E402
# Hang guard (not a measurement) sized for gate load: a 15 s guard tripped on a <10 s run at load
# avg 217 on 24 cores alongside Clippy, while idle hosts pay nothing since waits end on exit.
# Whole builds use BUILD_COMPLETION_SECONDS; fake builds share this budget for held-step and
# forked-descendant waits.
BOUNDED_STEP_SECONDS = 60.0
RELEASE_ARTIFACTS = (
    "seeddesk-mutator",
    "seeddesk-desktop",
    "seeddesk-session-bus-holder",
    "seeddesk-renderer",
    "seeddesk",
    "seeddeskctl",
    "seeddesk-recorder",
    "seeddesk-app-catalog",
    "seeddesk-merge-manager",
    "seeddesk_vm_wayland_probe",
    "seeddesk_vm_shutdown_probe",
    "seeddesk_vm_mutator_seed",
)
# The order a complete build runs its components in, one command at a time.
STEPS = ("mutator", "desktop", "renderer", "root", "merge-manager")
BUILD_ID = "0123456789abcdef"


def manifest_binary_names(manifest: Path) -> set[str]:
    document = tomllib.loads(manifest.read_text(encoding="utf-8"))
    names = {entry["name"] for entry in document.get("bin", [])}
    source = manifest.parent / "src"
    if (source / "main.rs").is_file():
        names.add(document["package"]["name"])
    names.update(path.stem for path in (source / "bin").glob("*.rs"))
    return names


def coordinator_artifact_names() -> tuple[str, ...]:
    tree = ast.parse(
        (ROOT / "scripts/release-builds.py").read_text(encoding="utf-8")
    )
    for statement in tree.body:
        if not isinstance(statement, ast.Assign):
            continue
        if any(
            isinstance(target, ast.Name) and target.id == "RELEASE_ARTIFACTS"
            for target in statement.targets
        ):
            value = ast.literal_eval(statement.value)
            if isinstance(value, tuple) and all(
                isinstance(name, str) for name in value
            ):
                return value
    raise AssertionError("release-builds.py has no literal RELEASE_ARTIFACTS tuple")


RECORDING_BUILD = r'''#!/usr/bin/env python3
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import shlex
import sys
import time


arguments = sys.argv[1:]
leaf = Path(sys.argv[0]).name
log_directory = Path(os.environ["RELEASE_TEST_LOG"])
sys.path.insert(0, os.environ["RELEASE_TEST_HELPERS"])
import directory_watch


def option(name):
    return arguments[arguments.index(name) + 1] if name in arguments else None


target = Path(option("--target-dir"))
build_id = option("--build-id")
if leaf == "cargo.sh" and option("-p") == "seeddesk-merge-manager":
    step = "merge-manager"
    artifact_names = ["seeddesk-merge-manager"]
elif leaf == "cargo.sh" and option("-p") == "seeddesk-renderer":
    step = "renderer"
    artifact_names = ["seeddesk-renderer"]
elif leaf == "cargo.sh":
    step = "root"
    artifact_names = [
        "seeddesk",
        "seeddeskctl",
        "seeddesk-recorder",
        "seeddesk-app-catalog",
        "seeddesk_vm_wayland_probe",
        "seeddesk_vm_shutdown_probe",
    ]
elif leaf == "mutator-lane.sh":
    step = "mutator"
    artifact_names = ["seeddesk-mutator", "seeddesk_vm_mutator_seed"]
else:
    step = "desktop"
    artifact_names = ["seeddesk-desktop", "seeddesk-session-bus-holder"]


def selected(variable):
    """Whether the environment variable names this step among its comma-separated steps."""
    return step in os.environ.get(variable, "").split(",")


state_path = log_directory / "state.json"
events_path = log_directory / "events.jsonl"
lock_path = log_directory / "events.lock"
active = False


@contextmanager
def defer_interruption():
    # The parent may interrupt as soon as it reads a start event. Deliver
    # that signal only after closing the log lock: the handler records its
    # own transition using a new open-file description of the same lock.
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM, signal.SIGINT})
    try:
        yield
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)


def transition(event, **fields):
    global active
    with defer_interruption(), lock_path.open("a+", encoding="utf-8") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        try:
            state = json.loads(state_path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            state = {"active": {}}
        target_key = os.fspath(target)
        before = int(state["active"].get(target_key, 0))
        total_before = sum(int(value) for value in state["active"].values())
        if event == "start":
            state["active"][target_key] = before + 1
            active = True
        elif active:
            state["active"][target_key] = max(0, before - 1)
            active = False
        record = {
            "event": event,
            "step": step,
            "target": target_key,
            "build_id": build_id,
            "arguments": arguments,
            "pid": os.getpid(),
            "monotonic_ns": time.monotonic_ns(),
            "same_target_active_before": before,
            "all_targets_active_before": total_before,
            "cache_marker_present": (target / ".fake-cargo-cache").is_file(),
            **fields,
        }
        with events_path.open("a", encoding="utf-8") as events:
            events.write(json.dumps(record) + "\n")
        if event == "start" and selected("RELEASE_TEST_SIGNAL_DURING_START"):
            os.kill(os.getpid(), signal.SIGTERM)
        staged_state_path = state_path.with_name(state_path.name + ".partial")
        staged_state_path.write_text(json.dumps(state), encoding="utf-8")
        staged_state_path.replace(state_path)
        fcntl.flock(lock.fileno(), fcntl.LOCK_UN)


def interrupted(signum, _frame):
    transition("signal", signal=signum)
    raise SystemExit(128 + signum)


# The same loaded-machine budget the test module gives a bounded step: the
# descendant this step forked writing its identity, or the test releasing a
# held step, is one fresh process being scheduled.
STEP_SECONDS = 60.0


def await_path(path, seconds=STEP_SECONDS):
    try:
        directory_watch.await_path(path, seconds=seconds)
    except TimeoutError:
        return False
    return True


def artifact_source(name, reported_build_id):
    record = {
        "step": step,
        "build_id": build_id,
        "reported_build_id": reported_build_id,
        # A release build never asks Cargo for every feature: that is how the
        # fault executables were built here once, and they are no release
        # build any more.
        "all_features": "--all-features" in arguments,
        "name": name,
    }
    # These stand in for compiled executables. Starting a Python interpreter
    # for each identity probe dominated the coordination tests under load.
    # Keep real executable/process boundaries with static shell responses.
    answers = {
        "--seeddesk-build-id": reported_build_id,
        "--release-test-record": json.dumps(record, sort_keys=True),
    }
    if name in ("seeddesk-desktop", "seeddesk-renderer"):
        answers["--seeddesk-manifest"] = json.dumps({"build_id": reported_build_id})
    if name == "seeddesk-app-catalog":
        answers["--seeddesk-app-catalog"] = json.dumps(
            {"build_id": reported_build_id, "applications": []}
        )
    # The test-only feature marker a compiled executable carries only when a
    # test deliberately leaks one into it (`name=feature`).
    markers = []
    leaked = os.environ.get("RELEASE_TEST_LEAKED_MARKER", "")
    if leaked.startswith(f"{name}="):
        markers = [leaked.split("=", 1)[1]]
    source = '#!/bin/sh\n'
    for feature in markers:
        source += f"# SEEDDESK-TEST-ONLY-FEATURE:{feature};\n"
    source += '[ "$#" -eq 1 ] || exit 2\ncase "$1" in\n'
    for argument, answer in answers.items():
        source += f"  {argument}) printf '%s\\n' {shlex.quote(answer)} ;;\n"
    return source + '  *) exit 2 ;;\nesac\n'



signal.signal(signal.SIGTERM, interrupted)
signal.signal(signal.SIGINT, interrupted)
transition("start")
if selected("RELEASE_TEST_STUBBORN_DESCENDANT"):
    descendant_path = log_directory / f"stubborn-{step}.pid"
    descendant = os.fork()
    if descendant == 0:
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        staged_descendant_path = descendant_path.with_suffix(".tmp")
        staged_descendant_path.write_text(str(os.getpid()), encoding="utf-8")
        os.replace(staged_descendant_path, descendant_path)
        while True:
            signal.pause()
    if not await_path(descendant_path, seconds=STEP_SECONDS):
        transition("end", status=96)
        raise SystemExit(96)
hold = os.environ.get("RELEASE_TEST_HOLD_UNTIL")
if hold and not await_path(Path(hold), seconds=STEP_SECONDS):
    transition("end", status=95)
    raise SystemExit(95)
print(f"native stdout diagnostic for {step}", flush=True)
print(f"native stderr diagnostic for {step}", file=sys.stderr, flush=True)
# Both diagnostics are in the coordinator's pipe before a test that waits for
# this file interrupts the step, so the coordinator relays them whatever ends it.
(log_directory / f"diagnosed-{step}").touch()

failures = {}
for entry in os.environ.get("RELEASE_TEST_FAILURES", "").split(","):
    if entry:
        name, status = entry.rsplit("=", 1)
        failures[name] = int(status)
failure = failures.get(step)
if selected("RELEASE_TEST_UNTIL_CANCELLED"):
    # This step runs until the coordinator cancels it: its SIGTERM handler
    # ends the program. It never waits in signal.pause(), which a signal
    # arriving just before it would leave waiting forever; the interpreter's
    # own handler writes every signal to this descriptor, so one that arrived
    # before the wait still ends it, and the handler then runs.
    wakeup, written = os.pipe()
    os.set_blocking(written, False)
    signal.set_wakeup_fd(written)
    while True:
        select.select([wakeup], [], [])
        os.read(wakeup, 64)
if failure is not None:
    transition("end", status=failure)
    raise SystemExit(failure)

release = target / "release"
release.mkdir(parents=True, exist_ok=True)
reported_build_id = "wrong-build" if selected("RELEASE_TEST_WRONG_ID") else build_id
for name in artifact_names:
    artifact = release / name
    staged_artifact = artifact.with_name(artifact.name + ".partial")
    staged_artifact.write_text(artifact_source(name, reported_build_id), encoding="utf-8")
    staged_artifact.chmod(0o755)
    staged_artifact.replace(artifact)
(target / ".fake-cargo-cache").touch()
transition("end", status=0)
'''


class ReleaseBuildChainTests(unittest.TestCase):
    def coordinator(self, build_id: str = "fixture"):
        return RELEASE_BUILDS.ChainCoordinator(self.production_target, build_id, ())

    def test_coordinator_exception_retires_workers_before_releasing_caches(self) -> None:
        coordinator = self.coordinator("head")
        # The production chain's one worker, and the coordinator reading its
        # first result.
        started = threading.Barrier(2)
        joining = threading.Event()
        retired = []
        released = []
        join_workers = coordinator._join_workers

        def joined(workers: list[threading.Thread]) -> None:
            joining.set()
            join_workers(workers)

        def worker(chain: str) -> None:
            started.wait(timeout=30)
            coordinator.stop_requested.wait(timeout=30)
            # The worker retires only once the coordinator waits for it, so a
            # coordinator that released its caches without waiting finds it
            # not retired.
            joining.wait(timeout=30)
            retired.append(chain)

        def fail_after_start(**_kwargs: object) -> None:
            started.wait(timeout=30)
            raise RuntimeError("injected coordinator failure")

        def release() -> None:
            self.assertEqual(retired, ["production"])
            released.append(True)

        with (
            patch_attrs(
                coordinator,
                _acquire_release_caches=mock.Mock(),
                _join_workers=joined,
                _run_chain=worker,
                _cleanup_snapshots=release,
                _release_release_caches=release,
            ),
            mock.patch.object(coordinator.results, "get", side_effect=fail_after_start),
        ):
            try:
                with self.assertRaisesRegex(RuntimeError, "injected coordinator failure"):
                    coordinator.run()
                self.assertEqual(released, [True, True])
            finally:
                coordinator.stop_requested.set()
                joining.set()

    def test_artifact_contract_covers_every_release_binary(self) -> None:
        discovered = set()
        for manifest in (
            ROOT / "Cargo.toml",
            ROOT / "crates/seeddesk-desktop/Cargo.toml",
            ROOT / "crates/seeddesk-renderer/Cargo.toml",
            ROOT / "crates/seeddesk-mutator/Cargo.toml",
            ROOT / "crates/seeddesk-merge-manager/Cargo.toml",
        ):
            discovered.update(manifest_binary_names(manifest))
        self.assertNotIn("root-code-replay", RELEASE_ARTIFACTS)
        self.assertEqual(set(RELEASE_ARTIFACTS), discovered)
        self.assertEqual(coordinator_artifact_names(), RELEASE_ARTIFACTS)

    def test_a_copied_snapshot_is_never_open_for_writing_in_the_coordinator(self) -> None:
        # Forked probe threads inherit all coordinator fds until exec, which causes `ETXTBSY` if
        # parallel workers copy and probe snapshots from the same process.
        # Copying in a child ensures the coordinator never holds a writable snapshot fd.
        source = write_file(
            self.base / "cargo-output-probe",
            "#!/bin/sh\nprintf '%s\\n' probe-ready\n",
        )
        source.chmod(0o751)
        snapshot = self.base / "snapshot"
        snapshot.mkdir()
        destination = snapshot / source.name
        coordinator = self.coordinator()
        writable_opens: list[str] = []
        real_open = os.open

        def recording_open(path, flags, *arguments, **keywords):
            if flags & (os.O_WRONLY | os.O_RDWR):
                writable_opens.append(os.fspath(path))
            return real_open(path, flags, *arguments, **keywords)

        with (
            # Force the copy a hard link would otherwise make unnecessary.
            mock.patch.object(coordinator, "_link_artifact", return_value=None),
            mock.patch.object(RELEASE_BUILDS.os, "open", side_effect=recording_open),
        ):
            recorded = coordinator._copy_artifact(source, destination)

        self.assertEqual(writable_opens, [])
        self.assertEqual(destination.read_bytes(), source.read_bytes())
        self.assertNotEqual(destination.stat().st_ino, source.stat().st_ino)
        self.assertEqual(destination.stat().st_mode & 0o777, 0o751)
        self.assertEqual(recorded.name, source.name)
        self.assertEqual(recorded.sha256, hashlib.sha256(source.read_bytes()).hexdigest())
        self.assertEqual(recorded.size, source.stat().st_size)
        self.assertEqual([entry.name for entry in snapshot.iterdir()], [source.name])
        self.assertEqual(
            coordinator._run_probe(destination, "--seeddesk-build-id"),
            b"probe-ready\n",
        )

    def test_a_copy_that_fails_leaves_nothing_behind_and_says_so(self) -> None:
        source = write_script(self.base / "cargo-output-probe", "#!/bin/sh\nexit 0\n")
        coordinator = self.coordinator()
        missing = self.base / "missing-snapshot-directory" / source.name
        with (
            mock.patch.object(coordinator, "_link_artifact", return_value=None),
            self.assertRaisesRegex(
                RELEASE_BUILDS.ReleaseBuildError, "could not copy a release artifact"
            ),
        ):
            coordinator._copy_artifact(source, missing)
        self.assertFalse(missing.parent.exists())

    def test_release_output_has_bounded_records_and_an_inherited_pipe_cannot_hold_completion(self):
        coordinator = self.coordinator()
        lengths = []
        coordinator._emit = lambda _chain, payload: lengths.append(len(payload))
        source = write_file(
            self.base / "inherited-pipe.py",
            "import os, signal\n"
            "payload = b'x' * (2 * 1024 * 1024)\n"
            "while payload: payload = payload[os.write(1, payload):]\n"
            "if os.fork() == 0: signal.pause()\n"
            "os._exit(0)\n",
        )
        results = []
        worker = threading.Thread(target=lambda: results.append(
            coordinator._run_command("production", "inherited pipe fixture", [sys.executable, str(source)])))
        worker.start()
        worker.join(15)
        completed = not worker.is_alive()
        if not completed:
            coordinator._cancel_active()
            worker.join(30)
        self.assertFalse(worker.is_alive(), "fixture cleanup did not finish")
        self.assertTrue(completed, "an inherited writer held a completed command open")
        self.assertEqual(results, [(0, False)])
        self.assertLessEqual(max(lengths), 65536)
        self.assertGreaterEqual(sum(lengths), 2 * 1024 * 1024)
        self.assertEqual(coordinator.active, {})

    def test_an_oversized_probe_is_stopped_before_waiting_for_its_exit(self):
        executable = write_script(
            self.base / "oversized-probe",
            "#!/usr/bin/python3\nimport os, signal\n"
            "payload = b'x' * (2 * 1024 * 1024)\n"
            "while payload: payload = payload[os.write(1, payload):]\n"
            "signal.pause()\n",
        )
        coordinator = self.coordinator()
        with self.assertRaisesRegex(RELEASE_BUILDS.ReleaseBuildError, "output is oversized"):
            coordinator._run_probe(executable, "--seeddesk-build-id")

    def setUp(self) -> None:
        self.base = temp_dir(self)
        self.root = self.base / "checkout"
        self.scripts = self.root / "scripts"
        self.logs = self.base / "logs"
        self.production_target = self.root / "target"
        # Where the checked builds publish the fault executables. No release
        # build reaches it: the tests prove the coordinator leaves it alone.
        self.fault_target = self.root / ".artifacts/fault-target"
        # Each component compiles in a Cargo target of its own below this.
        self.cache_target = self.production_target / RELEASE_BUILDS.COMPONENT_TARGET_LEAF
        self.scripts.mkdir(parents=True)
        (self.root / "src").mkdir()
        self.logs.mkdir()
        copy_gate_scripts(
            self.root, "release-builds.py",
            stand_ins=("mutator-lane.sh", "desktop-lane.sh", "cargo.sh"),
        )
        for name in ("mutator-lane.sh", "desktop-lane.sh", "cargo.sh"):
            write_script(self.scripts / name, RECORDING_BUILD)

        self.command = [
            os.fspath(self.scripts / "release-builds.py"),
            "--production-target-dir",
            os.fspath(self.production_target),
            "--production-build-id",
            BUILD_ID,
        ]
        self.environment = {
            **os.environ,
            "RELEASE_TEST_LOG": os.fspath(self.logs),
            "RELEASE_TEST_HELPERS": os.fspath(Path(__file__).resolve().parent),
        }

    def start_build(
        self, command: list[str] | None = None, **env: str,
    ) -> subprocess.Popen[str]:
        process = subprocess.Popen(
            self.command if command is None else command,
            cwd=self.root,
            env={**self.environment, **env} if env else self.environment,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        # Runs before TemporaryDirectory cleanup, including after a timeout or
        # an assertion during readiness checks. The coordinator owns stopping
        # and reaping its independent child process groups on SIGTERM.
        self.addCleanup(self.stop_build, process)
        return process

    def stop_build(
        self,
        process: subprocess.Popen[str],
        *,
        terminate_seconds: float = BUILD_CLEANUP_SECONDS,
    ) -> tuple[str, str]:
        return retire_process(
            process, timeout=terminate_seconds, kill_timeout=BUILD_CLEANUP_SECONDS,
        )

    def finish_build(
        self,
        process: subprocess.Popen[str],
        timeout: float = BUILD_COMPLETION_SECONDS,
    ) -> tuple[str, str]:
        try:
            return process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as error:
            stdout, stderr = self.stop_build(process)
            raise AssertionError(
                f"release fixture did not finish within {timeout} seconds\n"
                f"stdout:\n{stdout}\nstderr:\n{stderr}\n"
                f"recorded events: {self.events()}"
            ) from error

    def run_build(
        self, command: list[str] | None = None, **env: str,
    ) -> subprocess.CompletedProcess[str]:
        selected = self.command if command is None else command
        process = self.start_build(selected, **env)
        stdout, stderr = self.finish_build(process)
        return subprocess.CompletedProcess(selected, process.returncode, stdout, stderr)

    def test_fixture_timeout_reaps_the_coordinator_and_retains_diagnostics(self) -> None:
        process = mock.Mock(spec=subprocess.Popen)
        process.poll.return_value = None
        process.communicate.side_effect = [
            subprocess.TimeoutExpired(self.command, BUILD_COMPLETION_SECONDS),
            ("production reached root build", "the root build was waiting"),
        ]
        with self.assertRaises(AssertionError) as failure:
            self.finish_build(process)
        process.terminate.assert_called_once_with()
        process.kill.assert_not_called()
        self.assertEqual(process.communicate.call_args_list, [
            mock.call(timeout=BUILD_COMPLETION_SECONDS),
            mock.call(timeout=BUILD_CLEANUP_SECONDS),
        ])
        self.assertIn("production reached root build", str(failure.exception))
        self.assertIn("the root build was waiting", str(failure.exception))
        self.assertIn("recorded events:", str(failure.exception))

    def test_complete_sequences_can_outlast_the_old_twenty_second_limit(self) -> None:
        # Outer timeout must accommodate valid multi-step sequences on loaded hosts (e.g. three 7s
        # steps exceed 20s).
        # Waits now use BUILD_COMPLETION_SECONDS; the coordinator itself sets no per-command time
        # limit.
        process = mock.Mock(spec=subprocess.Popen)
        process.communicate.return_value = ("", "")
        process.returncode = 0
        with mock.patch.object(self, "start_build", return_value=process):
            self.assertEqual(self.run_build().returncode, 0)
        process.communicate.assert_called_once_with(timeout=BUILD_COMPLETION_SECONDS)
        self.assertGreater(BUILD_COMPLETION_SECONDS, 3 * 7)

    def test_timeout_cleanup_reaps_the_coordinator_and_its_active_chain(self) -> None:
        originals = self.write_existing_outputs()
        process = self.start_build(
            RELEASE_TEST_UNTIL_CANCELLED="mutator",
            RELEASE_TEST_STUBBORN_DESCENDANT="mutator",
        )
        descendant_path = self.logs / "stubborn-mutator.pid"
        self.await_events(
            lambda events: self.starts(events) == 1 and descendant_path.is_file()
            and (self.logs / "diagnosed-mutator").is_file(),
            "the fixture chain starting and reporting before the timeout check",
            seconds=BUILD_COMPLETION_SECONDS,
        )
        descendant = int(descendant_path.read_text(encoding="utf-8"))
        with self.assertRaisesRegex(AssertionError, "fixture did not finish") as failure:
            self.finish_build(process, timeout=0.01)
        self.assertIn("native stdout diagnostic for mutator", str(failure.exception))
        self.assertEqual(process.returncode, 128 + signal.SIGTERM)
        self.assert_processes_reaped()
        # A surrounding resource supervisor may be the kernel subreaper, making adoption and waitpid
        # separate from coordinator exit.
        # Await actual retirement before checking publication rather than guessing scheduling delay.
        self.assertTrue(await_exit(descendant, seconds=BUILD_COMPLETION_SECONDS))
        self.assertEqual(self.started_steps(), ["mutator"])
        self.assertTrue(self.root.is_dir())
        self.assert_outputs_unchanged(originals)

    def wait_for_build_start(self) -> None:
        self.await_events(
            lambda events: self.starts(events) > 0,
            "the first coordinator entering its component caches",
        )

    def await_events(self, accepts, what: str, seconds: float = BOUNDED_STEP_SECONDS) -> list:
        """The recorded events once `accepts` takes them, looked at again
        whenever a fixture writes to the log directory; a test failure that
        names `what` if that has not happened within `seconds`."""

        def accepted():
            events = self.events()
            return (events,) if accepts(events) else None

        try:
            (events,) = wait_until(accepted, seconds=seconds, what=what, watching=(self.logs,))
        except TimeoutError as error:
            self.fail(str(error))
        return events

    @staticmethod
    def starts(events: list) -> int:
        return len([event for event in events if event["event"] == "start"])

    def start_events(self, since: int = 0) -> list[dict[str, object]]:
        return [event for event in self.events()[since:] if event["event"] == "start"]

    def started_steps(self) -> list[str]:
        return [str(event["step"]) for event in self.start_events()]

    def wait_for_contention(self, process: subprocess.Popen[str]) -> str:
        assert process.stdout is not None
        ready, _, _ = select.select([process.stdout], [], [], BOUNDED_STEP_SECONDS)
        self.assertTrue(ready, "the coordinator did not report lock contention")
        line = process.stdout.readline()
        self.assertIn("Waiting for", line)
        self.assertIsNone(process.poll())
        return line

    def events(self) -> list[dict[str, object]]:
        return read_jsonl(self.logs / "events.jsonl", missing_ok=True)

    @staticmethod
    def build_id_of(path: Path) -> str:
        return subprocess.check_output([path, "--seeddesk-build-id"], text=True).strip()

    def artifact_record(self, path: Path) -> dict[str, object]:
        result = subprocess.run(
            [path, "--release-test-record"],
            text=True,
            capture_output=True,
            timeout=BOUNDED_STEP_SECONDS,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def assert_processes_reaped(self) -> None:
        for pid in {int(event["pid"]) for event in self.events()}:
            with self.subTest(pid=pid):
                self.assertFalse(Path(f"/proc/{pid}").exists(), f"process {pid} survived")

    def cache(self, step: str) -> Path:
        return self.cache_target / step

    @staticmethod
    def step_of(name: str) -> str:
        """The component that builds an executable; the catalog is the root's."""
        return next((step for step, names in RELEASE_BUILDS.COMPONENT_ARTIFACTS.items() if name in names), "root")

    def write_existing_outputs(self) -> dict[Path, bytes]:
        originals: dict[Path, bytes] = {}
        for target, label in (
            (self.production_target, "old-production"),
            (self.fault_target, "old-fault"),
        ):
            for name in RELEASE_ARTIFACTS:
                contents = f"#!/bin/sh\n# {label}:{name}\nexit 0\n".encode()
                path = write_file(target / "release" / name, contents, executable=True)
                originals[path] = contents
        return originals

    def assert_outputs_unchanged(
        self, originals: dict[Path, bytes], *, below: Path | None = None
    ) -> None:
        for path, contents in originals.items():
            if below is not None and not path.is_relative_to(below):
                continue
            with self.subTest(path=path):
                self.assertEqual(path.read_bytes(), contents)

    def assert_no_snapshot_left(self) -> None:
        self.assertEqual(list(self.production_target.glob(".seeddesk-production-release-*")), [])

    def test_one_chain_builds_each_component_in_order_in_a_target_of_its_own(self) -> None:
        result = self.run_build()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        events = self.events()
        starts = [event for event in events if event["event"] == "start"]
        ends = [event for event in events if event["event"] == "end"]
        self.assertEqual([event["step"] for event in starts], list(STEPS))
        self.assertEqual([event["step"] for event in ends], list(STEPS))
        self.assertEqual(
            [event["target"] for event in starts],
            [os.fspath(self.cache(step)) for step in STEPS],
        )
        self.assertFalse(any(bool(event["cache_marker_present"]) for event in starts))
        self.assertTrue(
            all(int(event["all_targets_active_before"]) == 0 for event in starts),
            "two release commands ran at once",
        )
        previous_end = 0
        for started, finished in zip(starts, ends, strict=True):
            self.assertGreaterEqual(int(started["monotonic_ns"]), previous_end)
            self.assertGreater(int(finished["monotonic_ns"]), int(started["monotonic_ns"]))
            previous_end = int(finished["monotonic_ns"])
        for step in STEPS:
            self.assertTrue(self.cache(step).joinpath(".fake-cargo-cache").is_file())

        # Every lock the build took — each component target's while it
        # compiled, the release directory's while it published — names its
        # purpose.
        for locked in (self.production_target, *(self.cache(step) for step in STEPS)):
            with self.subTest(lock=locked):
                lock_record = read_json(locked / ".seeddesk-release-build.lock")
                self.assertEqual(lock_record["purpose"], "acceptance_build_lane")
        self.assertIn("[production] native stdout diagnostic for mutator", result.stdout)
        self.assertIn("[production] native stderr diagnostic for root", result.stdout)
        self.assertFalse(self.fault_target.exists())
        self.assert_no_snapshot_left()
        self.assert_processes_reaped()

    def test_artifacts_retain_exact_ids_names_locations_and_bytes(self) -> None:
        # What the build does not make stays where it is: the X server and the
        # apps' payloads beside the release executables, and every fault twin
        # the checked builds published (`scripts/runtime_components.py fault`).
        originals = self.write_existing_outputs()
        other = write_script(self.production_target / "release/other-executable", "other\n")

        result = self.run_build()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for name in RELEASE_ARTIFACTS:
            with self.subTest(artifact=name):
                artifact = self.production_target / "release" / name
                self.assertTrue(artifact.is_file())
                record = self.artifact_record(artifact)
                self.assertEqual(record["name"], name)
                self.assertEqual(record["step"], self.step_of(name))
                self.assertEqual(record["build_id"], BUILD_ID)
                self.assertEqual(record["reported_build_id"], BUILD_ID)
                self.assertFalse(record["all_features"])
                self.assertEqual(self.build_id_of(artifact), BUILD_ID)
                # The snapshot links what its build left; it never writes the
                # same bytes a second time.
                self.assertEqual(
                    artifact.stat().st_ino,
                    (self.cache(self.step_of(name)) / "release" / name).stat().st_ino,
                )

        self.assertEqual(other.read_text(encoding="utf-8"), "other\n")
        self.assert_no_snapshot_left()
        self.assert_outputs_unchanged(originals, below=self.fault_target)
        self.assertFalse((self.fault_target / ".seeddesk-release-cargo-targets").exists())
        self.assertEqual(
            sorted(path.relative_to(self.fault_target).as_posix()
                   for path in self.fault_target.rglob("*")),
            sorted(["release", *(f"release/{name}" for name in RELEASE_ARTIFACTS)]),
        )

        events = self.events()
        self.assertEqual(self.starts(events), len(STEPS))
        for event in events:
            target = os.fspath(self.cache(str(event["step"])))
            self.assertEqual(event["target"], target)
            arguments = list(event["arguments"])
            if event["step"] in {"mutator", "desktop"}:
                # No variant to name: a lane builds the production release.
                self.assertEqual(
                    arguments, ["--build-only", "--observe-build-inputs", "--target-dir", target, "--build-id", BUILD_ID]
                )
            else:
                package = {
                    "root": "seeddesk",
                    "renderer": "seeddesk-renderer",
                    "merge-manager": "seeddesk-merge-manager",
                }[event["step"]]
                self.assertEqual(
                    arguments,
                    ["--target-dir", target, "--build-id", BUILD_ID, "build", "-p", package,
                     "--release", "--locked", "--message-format=json-render-diagnostics", "--bins"],
                )

    def test_a_second_build_reuses_its_already_warm_component_caches(self) -> None:
        first = self.run_build()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        first_event_count = len(self.events())

        second = self.run_build()
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        second_starts = self.start_events(first_event_count)
        self.assertEqual([event["step"] for event in second_starts], list(STEPS))
        self.assertTrue(all(bool(event["cache_marker_present"]) for event in second_starts))

    def test_a_dirty_identity_is_kept_exactly(self) -> None:
        self.command[self.command.index("--production-build-id") + 1] = f"{BUILD_ID}-dirty"
        result = self.run_build()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(
            {str(event["build_id"]) for event in self.events()}, {f"{BUILD_ID}-dirty"}
        )
        for name in RELEASE_ARTIFACTS:
            with self.subTest(artifact=name):
                self.assertEqual(
                    self.build_id_of(self.production_target / "release" / name),
                    f"{BUILD_ID}-dirty",
                )

    def test_release_enospc_is_a_host_condition_and_reaps_the_chain(self):
        originals = self.write_existing_outputs()
        write_script(
            self.scripts / "cargo.sh",
            "#!/bin/sh\necho 'compiler scratch: No space left on device' >&2\nexit 2\n",
        )
        result = self.run_build()
        self.assertEqual(result.returncode, 78, result.stdout + result.stderr)
        self.assertIn("SeedDesk host unusable", result.stderr)
        self.assertIn("No space left on device", result.stdout + result.stderr)
        self.assert_outputs_unchanged(originals)
        self.assert_processes_reaped()

    def test_release_publication_enospc_is_a_host_condition(self):
        coordinator = self.coordinator("head")
        with (
            patch_attrs(
                coordinator,
                _publish_snapshots=mock.Mock(
                    side_effect=OSError(errno.ENOSPC, "No space left on device")
                ),
                _emit=mock.Mock(),
            ),
            capture_streams(),
        ):
            self.assertEqual(coordinator._publish_completed_snapshots(), 78)

    def test_a_failed_step_stops_the_chain_and_publishes_nothing(self) -> None:
        originals = self.write_existing_outputs()
        result = self.run_build(RELEASE_TEST_FAILURES="mutator=23")
        self.assertEqual(result.returncode, 23, result.stdout + result.stderr)
        self.assertIn("nothing was published", result.stdout)
        self.assertEqual(self.started_steps(), ["mutator"])
        self.assert_outputs_unchanged(originals)
        self.assert_no_snapshot_left()
        self.assert_processes_reaped()

    def test_a_failure_after_earlier_components_finished_publishes_none_of_them(self) -> None:
        originals = self.write_existing_outputs()
        result = self.run_build(RELEASE_TEST_FAILURES=f"{STEPS[-1]}=29")
        self.assertEqual(result.returncode, 29, result.stdout + result.stderr)
        self.assertIn("nothing was published", result.stdout)
        self.assertEqual(self.started_steps(), list(STEPS))
        for step in STEPS[:-1]:
            for name in RELEASE_BUILDS.COMPONENT_ARTIFACTS[step]:
                with self.subTest(artifact=name):
                    self.assertTrue((self.cache(step) / "release" / name).is_file())
        self.assert_outputs_unchanged(originals)
        self.assert_no_snapshot_left()
        self.assert_processes_reaped()

    def test_a_failed_steps_stubborn_descendant_is_killed_and_reaped(self) -> None:
        # The failed command leaves a descendant that ignores SIGTERM behind;
        # the coordinator kills the command's whole process group before it
        # answers.
        originals = self.write_existing_outputs()
        result = self.run_build(
            RELEASE_TEST_FAILURES="mutator=41",
            RELEASE_TEST_STUBBORN_DESCENDANT="mutator",
        )
        self.assertEqual(result.returncode, 41, result.stdout + result.stderr)
        descendant_path = self.logs / "stubborn-mutator.pid"
        self.assertTrue(descendant_path.is_file())
        descendant = int(descendant_path.read_text(encoding="utf-8"))
        self.assertTrue(
            await_exit(descendant, seconds=BUILD_COMPLETION_SECONDS),
            f"stubborn descendant {descendant} survived cancellation",
        )
        self.assertEqual(self.started_steps(), ["mutator"])
        self.assert_outputs_unchanged(originals)
        self.assert_processes_reaped()

    def test_a_wrong_embedded_identity_is_rejected_before_publication(self) -> None:
        originals = self.write_existing_outputs()
        result = self.run_build(RELEASE_TEST_WRONG_ID="desktop")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(
            "production release artifact seeddesk-desktop reported build identity "
            f"'wrong-build', expected '{BUILD_ID}'",
            result.stdout,
        )
        self.assertIn("nothing was published", result.stdout)
        self.assert_outputs_unchanged(originals)
        self.assert_no_snapshot_left()

    def test_a_production_executable_carrying_a_test_only_feature_is_refused(self) -> None:
        originals = self.write_existing_outputs()
        result = self.run_build(
            RELEASE_TEST_LEAKED_MARKER="seeddesk-desktop=seeddesk/harness-clock"
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(
            "production release artifact seeddesk-desktop carries the test-only feature "
            "seeddesk/harness-clock",
            result.stdout,
        )
        self.assertIn("nothing was published", result.stdout)
        self.assert_outputs_unchanged(originals)
        self.assert_no_snapshot_left()

    def test_a_publication_failure_publishes_nothing_and_leaves_no_snapshot(self) -> None:
        originals = self.write_existing_outputs()
        production_release = self.production_target / "release"
        shutil.rmtree(production_release)
        write_file(production_release, "obstruction\n")

        result = self.run_build()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("Could not publish the validated release executables", result.stdout)
        self.assertIn("must be a real directory", result.stdout)
        self.assertEqual(production_release.read_text(encoding="utf-8"), "obstruction\n")
        # Every component built and its snapshot was validated: only
        # publication refused, and the snapshot went with it.
        self.assertEqual(self.started_steps(), list(STEPS))
        self.assert_no_snapshot_left()
        self.assert_outputs_unchanged(originals, below=self.fault_target)
        self.assert_processes_reaped()

    def test_interruption_kills_a_stubborn_descendant_and_publishes_nothing(self) -> None:
        originals = self.write_existing_outputs()
        process = self.start_build(
            RELEASE_TEST_UNTIL_CANCELLED="mutator",
            RELEASE_TEST_STUBBORN_DESCENDANT="mutator",
        )
        descendant_path = self.logs / "stubborn-mutator.pid"
        try:
            await_path(descendant_path, seconds=BOUNDED_STEP_SECONDS)
        except TimeoutError:
            stdout, stderr = self.stop_build(process)
            self.fail(f"the stubborn descendant did not start before interruption\n{stdout}\n{stderr}")
        process.send_signal(signal.SIGTERM)
        stdout, stderr = self.finish_build(process, timeout=BUILD_CLEANUP_SECONDS)
        self.assertEqual(process.returncode, 128 + signal.SIGTERM, stdout + stderr)
        descendant = int(descendant_path.read_text(encoding="utf-8"))
        self.assertTrue(
            await_exit(descendant, seconds=BUILD_COMPLETION_SECONDS),
            f"stubborn descendant {descendant} survived cancellation",
        )
        self.assertEqual(self.started_steps(), ["mutator"])
        self.assert_outputs_unchanged(originals)
        self.assert_processes_reaped()

    def test_interruption_terminates_and_reaps_the_active_chain(self) -> None:
        originals = self.write_existing_outputs()
        process = self.start_build(RELEASE_TEST_UNTIL_CANCELLED="desktop")
        try:
            wait_until(lambda: self.started_steps() == ["mutator", "desktop"], seconds=BOUNDED_STEP_SECONDS,
                       what="the release chain reaching its desktop step", watching=(self.logs,))
        except TimeoutError:
            stdout, stderr = self.stop_build(process)
            self.fail(f"the release chain did not reach its desktop step before interruption\n{stdout}\n{stderr}")
        process.send_signal(signal.SIGTERM)
        stdout, stderr = self.finish_build(process, timeout=BUILD_CLEANUP_SECONDS)
        self.assertEqual(process.returncode, 128 + signal.SIGTERM, stdout + stderr)
        signalled = {
            event["step"]
            for event in self.events()
            if event["event"] == "signal"
        }
        self.assertEqual(signalled, {"desktop"})
        self.assertEqual(self.started_steps(), ["mutator", "desktop"])
        self.assertTrue((self.cache("mutator") / "release/seeddesk-mutator").is_file())
        self.assert_outputs_unchanged(originals)
        self.assert_no_snapshot_left()
        self.assert_processes_reaped()

    def test_interruption_during_start_publication_does_not_reenter_the_log_lock(self) -> None:
        originals = self.write_existing_outputs()
        result = self.run_build(RELEASE_TEST_SIGNAL_DURING_START="mutator")
        self.assertEqual(result.returncode, 128 + signal.SIGTERM, result.stdout + result.stderr)
        self.assertTrue(any(
            event["step"] == "mutator" and event["event"] == "signal"
            for event in self.events()
        ), "the interrupted fixture must publish its signal after releasing the log lock")
        self.assert_outputs_unchanged(originals)
        self.assert_processes_reaped()

    def test_two_coordinators_hold_one_lock_across_complete_sequences(self) -> None:
        release = self.logs / "release-first"
        first = self.start_build(RELEASE_TEST_HOLD_UNTIL=os.fspath(release))
        try:
            self.wait_for_build_start()
            second = self.start_build()
            waiting = self.wait_for_contention(second)
            self.assertIn("Waiting for another release build", waiting)
        finally:
            release.touch()
        for process in (first, second):
            stdout, stderr = self.finish_build(process)
            self.assertEqual(process.returncode, 0, stdout + stderr)
        starts = self.start_events()
        self.assertEqual([event["step"] for event in starts], [*STEPS, *STEPS])
        self.assertTrue(
            all(int(event["all_targets_active_before"]) == 0 for event in starts)
        )
        self.assert_processes_reaped()

    def test_distinct_production_targets_never_wait_for_each_other(self) -> None:
        # No fault variant compiles in a cache two checkouts share any more,
        # so builds into distinct production targets share nothing: the
        # second finishes while the first is still held.
        held = self.logs / "release-first"
        other_target = self.root / "other-production-target"
        second_command = list(self.command)
        second_command[second_command.index("--production-target-dir") + 1] = os.fspath(other_target)
        first = self.start_build(RELEASE_TEST_HOLD_UNTIL=os.fspath(held))
        try:
            self.wait_for_build_start()
            second = self.start_build(second_command)
            stdout, stderr = self.finish_build(second)
            self.assertEqual(second.returncode, 0, stdout + stderr)
            self.assertNotIn("Waiting for", stdout)
            self.assertIsNone(first.poll(), "the first build was still compiling")
        finally:
            held.touch()
        stdout, stderr = self.finish_build(first)
        self.assertEqual(first.returncode, 0, stdout + stderr)
        self.assertEqual(
            {event["target"] for event in self.start_events()},
            {os.fspath(target / RELEASE_BUILDS.COMPONENT_TARGET_LEAF / step)
             for target in (self.production_target, other_target) for step in STEPS},
        )
        for target in (self.production_target, other_target):
            for name in RELEASE_ARTIFACTS:
                with self.subTest(target=target, artifact=name):
                    record = self.artifact_record(target / "release" / name)
                    self.assertEqual((record["step"], record["build_id"]), (self.step_of(name), BUILD_ID))
        self.assert_processes_reaped()

    def test_coordinator_deadline_reaps_both_coordinators_and_the_active_worker(self) -> None:
        coordinators: list[subprocess.Popen[str]] = []
        workers: list[int] = []

        class ExpiringFixture(ReleaseBuildChainTests):
            def runTest(self) -> None:
                first = self.start_build(RELEASE_TEST_UNTIL_CANCELLED="mutator")
                coordinators.append(first)
                try:
                    wait_until(lambda: self.starts(self.events()) == 1, seconds=10,
                               what="the fake release worker starting", watching=(self.logs,))
                except TimeoutError:
                    self.fail("the fake release worker did not start")
                workers.extend(int(e["pid"]) for e in self.start_events())
                coordinators.append(self.start_build(RELEASE_TEST_UNTIL_CANCELLED="mutator"))
                # Exercise unittest's actual failure cleanup, including the
                # coordinator waiting for the first one's cache lock. This
                # short injected deadline adds no long sleep to the gate.
                first.communicate(timeout=0.01)

        result = unittest.TestResult()
        ExpiringFixture("runTest").run(result)
        self.assertEqual(result.failures, [])
        self.assertEqual(len(result.errors), 1, result.errors)
        self.assertIn("TimeoutExpired", result.errors[0][1])
        self.assertEqual(len(coordinators), 2)
        for process in coordinators:
            self.assertIsNotNone(process.returncode)
            self.assertFalse(Path(f"/proc/{process.pid}").exists())
            self.assertTrue(process.stdout.closed)
            self.assertTrue(process.stderr.closed)
        self.assertEqual(len(workers), 1)
        for pid in workers:
            self.assertFalse(Path(f"/proc/{pid}").exists(), f"worker {pid} survived")

    def test_coordinator_cleanup_kills_and_reaps_after_its_grace_expires(self) -> None:
        process = self.start_build([
            sys.executable,
            "-c",
            "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
            "print('ready', flush=True); signal.pause()",
        ])
        ready, _, _ = select.select([process.stdout], [], [], 30)
        self.assertTrue(ready, "the signal-resistant fixture did not start")
        self.assertEqual(process.stdout.readline(), "ready\n")
        self.stop_build(process, terminate_seconds=0.01)
        self.assertEqual(process.returncode, -signal.SIGKILL)
        self.assertFalse(Path(f"/proc/{process.pid}").exists())
        self.assertTrue(process.stdout.closed)
        self.assertTrue(process.stderr.closed)

    def test_the_command_names_one_absolute_production_target_and_no_fault_variant(self) -> None:
        relative = list(self.command)
        relative[relative.index("--production-target-dir") + 1] = "target"
        for command, message in (
            (relative, "the production target directory must be absolute"),
            # A caller still naming the fault variant is refused, never
            # silently built without it.
            ([*self.command, "--fault-target-dir", os.fspath(self.fault_target)],
             "unrecognized arguments: --fault-target-dir"),
            ([*self.command, "--fault-build-id", f"{BUILD_ID}-fault"],
             "unrecognized arguments: --fault-build-id"),
        ):
            with self.subTest(arguments=command[1:]):
                result = self.run_build(command)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn(message, result.stderr)
        self.assertEqual(self.events(), [])
        self.assertFalse(self.fault_target.exists())

    def test_required_dependency_attempt_cannot_be_dropped_at_the_coordinator(self) -> None:
        result = self.run_build(
            SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="1"
        )
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("dependency-security attempt is unavailable", result.stderr)
        self.assertEqual(self.events(), [])

    def test_a_component_builds_and_publishes_only_its_own_executables(self) -> None:
        # What another component's own job published stays where it is: the
        # release directory is shared, so a component never replaces it whole.
        other = write_script(
            self.production_target / "release/seeddesk-mutator", "#!/bin/sh\nexit 0\n"
        )
        result = self.run_build([*self.command, "--component", "root"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        starts = self.start_events()
        self.assertEqual([event["step"] for event in starts], ["root"])
        root = RELEASE_BUILDS.COMPONENT_ARTIFACTS["root"]
        for event in starts:
            arguments = list(event["arguments"])
            self.assertNotIn("--bins", arguments, "the catalog is the composition's, not this component's")
            self.assertNotIn("--all-features", arguments)
            self.assertEqual([arguments[index + 1] for index, word in enumerate(arguments) if word == "--bin"],
                             list(root))
        for name in root:
            with self.subTest(artifact=name):
                record = self.artifact_record(self.production_target / "release" / name)
                self.assertEqual((record["step"], record["build_id"]), ("root", BUILD_ID))
        self.assertEqual(other.read_text(encoding="utf-8"), "#!/bin/sh\nexit 0\n")
        self.assertFalse((self.production_target / "release/seeddesk-app-catalog").exists())
        self.assertFalse(self.fault_target.exists())
        self.assert_processes_reaped()

    def test_the_merge_manager_builds_its_own_package_alone(self) -> None:
        # Selected on its own, so the root library it links keeps `native`
        # off, exactly as the daemon ships: a selection beside the root
        # package would unify the root's default features into it.
        result = self.run_build([*self.command, "--component", "merge-manager"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        starts = self.start_events()
        self.assertEqual([event["step"] for event in starts], ["merge-manager"])
        arguments = list(starts[0]["arguments"])
        self.assertEqual([arguments[index + 1] for index, word in enumerate(arguments) if word == "-p"],
                         ["seeddesk-merge-manager"])
        self.assertEqual([arguments[index + 1] for index, word in enumerate(arguments) if word == "--bin"],
                         ["seeddesk-merge-manager"])
        self.assertNotIn("--all-features", arguments)
        self.assertEqual(starts[0]["target"], os.fspath(self.cache("merge-manager")))
        record = self.artifact_record(self.production_target / "release/seeddesk-merge-manager")
        self.assertEqual((record["step"], record["build_id"]), ("merge-manager", BUILD_ID))
        self.assertEqual(sorted(path.name for path in (self.production_target / "release").iterdir()
                                if not path.name.startswith(".")), ["seeddesk-merge-manager"])
        self.assert_processes_reaped()

    def test_components_compile_in_targets_of_their_own_and_build_side_by_side(self) -> None:
        # The root build holds until the desktop build has finished: had the
        # desktop build waited for the root build's caches, it never would.
        held = self.logs / "release-root"
        root = self.start_build(
            [*self.command, "--component", "root"],
            RELEASE_TEST_HOLD_UNTIL=os.fspath(held),
        )
        try:
            self.wait_for_build_start()
            desktop = self.start_build([*self.command, "--component", "desktop"])
            stdout, stderr = self.finish_build(desktop)
            self.assertEqual(desktop.returncode, 0, stdout + stderr)
            self.assertNotIn("Waiting for", stdout)
            self.assertIsNone(root.poll(), "the root build was still compiling")
        finally:
            held.touch()
        stdout, stderr = self.finish_build(root)
        self.assertEqual(root.returncode, 0, stdout + stderr)
        self.assertEqual(
            {(event["step"], event["target"]) for event in self.start_events()},
            {(component, os.fspath(self.cache(component))) for component in ("root", "desktop")})
        for component in ("root", "desktop"):
            for name in RELEASE_BUILDS.COMPONENT_ARTIFACTS[component]:
                with self.subTest(component=component, artifact=name):
                    record = self.artifact_record(self.production_target / "release" / name)
                    self.assertEqual((record["step"], record["build_id"]), (component, BUILD_ID))
        self.assert_processes_reaped()

    def test_two_builds_of_one_component_still_take_turns(self) -> None:
        held = self.logs / "release-first"
        first = self.start_build(
            [*self.command, "--component", "mutator"],
            RELEASE_TEST_HOLD_UNTIL=os.fspath(held),
        )
        try:
            self.wait_for_build_start()
            second = self.start_build([*self.command, "--component", "mutator"])
            self.assertIn("Waiting for another release build", self.wait_for_contention(second))
        finally:
            held.touch()
        for process in (first, second):
            stdout, stderr = self.finish_build(process)
            self.assertEqual(process.returncode, 0, stdout + stderr)
        self.assert_processes_reaped()

    def test_a_component_build_takes_the_checkouts_own_identity(self) -> None:
        # The build outputs and bytecode are ignored, as the repository's are.
        write_file(self.root / ".gitignore", "/target/\n/.artifacts/\n__pycache__/\n")
        head = init_git_repo(self.root, user_name="Release Builds", commit_message="fixture")
        command = [os.fspath(self.scripts / "release-builds.py"),
                   "--production-target-dir", os.fspath(self.production_target), "--component", "desktop"]
        result = self.run_build(command)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual({event["build_id"] for event in self.events()}, {head})
        desktop = self.production_target / "release/seeddesk-desktop"
        self.assertEqual(self.build_id_of(desktop), head)

        clean_events = len(self.events())
        write_file(self.root / "uncommitted", "change\n")
        result = self.run_build(command)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual({event["build_id"] for event in self.events()[clean_events:]}, {f"{head}-dirty"})
        self.assertEqual(self.build_id_of(desktop), f"{head}-dirty")

        result = self.run_build(command[:-2])
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("a complete release build names its build identity", result.stderr)


class TestOnlyFeatureMarkerTests(unittest.TestCase):
    """The scan that keeps test-only Cargo features out of production
    executables, on bytes rather than on the Cargo invocation, and the markers
    every fault executable must carry for that scan to be able to see them."""

    def setUp(self) -> None:
        self.directory = temp_dir(self)

    def executable(self, name: str, contents: bytes) -> Path:
        return write_file(self.directory / name, contents, executable=True)

    @staticmethod
    def marker(feature: str) -> bytes:
        return runtime_components.TEST_ONLY_MARKER + feature.encode() + b";"

    def assert_production_refuses(self, name: str, detail: str) -> None:
        with self.assertRaisesRegex(
            RELEASE_BUILDS.ReleaseBuildError,
            re.escape(f"production release artifact {name} carries the test-only feature {detail}"),
        ):
            RELEASE_BUILDS.check_test_only_features(self.directory, (name,))

    def test_a_clean_executable_carries_no_test_only_feature(self) -> None:
        path = self.executable("seeddesk", b"\x7fELF" + b"SEEDDESK-TEST" + bytes(4096))
        self.assertEqual(RELEASE_BUILDS.test_only_features(path), frozenset())
        RELEASE_BUILDS.check_test_only_features(self.directory, ("seeddesk",))

    def test_the_root_switched_test_clock_is_no_test_only_feature(self) -> None:
        # clock::held is compiled into every build (no cfg) and takes nothing from the feature-gated
        # harness clock; py-release-builds proves production binaries carrying it pass the marker
        # check.
        clock = (ROOT / "crates/seeddesk-core/src/clock.rs").read_text().splitlines()
        declaration = clock.index("pub mod held;")
        self.assertFalse(clock[declaration - 1].lstrip().startswith("#["), clock[declaration - 1])
        held = (ROOT / "crates/seeddesk-core/src/clock/held.rs").read_text()
        self.assertNotRegex(held, r"harness::|HARNESS_CLOCK|harness-clock")
        for features in runtime_components.FAULT_TEST_ONLY_FEATURES.values():
            self.assertFalse(any("held" in feature or "test-clock" in feature for feature in features))

    def test_every_marker_is_found_wherever_the_read_blocks_cut_it(self) -> None:
        block = runtime_components.READ_BLOCK_BYTES
        marker = self.marker("seeddesk/harness-clock")
        for offset in (0, block - 5, block - len(marker), block - 1, 2 * block - 30):
            with self.subTest(offset=offset):
                # Room after the last offset for both markers, apart.
                contents = bytearray(2 * block + 256)
                contents[offset:offset + len(marker)] = marker
                end = len(contents) - len(marker)
                contents[end:] = self.marker("seeddesk/fault-injection")
                path = self.executable("seeddesk", bytes(contents))
                self.assertEqual(
                    RELEASE_BUILDS.test_only_features(path),
                    {"seeddesk/harness-clock", "seeddesk/fault-injection"},
                )

    def test_a_marker_whose_name_cannot_be_read_still_counts(self) -> None:
        path = self.executable(
            "seeddesk", bytes(64) + runtime_components.TEST_ONLY_MARKER + b"\xff\x00" + bytes(256)
        )
        self.assertEqual(RELEASE_BUILDS.test_only_features(path), {"unreadable"})
        self.assert_production_refuses("seeddesk", "unreadable")

    def test_production_refuses_every_marker_a_fault_executable_must_carry(self) -> None:
        # One scanner reads both: a fault executable lacking a marker it is
        # built with means the production check could not see that feature
        # either.
        self.assertIs(RELEASE_BUILDS.test_only_features, runtime_components.test_only_features)
        for name, features in runtime_components.FAULT_TEST_ONLY_FEATURES.items():
            with self.subTest(name=name):
                path = self.executable(name, b"\x7fELF" + b"".join(map(self.marker, features)))
                runtime_components.require_fault_features(path, name)
                self.assert_production_refuses(name, f"{', '.join(sorted(features))};")
                for feature in features:
                    self.executable(name, b"\x7fELF" + self.marker(feature))
                    self.assert_production_refuses(name, f"{feature};")
                path = self.executable(name, b"\x7fELF" + b"".join(map(self.marker, features[1:])))
                with self.assertRaisesRegex(
                    runtime_components.ComponentError,
                    re.escape(f"fault executable {name} lacks the marker of the test-only feature "
                              f"{features[0]} it is built with"),
                ):
                    runtime_components.require_fault_features(path, name)
        # CATALOG_OUTPUT's fault twin is the production catalog with the fault identity stamped in,
        # so it requires no markers, though any marker leaked into the production catalog is still
        # refused.
        catalog = runtime_components.CATALOG_OUTPUT
        path = self.executable(catalog, b"\x7fELF" + bytes(64))
        runtime_components.require_fault_features(path, catalog)
        RELEASE_BUILDS.check_test_only_features(self.directory, (catalog,))
        self.executable(catalog, b"\x7fELF" + self.marker("seeddesk/lock-contention"))
        self.assert_production_refuses(catalog, "seeddesk/lock-contention;")

    def test_every_release_executable_and_every_declared_marker_is_expected(self) -> None:
        fault_executables = {
            name for build in runtime_components.FAULT_EXECUTABLES.values() for name in build.names
        }
        self.assertEqual(set(runtime_components.FAULT_TEST_ONLY_FEATURES), fault_executables)
        self.assertEqual(
            set(runtime_components.FAULT_TEST_ONLY_FEATURES),
            set(RELEASE_BUILDS.RELEASE_ARTIFACTS) - {runtime_components.CATALOG_OUTPUT,
                                                      *runtime_components.PRODUCTION_FAULT_COPIES},
        )
        declared = set()
        pattern = re.compile(
            r'#\[cfg\(feature = "([a-z-]+)"\)\]\s*'
            r'(?:\$crate::|seeddesk_core::)?test_only_feature_marker!\("([a-z/-]+)"\);'
        )
        manifests = {
            "seeddesk-core": ROOT / "crates/seeddesk-core/Cargo.toml",
            "seeddesk-desktop": ROOT / "crates/seeddesk-desktop/Cargo.toml",
            "seeddesk-mutator": ROOT / "crates/seeddesk-mutator/Cargo.toml",
        }
        family = read_json(ROOT / "crates/seeddesk-desktop/family.json")
        manifests.update({name: ROOT / "crates" / name / "Cargo.toml"
                          for name in family["packages"]})
        manifests.update({name: ROOT / "crates" / name / "Cargo.toml"
                          for name in rust_formatting.MUTATOR_PACKAGES})
        for source in (ROOT / "src", *(path.parent / "src" for path in manifests.values())):
            for path in source.rglob("*.rs"):
                for feature, name in pattern.findall(path.read_text(encoding="utf-8")):
                    crate, _, marked = name.partition("/")
                    with self.subTest(path=path.relative_to(ROOT), name=name):
                        self.assertEqual(marked, feature, "a marker names the feature it is gated on")
                        features = tomllib.loads(
                            manifests[crate].read_text(encoding="utf-8")
                        )["features"]
                        self.assertIn(feature, features)
                    if feature != "test-support":
                        declared.add(name)
        expected = {
            feature
            for features in runtime_components.FAULT_TEST_ONLY_FEATURES.values()
            for feature in features
        }
        self.assertEqual(declared, expected)

    def test_a_root_executable_that_links_nothing_of_the_library_declares_its_markers(
        self,
    ) -> None:
        # Markers are statics in seeddesk_core (re-exported by seeddesk); binaries referencing
        # neither link no objects from them and omit the marker unless declared directly (as
        # happened to the app catalog).
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        root_markers = runtime_components.ROOT_TEST_ONLY_FEATURES
        sources = {binary["name"]: ROOT / binary["path"] for binary in manifest.get("bin", [])}
        for path in sorted((ROOT / "src/bin").glob("*.rs")):
            sources.setdefault(path.stem, path)
        checked = 0
        for name, path in sorted(sources.items()):
            if runtime_components.FAULT_TEST_ONLY_FEATURES.get(name) != root_markers:
                continue
            source = path.read_text(encoding="utf-8")
            # A comment naming a library item links nothing.
            code = re.sub(r"//[^\n]*", "", source)
            uses_the_library = re.search(
                r"\b(?:seeddesk|seeddesk_core)::(?!test_only_feature_marker!)", code
            )
            with self.subTest(binary=name):
                checked += 1
                if uses_the_library:
                    continue
                for feature in root_markers:
                    self.assertIn(
                        f'seeddesk_core::test_only_feature_marker!("{feature}");',
                        source,
                        "an executable that links nothing of the core declares its markers",
                    )
        self.assertGreater(checked, 0)


class ProductionCheckTests(unittest.TestCase):
    """Verifies scripts/production_check.py compiles the exact Cargo targets and configuration that
    release-builds.py selects, since production_check stands in for skipped builds.
    """

    check = production_check
    builder = RELEASE_BUILDS

    def test_it_checks_every_component_the_release_builder_builds(self) -> None:
        self.assertEqual(self.check.components(), tuple(self.builder.COMPONENT_ARTIFACTS))
        self.assertEqual(set(self.check.LANE_PACKAGES) | set(self.builder.COMPONENT_PACKAGES),
                         set(self.builder.COMPONENT_ARTIFACTS))

    def test_a_package_component_checks_the_executables_its_build_names(self) -> None:
        for component, (package, _label) in self.builder.COMPONENT_PACKAGES.items():
            with self.subTest(component=component):
                expected = ["-p", package]
                for name in self.builder.COMPONENT_ARTIFACTS[component]:
                    expected += ["--bin", name]
                self.assertEqual(self.check.selection(component), expected)

    def test_a_lane_component_checks_every_executable_of_the_package_its_lane_builds(self) -> None:
        for component, script in self.check.LANE_SCRIPTS.items():
            with self.subTest(component=component):
                text = (ROOT / script).read_text(encoding="utf-8")
                package = self.check.LANE_PACKAGES[component]
                self.assertIn(f"\nPACKAGE={package}\n", text)
                self.assertRegex(text, r'build -p "\$PACKAGE" --release --locked --bins "\$@"\n')
                self.assertEqual(self.check.selection(component), ["-p", package, "--bins"])

    def test_it_checks_with_the_release_profile_in_a_target_of_its_own(self) -> None:
        root = Path("/checkout")
        command = self.check.command("mutator", root)
        self.assertEqual(command[:4], ["/checkout/scripts/cargo.sh", "--target-dir",
                                       "/checkout/target/seeddesk-checked-tests/root-production-mutator", "check"])
        self.assertEqual(command[4], "--release")
        self.assertEqual(command[-1], "--locked")
        self.assertNotIn("--all-features", command)
        self.assertNotIn("--features", command)
        for component in self.check.components():
            with self.subTest(component=component):
                target = ROOT / self.check.TARGET_DIRECTORY / f"{self.check.TARGET_PREFIX}{component}"
                self.assertEqual(build_cache.target_kind(ROOT, target),
                                 f"{self.check.TARGET_DIRECTORY}/{self.check.TARGET_PREFIX}{component}")

    def test_an_unknown_component_is_refused(self) -> None:
        with self.assertRaises(SystemExit):
            self.check.selection("nothing")

    def test_vm_mutator_seed_helper_stays_out_of_host_install_footprints(self) -> None:
        import runtime_snapshots
        import vm_substrate

        self.assertIn("seeddesk_vm_mutator_seed", RELEASE_BUILDS.RELEASE_ARTIFACTS)
        self.assertIn("seeddesk_vm_mutator_seed", RELEASE_BUILDS.COMPONENT_ARTIFACTS["mutator"])
        self.assertIn("seeddesk_vm_mutator_seed", runtime_components.PRODUCTION_FAULT_COPIES)
        self.assertNotIn("seeddesk_vm_mutator_seed", runtime_components.FAULT_TEST_ONLY_FEATURES)
        self.assertEqual(
            vm_substrate.RENAMED_RELEASE_OUTPUTS["seeddesk_vm_mutator_seed"],
            "seeddesk-mutator-seed",
        )
        self.assertEqual(
            vm_substrate.application_ids(["seeddesk-mutator", "seeddesk_vm_mutator_seed"]),
            ["mutator"],
        )
        self.assertNotIn(
            "seeddesk_vm_mutator_seed",
            runtime_snapshots.application_names(self.root_with_mutator_seed()),
        )
        for relative in (
            "root/controller/footprint.rs",
            "src/bin/seeddeskctl/footprint_table.rs",
            "scripts/user_footprint.py",
        ):
            text = (ROOT / relative).read_text(encoding="utf-8")
            self.assertNotIn("seeddesk_vm_mutator_seed", text, relative)
            self.assertNotIn("seeddesk-mutator-seed", text, relative)

    def root_with_mutator_seed(self) -> Path:
        directory = temp_dir(self)
        for name in ("seeddesk-mutator", "seeddesk_vm_mutator_seed"):
            write_script(directory / name, "#!/bin/sh\nexit 0\n")
        return directory

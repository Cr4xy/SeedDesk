"""Isolates fixture commands from the host SDScheduler daemon via a 4-CPU private placement
(own_admission) or unadmitted stand-ins (fixture_run, unadmitted_environment).
scripts/fixture_admission_check.py refuses tests that start those programs with shell admission.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import contextlib
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from typing import Callable, Iterator, Mapping, Sequence
from unittest import mock

__all__ = [
    "FIXTURE_HOST_MATCHES",
    "REQUESTER_REACHED",
    "StandInSDScheduler",
    "fixture_host_requirements",
    "fixture_run",
    "own_admission",
    "requester_tripwire",
    "unadmitted_environment",
]

#: Fixed worker CPU budget handed to fixture commands (`test_native_test_workers.py`
#: relies on a budget of four).
_FIXTURE_CPUS = 4

#: Scheduler / pool environment variables stripped before granting
#: a fixture its own isolated admission.
_MANAGED = (
    "SEEDDESK_SDSCHEDULER_SOCKET",
    "SEEDDESK_SDSCHEDULER_STATE_DIR",
    "SEEDDESK_SDSCHEDULER_PLACED",
    "SEEDDESK_BACKGROUND_WORK_SOCKET",
    "SEEDDESK_TEST_WORKER_CGROUP",
    "SEEDDESK_TEST_WORKER_CPUS",
    "SEEDDESK_TEST_WORKER_LEASE",
    "SEEDDESK_TEST_WORKER_SINCE",
    "SEEDDESK_VALIDATION_GATE_LOCK",
)


#: Below a store, the job of each key a stand-in recorded a proof of, one file per key: SDScheduler's `proofs.txt`
#: holds keys alone, and a test asks which jobs stand proven (`held_jobs`), whichever process
#: recorded them.
PROVEN_JOBS = "stand-in-proven-jobs"


def note_proven_job(store: Path, key: str, job: str) -> None:

    import atomic_file

    (store / PROVEN_JOBS).mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(store / PROVEN_JOBS / key, job)


def held_jobs(store: Path) -> list[str]:
    """Return proven jobs in store whose keys remain in proofs.txt. Only whole-key filenames count
    because note_proven_job stages beside the final name and renames atomically, so concurrent
    listings may see transient staging files.
    """

    directory = store / PROVEN_JOBS
    names: dict[str, str] = {}
    for path in directory.iterdir() if directory.is_dir() else ():
        if len(path.name) != 64 or any(character not in "0123456789abcdef" for character in path.name):
            continue
        names[path.name] = path.read_text()
    if not names:
        return []
    held = OfflineSDScheduler(store).run("proofs", "status", document={"keys": list(names)})["proven"]
    return sorted(job for key, job in names.items() if held.get(key))


def _clamp_workers(base: Mapping[str, str], name: str, budget: int) -> str:
    raw = base.get(name, "").strip()
    if raw.isdigit() and int(raw) > 0:
        return str(min(int(raw), budget))
    return str(budget)


@contextlib.contextmanager
def own_admission(directory: Path) -> Iterator[Callable[[Mapping[str, str]], dict[str, str]]]:

    state_dir = directory / "sdscheduler"

    def build(base: Mapping[str, str]) -> dict[str, str]:
        environment = {name: value for name, value in base.items() if name not in _MANAGED}
        environment["SEEDDESK_SDSCHEDULER_PLACED"] = "1"
        environment["SEEDDESK_TEST_WORKER_CPUS"] = str(_FIXTURE_CPUS)
        environment["SEEDDESK_SDSCHEDULER_STATE_DIR"] = os.fspath(state_dir)
        environment["SEEDDESK_SDSCHEDULER_SOCKET"] = os.fspath(state_dir / "socket")
        for var in ("CARGO_BUILD_JOBS", "RUST_TEST_THREADS", "SEEDDESK_GATE_CARGO_JOBS"):
            environment[var] = _clamp_workers(base, var, _FIXTURE_CPUS)
        return environment

    yield build


_REPOSITORY = Path(__file__).resolve().parents[2]


def _supported_distributions() -> list[str]:
    """Every distribution (os-release `ID`) SeedDesk's own host requirements match a host by. A fixture checkout
    that copied this module without them writes no fixture requirements, and finds none."""

    try:
        document = json.loads((_REPOSITORY / "config" / "host-requirements.json").read_text(encoding="utf-8"))
    except FileNotFoundError:
        return []
    found: set[str] = set()

    def walk(value) -> None:
        if isinstance(value, dict):
            for field in ("matches", "family"):
                found.update(rule["id"] for rule in value.get(field) or () if isinstance(rule, dict) and "id" in rule)
            for member in value.values():
                walk(member)
        elif isinstance(value, list):
            for member in value:
                walk(member)

    walk(document)
    return sorted(found)


#: The rules of a fixture host profile that SDScheduler selects on any host SeedDesk supports. A test never reads
#: the host's own identity (the test runner refuses it); SDScheduler reads it, and matches one of these.
FIXTURE_HOST_MATCHES = [{"id": distribution} for distribution in _supported_distributions()]


def fixture_host_requirements(profile: str = "fixture") -> str:
    """A fixture tree's `config/host-requirements.json`, without which SDScheduler keys none of its jobs: one
    profile, `profile`, and its one release of that name, which this host matches; one need no job names, and
    no keyed packages."""

    return json.dumps({"schema": 3, "needs": [{"id": "script-runtime", "tier": "install", "for": "the scripts"}],
                       "profiles": [{
        "id": profile, "backend": "dpkg", "unlock_pam_policy": "config/pam/fixture", "family": FIXTURE_HOST_MATCHES,
        "releases": [{"id": profile, "validated": True, "matches": FIXTURE_HOST_MATCHES}],
        "packages": {"script-runtime": {"name": "python3"}}, "test_environment": []}]}, indent=1) + "\n"


def _checkout_of(path: Path) -> tuple[Path, Path]:
    parts = path.parts
    if "scripts" in parts:
        index = len(parts) - 1 - parts[::-1].index("scripts")
        return Path(*parts[:index]), Path(*parts[index:])
    return path.parent, Path(path.name)


_COPIED_SHARE = 0.5
_RUNNERS = ("python", "python3", "sh", "bash", "dash")
_SHELLS = ("sh", "bash", "dash")
_CHANGES_DIRECTORY = ("make", "git")
_REQUESTER = Path("scripts/sdscheduler_client.py")


def _prove_stand_in(path: Path) -> None:

    if not path.is_file():
        raise AssertionError(f"{path} does not exist: it cannot stand in for anything")
    _checkout, relative = _checkout_of(path)
    real = _REPOSITORY / relative
    if real.is_file():
        content, original = path.read_bytes(), real.read_bytes()
        stamp = f"# gate-fixture-source-sha256: {hashlib.sha256(original).hexdigest()}".encode()
        if content == original or stamp in content:
            raise AssertionError(
                f"{path} is the real {relative.as_posix()}, not a stand-in: run the command with "
                "fixture_run's grant of the test's own instead"
            )
        lines = {line.strip() for line in original.splitlines() if line.strip()}
        kept = lines & {line.strip() for line in content.splitlines()}
        if lines and len(kept) / len(lines) > _COPIED_SHARE:
            raise AssertionError(
                f"{path} is a copy of the real {relative.as_posix()} ({len(kept)} of its "
                f"{len(lines)} lines), not a stand-in: what it keeps of the real program may still "
                "contact the host scheduler"
            )


def _untied(command: object, why: str) -> AssertionError:
    return AssertionError(
        f"the command {command!r} cannot be tied to a checkout: {why}; give it as a list that "
        "names its program, with the directory it runs in as cwd= or as make's or git's -C, or "
        "run it with fixture_run's grant of the test's own"
    )


def _changed_directory(name: str, arguments: list[str], directory: Path) -> Path:
    index = 0
    while index < len(arguments):
        word = arguments[index]
        if word == "--" or (name == "git" and not word.startswith("-")):
            break
        if word in ("-C", "--directory"):
            if index + 1 == len(arguments):
                raise AssertionError(f"{name} {word} names no directory")
            directory, index = directory / arguments[index + 1], index + 2
            continue
        if word.startswith("--directory="):
            directory = directory / word.split("=", 1)[1]
        elif word.startswith("-C") and not word.startswith("--"):
            directory = directory / word[2:]
        index += 1
    return directory


def _started_program(command: object, cwd: Path) -> tuple[Path | None, Path]:
    if not isinstance(command, (list, tuple)):
        raise _untied(command, "a command given as one string is a shell line this proof cannot read")
    words = [os.fsdecode(item) for item in command]
    for index, word in enumerate(words):
        name = Path(word).name
        if name in _SHELLS:
            if "-c" in words[index + 1:]:
                raise _untied(command, "a shell's -c line may change directory and start any program")
            continue
        if name in _RUNNERS or (name.startswith("python") and name[6:].replace(".", "").isdigit()):
            continue
        if word == "-c":
            return None, cwd
        if word.startswith("-"):
            continue
        if name in _CHANGES_DIRECTORY:
            return None, _changed_directory(name, words[index + 1:], cwd)
        return ((cwd / word).resolve() if "/" in word else None), cwd
    return None, cwd


def _command_checkout(command: object, cwd: Path) -> Path:
    program, directory = _started_program(command, cwd)
    if program is not None and "scripts" in program.parts:
        return _checkout_of(program)[0]
    start = program.parent if program is not None else directory.resolve()
    for candidate in (start, *start.parents):
        if (candidate / "scripts").is_dir() or (candidate / ".git").exists():
            return candidate
    return start


def unadmitted_environment(
    environment: Mapping[str, str],
    command: object,
    *stand_ins: Path,
    cwd: Path | str | None = None,
) -> dict[str, str]:

    if not stand_ins:
        raise AssertionError("an unadmitted command needs the stand-ins that keep it off the host scheduler")
    if environment.get("SEEDDESK_TEST_WORKER_CPUS") or environment.get("SEEDDESK_SDSCHEDULER_PLACED") == "1":
        raise AssertionError(
            "the environment of an unadmitted command carries an admission: clear "
            "SEEDDESK_TEST_WORKER_CPUS / SEEDDESK_SDSCHEDULER_PLACED or run it in fixture_run's own grant"
        )
    checkout = _command_checkout(command, Path(cwd) if cwd is not None else Path.cwd()).resolve()
    paths = [Path(os.path.realpath(stand_in)) for stand_in in stand_ins]
    for path in paths:
        if not path.is_relative_to(checkout):
            raise AssertionError(
                f"{path} lies outside the checkout {checkout} the command runs in: it keeps "
                "nothing there off the host scheduler"
            )
        _prove_stand_in(path)
    requester = checkout / _REQUESTER
    if requester.exists() and Path(os.path.realpath(requester)) not in paths:
        raise AssertionError(
            f"{checkout}'s {_REQUESTER.as_posix()} is the real scheduler client, not a stand-in: "
            "stand it in and name it, or run the command with fixture_run's grant of the test's own"
        )
    return dict(environment)


REQUESTER_REACHED = "a fixture's command reached the checkout's stand-in scheduler client"


def requester_tripwire(checkout: Path) -> Path:

    import atomic_file

    path = checkout / _REQUESTER
    atomic_file.write_text(path, f"raise SystemExit({REQUESTER_REACHED!r})\n")
    return path


def fixture_run(
    *arguments,
    unadmitted_through: Path | tuple[Path, ...] | None = None,
    **keywords,
) -> subprocess.CompletedProcess:

    base = os.environ if keywords.get("env") is None else keywords["env"]
    if unadmitted_through is not None:
        stand_ins = (
            (unadmitted_through,)
            if isinstance(unadmitted_through, (str, os.PathLike))
            else tuple(unadmitted_through)
        )
        command = arguments[0] if arguments else keywords.get("args")
        keywords["env"] = unadmitted_environment(base, command, *stand_ins, cwd=keywords.get("cwd"))
        return subprocess.run(*arguments, **keywords)
    with tempfile.TemporaryDirectory(prefix="fixture-admission-") as directory, \
            own_admission(Path(directory)) as admitted:
        keywords["env"] = admitted(base)
        return subprocess.run(*arguments, **keywords)


class _StandInRequest:

    def __init__(
        self,
        req_id: int,
        worktree: Path,
        job_ids: list[str],
        *,
        stop_on_failure: bool = False,
        stop_siblings_on_failure: bool = False,
        early_occurrences: bool = False,
        spec_map: dict[str, dict[str, object]] | None = None,
        attempt_id: str | None = None,
        request_kind: str | None = None,
        chat_id: str | None = None,
    ) -> None:
        self.req_id = req_id
        self.worktree = worktree
        self.job_ids = list(job_ids)
        self.stop_on_failure = stop_on_failure
        self.stop_siblings_on_failure = stop_siblings_on_failure
        #: Whether its occurrences start before the ones they only follow have passed.
        self.early_occurrences = early_occurrences
        self.spec_map: dict[str, dict[str, object]] = dict(spec_map or {})
        self.attempt_id = attempt_id
        self.request_kind = request_kind
        self.chat_id = chat_id
        self.state = "active"
        self.jobs: dict[str, dict[str, object]] = {
            jid: {"id": jid, "state": "waiting", "runner": "local", "local_log": "", "log": ""}
            for jid in job_ids
        }
        self.lines: queue.Queue[dict[str, object] | str | None] = queue.Queue()
        self.cancel_event = threading.Event()
        self.stop_admission_event = threading.Event()
        #: The occurrences (or base jobs) a client stopped: one still queued is dropped as settled.
        self.stopped_jobs: set[str] = set()
        #: The occurrences admitted to run, marked under `procs_lock` together with the check of `stopped_jobs`,
        #: so a stop finds each occurrence either still queued or already started, as SDScheduler's does.
        self.started_jobs: set[str] = set()
        #: The started occurrences a stop with `kill_running` ended: their outcome counts for nothing.
        self.killed_jobs: set[str] = set()
        self.done_event = threading.Event()
        self.procs_lock = threading.Lock()
        self.procs: dict[str, subprocess.Popen] = {}
        self.thread: threading.Thread | None = None
        # What SDScheduler would have queued, by occurrence, and where it records the passes.
        self.queued: dict[str, dict] = {}
        self.test_cases: dict[str, dict] = {}
        self.commit = ""
        self.records: OfflineSDScheduler | None = None
        self.checkouts: list[dict] = []
        self.started_wall: dict[str, float] = {}
        #: When a run of each flake key last failed: a run started before counts for nothing when it passes, as
        #: SDScheduler keeps it while it runs.
        self.flake_failed_at: dict[str, float] = {}

    def emit(self, line: str, event: dict[str, object] | None = None) -> None:
        if event is not None:
            payload = dict(event)
            payload["line"] = line
            self.lines.put(payload)
        else:
            self.lines.put(line)

    def base_job(self, occurrence: str) -> str:
        spec = self.spec_map.get(occurrence)
        return str(spec["job"]) if spec is not None else occurrence

    def stop_jobs(self, job_ids: Sequence[str], *, stop_admission: bool = True, kill_running: bool = True) -> None:
        """Stop as SDScheduler's `stop-jobs` does: the named occurrences still queued are dropped, and those
        already running are ended, their outcome discarded, only with `kill_running`. Without it a running
        occurrence finishes and records its pass like any other."""

        if stop_admission:
            self.stop_admission_event.set()
        targets = set(job_ids)
        with self.procs_lock:
            self.stopped_jobs.update(targets)
            if kill_running:
                self.killed_jobs.update(jid for jid in self.started_jobs
                                        if jid in targets or self.base_job(jid) in targets)
            active = [(jid, proc) for jid, proc in self.procs.items() if jid in self.killed_jobs]
        for _jid, proc in active:
            if proc.poll() is None:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGTERM)
        deadline = time.monotonic() + 2.0
        for _jid, proc in active:
            remaining = max(0.0, deadline - time.monotonic())
            try:
                proc.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGKILL)
                with contextlib.suppress(Exception):
                    proc.wait(timeout=5.0)

    def kill_all(self) -> None:
        self.cancel_event.set()
        self.stop_admission_event.set()
        with self.procs_lock:
            active = list(self.procs.values())
        for proc in active:
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        deadline = time.monotonic() + 2.0
        for proc in active:
            remaining = max(0.0, deadline - time.monotonic())
            try:
                proc.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                with contextlib.suppress(Exception):
                    proc.wait(timeout=5.0)


SDSCHEDULER_PROGRAM_ENVIRONMENT = "SEEDDESK_TEST_SDSCHEDULER"


def sdscheduler_program() -> Path:

    named = os.environ.get(SDSCHEDULER_PROGRAM_ENVIRONMENT)
    candidates = [Path(named)] if named else [
        _REPOSITORY / "target/release/sdscheduler", _REPOSITORY / "target/sdscheduler-build/SDScheduler"]
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise AssertionError("these tests read SDScheduler's selection from the program this checkout builds; run "
                         "build-sdscheduler first (./scripts/sdscheduler-build.sh target/release/sdscheduler)")


#: The common Git directories, colon-separated, SDScheduler opens trees of besides its own repository's and the
#: Asset Repositories store's clones; its offline commands read it, and tests name their own repositories in it.
TRUSTED_GIT_DIRS_ENVIRONMENT = "SDSCHEDULER_TRUSTED_GIT_DIRS_FOR_TESTS"


def _common_git_dir(tree: Path) -> Path | None:

    dot_git = tree / ".git"
    if dot_git.is_dir():
        return dot_git.resolve()
    try:
        pointer = dot_git.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    if not pointer.startswith("gitdir: "):
        return None
    private = Path(pointer[len("gitdir: "):].strip())
    try:
        return (private / (private / "commondir").read_text(encoding="utf-8").strip()).resolve()
    except (OSError, UnicodeDecodeError):
        return private.resolve()


def _named_trees(arguments: Sequence[str], document: object | None) -> list[Path]:

    trees: list[str] = []
    for index, argument in enumerate(arguments):
        if index > 0 and arguments[index - 1] == "--asset" and "=" in argument:
            path = argument.split("=", 1)[1]
            at = path.rfind("@")
            trees.append(path[:at] if at > 0 else path)
        elif argument.startswith("/"):
            trees.append(argument)
    if isinstance(document, Mapping):
        for key in ("worktree", "workdir"):
            if isinstance(document.get(key), str):
                trees.append(document[key])
        for asset in document.get("assets") or ():
            if isinstance(asset, Mapping) and isinstance(asset.get("checkout"), str):
                trees.append(asset["checkout"])
    return [Path(tree) for tree in trees if Path(tree).is_dir()]


class OfflineSDScheduler:
    """SDScheduler's own offline answers for one proof store: plans, flake plans, what a submit would queue,
    and proof records read and written as the service writes them. The repositories a test names to it are its
    own, so each command names them to SDScheduler as trusted (`TRUSTED_GIT_DIRS_ENVIRONMENT`)."""

    def __init__(self, store: Path | None):
        self.store = store

    def run(self, *arguments: str, document: object | None = None,
            environment: Mapping[str, str] | None = None) -> dict:
        trusted = [os.fspath(common) for tree in _named_trees(arguments, document)
                   if (common := _common_git_dir(tree)) is not None]
        if trusted:
            environment = dict(os.environ if environment is None else environment)
            named = environment.get(TRUSTED_GIT_DIRS_ENVIRONMENT)
            environment[TRUSTED_GIT_DIRS_ENVIRONMENT] = ":".join([*([named] if named else []), *trusted])
        with tempfile.TemporaryDirectory(prefix="offline-sdscheduler-") as state:
            store = self.store if self.store is not None else Path(state) / "no-store"
            # The job and flake proofs lie in the store, as `proofs.txt` and `proofs_flake.txt`, so they persist.
            proofs = store / "proofs.txt" if self.store is not None else Path(state) / "proofs.txt"
            command = [os.fspath(sdscheduler_program()), "--no-config", "--state-dir", state,
                       "--proof-store", os.fspath(proofs),
                       "--shared-proof-dir", os.fspath(store), *arguments]
            completed = subprocess.run(command, input=None if document is None else json.dumps(document),
                                       capture_output=True, text=True, check=False,
                                       env=None if environment is None else dict(environment))
        if completed.returncode != 0:
            import sdscheduler_client as sds

            raise sds.SchedulerError((completed.stderr or completed.stdout).strip() or
                                     f"sdscheduler {arguments[0]} ended with status {completed.returncode}")
        return json.loads(completed.stdout)

    @staticmethod
    def asset_arguments(assets: Sequence[dict] | None) -> list[str]:
        arguments: list[str] = []
        for asset in assets or ():
            base = asset.get("base")
            arguments += ["--asset", f"{asset['name']}={asset['checkout']}" + (f"@{base}" if base else "")]
        return arguments


class _StandInAttemptReporter:
    """`sds.AttemptReporter` against the stand-in: each whole report it would send is kept, unchanged ones once."""

    supported = True

    def __init__(self, scheduler: "StandInSDScheduler", attempt_id: str) -> None:
        self.attempt_id = attempt_id
        self._scheduler = scheduler

    def report(self, *, phase: str | None, request_id: int | None = None, proven_earlier: int = 0,
               judged_failed: int = 0, not_submitted: int = 0, forecast: Mapping[str, int] | None = None,
               eta_unix_ms: int | None = None, repetitions: int | None = None,
               outcome: str | None = None) -> None:
        report = {key: value for key, value in {
            "phase": phase, "request_id": request_id, "proven_earlier": proven_earlier,
            "judged_failed": judged_failed, "not_submitted": not_submitted,
            "forecast": dict(forecast) if forecast is not None else None,
            "eta_unix_ms": eta_unix_ms, "repetitions": repetitions, "outcome": outcome,
        }.items() if value}
        with self._scheduler._lock:
            reports = self._scheduler.attempt_reports.setdefault(self.attempt_id, [])
            if not reports or reports[-1] != report:
                reports.append(report)

    def close(self) -> None:
        pass


class StandInSDScheduler:
    """In-process SDScheduler stand-in executing jobs via scripts/test_job_runner.py run-one in
    worker threads without touching the host daemon or socket. Selection, keying, and proof
    recording always delegate to OfflineSDScheduler rather than a Python model.
    """

    def __init__(self, *, max_workers: int = 4, stop_on_failure: bool = False) -> None:
        #: What a test adds to SDScheduler's real `plan` answers, such as the host conditions or capability
        #: contexts of a host it describes (`with_host_facts`).
        self.adjust_plan: Callable[[dict], dict] | None = None
        self.max_workers = max_workers
        #: Whether no other request has an unstarted job, so that a request which allows it starts its occurrences
        #: before the ones they only follow have passed.
        self.nothing_else_queued = False
        self.stop_on_failure = stop_on_failure
        self.submissions: list[dict[str, object]] = []
        self.attempt_reports: dict[str, list[dict[str, object]]] = {}
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._next_id = 1
        self._requests: dict[int, _StandInRequest] = {}
        sibling_runner = Path(__file__).resolve().parent / "test_job_runner.py"
        self._runner_script = (
            sibling_runner if sibling_runner.is_file() else _REPOSITORY / "scripts" / "test_job_runner.py"
        )

    def install(self) -> contextlib.ExitStack:
        import sdscheduler_client as sds

        stack = contextlib.ExitStack()
        stack.enter_context(mock.patch.object(sds, "submit", side_effect=self.submit))
        stack.enter_context(mock.patch.object(sds, "follow_wait", side_effect=self.follow_wait))
        stack.enter_context(mock.patch.object(sds, "status", side_effect=self.status))
        stack.enter_context(mock.patch.object(sds, "cancel", side_effect=self.cancel))
        stack.enter_context(mock.patch.object(sds, "stop_jobs", side_effect=self.stop_jobs, create=True))
        stack.enter_context(mock.patch.object(sds, "read_log", side_effect=self.read_log))
        stack.enter_context(mock.patch.object(sds, "run_adhoc", side_effect=self.run_adhoc))
        stack.enter_context(mock.patch.object(sds, "ensure_service", return_value=Path("/nonexistent/stand-in.sock")))
        stack.enter_context(mock.patch.object(sds, "local_worker_capacity", return_value=(self.max_workers, 0.8)))
        stack.enter_context(mock.patch.object(sds, "supports_feature", side_effect=self.supports_feature))
        stack.enter_context(mock.patch.object(sds, "plan", side_effect=self.plan))
        stack.enter_context(mock.patch.object(sds, "flake_plan", side_effect=self.flake_plan))
        stack.enter_context(mock.patch.object(sds, "proof_status", side_effect=self.proof_status))
        stack.enter_context(mock.patch.object(sds, "flake_status", side_effect=self.flake_status))
        stack.enter_context(mock.patch.object(sds, "repository_acceptance", side_effect=self.repository_acceptance))
        stack.enter_context(mock.patch.object(sds, "first_build", side_effect=self.first_build))
        # The host-only admin socket a trusted host process records through: an acceptance or a first build is
        # written to the proof store this process names, as SDScheduler writes it.
        stack.enter_context(mock.patch.object(sds, "existing_admin_socket", side_effect=self.admin_socket))
        stack.enter_context(mock.patch.object(sds, "accept_repository", side_effect=self.accept_repository))
        stack.enter_context(mock.patch.object(sds, "record_first_build", side_effect=self.record_first_build))
        stack.enter_context(mock.patch.object(sds, "AttemptReporter", self.attempt_reporter))
        stack.callback(self.shutdown)
        return stack

    def attempt_reporter(self, attempt_id: str, **_identity: object) -> "_StandInAttemptReporter":

        return _StandInAttemptReporter(self, attempt_id)

    features = frozenset({"selection_authority_v1", "selection_authority_v2"})

    @staticmethod
    def offline() -> OfflineSDScheduler:

        value = os.environ.get("SEEDDESK_PROOF_STORE")
        return OfflineSDScheduler(Path(value) if value else None)

    def supports_feature(self, feature: str, **_kwargs) -> bool:
        return feature in self.features

    def plan(self, worktree: Path, *, base: str = "", assets: Sequence[dict] | None = None,
             select_all: bool = False, dirty: bool = False, ignore_proofs: bool = False,
             failed: Sequence[str] = (), key_jobs: Sequence[str] = (), environments: bool = False,
             head_tree: str | None = None, asset_trees: Mapping[str, str] | None = None,
             skip_unreadable_apps: bool = False, **_kwargs) -> dict:
        arguments = ["plan", os.fspath(Path(worktree).resolve()), *(["--dirty"] if dirty else [])]
        if skip_unreadable_apps:
            arguments.append("--skip-unreadable-apps")
        if base:
            arguments += ["--base", base]
        if select_all:
            arguments.append("--all")
        if ignore_proofs:
            arguments.append("--ignore-proofs")
        if failed:
            arguments += ["--failed", ",".join(failed)]
        if key_jobs:
            arguments += ["--key-jobs", ",".join(key_jobs)]
        if environments:
            arguments.append("--environments")
        if head_tree:
            arguments += ["--head-tree", head_tree]
        for name, tree in (asset_trees or {}).items():
            arguments += ["--asset-tree", f"{name}={tree}"]
        reply = self.offline().run(*arguments, *OfflineSDScheduler.asset_arguments(assets))
        return reply if self.adjust_plan is None else self.adjust_plan(reply)

    def with_host_facts(self, *, conditions: Mapping[str, str] | None = None,
                        capabilities: Mapping[str, Mapping[str, object]] | None = None) -> None:
        """Answer plans as SDScheduler would on a host where `conditions` (job -> why this host cannot judge it)
        hold and jobs key with these capability contexts (job -> `test_capabilities` document)."""

        conditions, capabilities = dict(conditions or {}), dict(capabilities or {})

        def adjust(reply: dict) -> dict:
            reply = json.loads(json.dumps(reply))
            for entry in reply.get("pending") or ():
                identifier = str(entry["id"])
                if identifier in conditions:
                    entry["host_condition"] = conditions[identifier]
                    reply.setdefault("host_conditions", {})[identifier] = conditions[identifier]
                if identifier in capabilities and isinstance(entry.get("environment"), dict):
                    entry["environment"]["test_capabilities"] = dict(capabilities[identifier])
            return reply

        self.adjust_plan = adjust

    def flake_plan(self, worktree: Path, *, base: str = "", assets: Sequence[dict] | None = None,
                   repairs: str | Mapping[str, object] | None = None, gate_base: str = "",
                   failed: Sequence[str] = (), **_kwargs) -> dict:
        arguments = ["flake-plan", os.fspath(Path(worktree).resolve())]
        if base:
            arguments += ["--base", base]
        if failed:
            arguments += ["--failed", ",".join(failed)]
        environment = {name: value for name, value in os.environ.items()
                       if name not in ("SEEDDESK_GATE_REPAIRS", "SEEDDESK_GATE_BASE_OID")}
        if repairs is not None:
            environment["SEEDDESK_GATE_REPAIRS"] = repairs if isinstance(repairs, str) else json.dumps(repairs)
            environment["SEEDDESK_GATE_BASE_OID"] = gate_base
        return self.offline().run(*arguments, *OfflineSDScheduler.asset_arguments(assets), environment=environment)

    def proof_status(self, keys: Sequence[str], **_kwargs) -> dict[str, bool]:
        if self.offline().store is None:
            return {key: False for key in keys}
        proven = self.offline().run("proofs", "status", document={"keys": list(keys)})["proven"]
        return {key: bool(proven.get(key)) for key in keys}

    def flake_status(self, keys: Sequence[str], **_kwargs) -> dict[str, int]:
        if self.offline().store is None:
            return {key: 0 for key in keys}
        passes = self.offline().run("proofs", "flake-status", document={"keys": list(keys)})["passes"]
        return {key: int(passes.get(key) or 0) for key in keys}

    def repository_acceptance(self, seeddesk: str, repository: str, commit: str, apps: Sequence[str],
                              **_kwargs) -> set[str]:
        if self.offline().store is None:
            return set()
        reply = self.offline().run("proofs", "acceptance", document={
            "seeddesk": seeddesk, "repository": repository, "commit": commit, "apps": list(apps)})
        return set(reply["accepted_apps"])

    def first_build(self, repository: str, commit: str, **_kwargs) -> dict | None:
        if self.offline().store is None:
            return None
        reply = self.offline().run("proofs", "first-build", document={"repository": repository, "commit": commit})
        return reply["record"] if reply.get("recorded") else None

    def admin_socket(self, **_kwargs) -> Path | None:
        return None if self.offline().store is None else Path("/nonexistent/stand-in-admin.sock")

    def accept_repository(self, seeddesk: str, repository: str, commit: str, apps: Sequence[str],
                          **_kwargs) -> dict:
        return self.offline().run("proofs", "accept-repository", document={
            "seeddesk": seeddesk, "repository": repository, "commit": commit, "apps": list(apps)})

    def record_first_build(self, seeddesk: str, repository: str, commit: str, **_kwargs) -> dict:
        return self.offline().run("proofs", "record-first-build", document={
            "seeddesk": seeddesk, "repository": repository, "commit": commit})

    def shutdown(self) -> None:
        with self._lock:
            reqs = list(self._requests.values())
        for req in reqs:
            req.kill_all()
        for req in reqs:
            if req.thread is not None and req.thread.is_alive():
                req.thread.join(timeout=15.0)

    def active_pids(self) -> dict[str, int]:
        found: dict[str, int] = {}
        with self._lock:
            reqs = list(self._requests.values())
        for req in reqs:
            with req.procs_lock:
                for jid, proc in req.procs.items():
                    if proc.poll() is None:
                        found[jid] = proc.pid
        return found

    def kill_job(self, job_id: str, sig: int = signal.SIGKILL) -> int | None:
        with self._lock:
            reqs = list(self._requests.values())
        for req in reqs:
            with req.procs_lock:
                proc = req.procs.get(job_id)
            if proc is not None and proc.poll() is None:
                pid = proc.pid
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(pid, sig)
                return pid
        return None

    def wait_for_any_finish(
        self,
        req_ids: Sequence[int],
        timeout: float = 120.0,
        *,
        job_pairs: Sequence[tuple[int, str]] | None = None,
    ) -> bool:
        deadline = time.monotonic() + timeout
        terminal = {"passed", "failed", "blocked", "cancelled", "proven"}
        with self._cond:
            while True:
                if job_pairs:
                    for rid, jid in job_pairs:
                        req = self._requests.get(rid)
                        if req is None or req.done_event.is_set():
                            return True
                        entry = req.jobs.get(jid)
                        if entry is None or entry.get("state") in terminal:
                            return True
                else:
                    for rid in req_ids:
                        req = self._requests.get(rid)
                        if req is None or req.done_event.is_set():
                            return True
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self._cond.wait(timeout=remaining)

    def submit(
        self,
        worktree: Path,
        *,
        base: str = "",
        jobs: Sequence[str] | None = None,
        job_specs: Sequence[dict] | None = None,
        mode: str | None = None,
        select_all: bool = False,
        dirty: bool = False,
        ignore_proofs: bool = False,
        record_proofs: bool = True,
        only: Sequence[str] = (),
        focus: Sequence[str] = (),
        repeat: int = 1,
        contention_seed: int | None = None,
        extra_env: Mapping[str, str] | None = None,
        assets: Sequence[dict] | None = None,
        queue: str | None = None,
        priority: int | Sequence[int] | None = None,
        replace_key: str | None = None,
        replaceable: bool | None = None,
        attempt_id: str | None = None,
        request_kind: str | None = None,
        chat_id: str | None = None,
        export_paths: Sequence[str] = (),
        export_dir: Path | None = None,
        export_evidence_only: bool = False,
        local_only: bool = False,
        keep_going: bool = True,
        stop_on_failure: bool = False,
        stop_siblings_on_failure: bool = False,
        early_occurrences_over: Sequence[int] | None = None,
        expand_dependencies: bool = True,
        skip_unreadable_apps: bool = False,
        root: Path | None = None,
        sock_path: Path | None = None,
        auto_start: bool = True,
    ) -> dict:
        import sdscheduler_client as sds
        import test_job_model

        worktree = Path(worktree).resolve()
        if assets is not None and len(assets) == 0:
            snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(worktree))
        else:
            snapshot = test_job_model.read_snapshot(
                test_job_model.with_repositories(worktree, test_job_model.WorkingTree(worktree), side="working")
            )
        defs = snapshot.definitions
        spec_map: dict[str, dict[str, object]] = {}
        if job_specs:
            seen_deps: set[str] = set()
            prereqs: list[str] = []
            spec_base_ids = {str(spec["job"]) for spec in job_specs}
            depended_on: set[str] = set()
            for spec in job_specs:
                base_id = str(spec["job"])
                if base_id not in defs.by_id:
                    raise sds.SchedulerError(f"unknown job {base_id!r}")
                for dep in defs.dependency_closure(base_id):
                    depended_on.add(dep)
                    if dep not in seen_deps and (dep not in spec_base_ids or dep in depended_on):
                        seen_deps.add(dep)
                        prereqs.append(dep)
            ordered = list(prereqs)
            for spec in job_specs:
                occ = str(spec["occurrence"])
                spec_map[occ] = dict(spec)
                ordered.append(occ)
        elif select_all or not jobs:
            # SDScheduler selects: every job (`all`), or the pending ones (`mode: "pending"`), in its run order,
            # leaving out what a proof already stands for.
            message = {"worktree": os.fspath(worktree), "base": base,
                       "assets": list(assets) if assets is not None else [], "all": bool(select_all),
                       "dirty": bool(dirty), "ignore_proofs": bool(ignore_proofs)}
            if mode:
                message["mode"] = mode
            queued = self.offline().run("dry-submit", document=message)["queue"]
            ordered = [str(item["occurrence"]) for item in queued if not item.get("proven")]
        else:
            seen: set[str] = set()
            ordered = []
            for jid in jobs:
                if jid not in defs.by_id:
                    raise sds.SchedulerError(f"unknown job {jid!r}")
                if expand_dependencies:
                    for dep in defs.dependency_closure(jid):
                        if dep not in seen:
                            seen.add(dep)
                            ordered.append(dep)
                if jid not in seen:
                    seen.add(jid)
                    ordered.append(jid)
        env_snapshot = dict(os.environ)
        for name in (
            "VM_KEEP_GOING",
            "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING",
            "SEEDDESK_VM_RETAIN_FAILURES",
            "SEEDDESK_VM_FAILED_APP_BUILDS",
        ):
            env_snapshot.pop(name, None)
        if assets is not None and len(assets) == 0:
            env_snapshot.pop("SEEDDESK_APP_REPOSITORIES", None)
        if extra_env:
            env_snapshot.update(extra_env)
        if contention_seed is not None:
            env_snapshot["SEEDDESK_LOCK_CONTENTION_SEED"] = str(contention_seed)
        env_snapshot["SEEDDESK_SDSCHEDULER_PLACED"] = "1"
        env_snapshot["SEEDDESK_TEST_WORKER_CPUS"] = "2"

        effective_attempt = attempt_id if attempt_id is not None else sds.default_attempt_id()
        effective_kind = request_kind if request_kind is not None else sds.default_request_kind()
        effective_chat = chat_id if chat_id is not None else sds.default_chat_id()
        default_queue, default_prio = sds.default_standing()
        effective_prio = default_prio if priority is None else sds.parse_priority(priority)
        # SDScheduler keys what it queues and records each pass's proof itself: ask the program what it would
        # queue for the passes a clean request records (job proofs, flake runs).
        records = self.offline()
        dry: dict | None = None
        if not dirty:
            message: dict[str, object] = {"worktree": os.fspath(worktree), "base": base,
                                          "assets": list(assets) if assets is not None else []}
            if jobs:
                message["jobs"] = list(jobs)
            if job_specs:
                message["job_specs"] = [dict(spec) for spec in job_specs]
            if mode:
                message["mode"] = mode
            if select_all:
                message["all"] = True
            if ignore_proofs:
                message["ignore_proofs"] = True
            if not record_proofs:
                message["record_proofs"] = False
            if skip_unreadable_apps:
                message["skip_unreadable_apps"] = True
            dry = records.run("dry-submit", document=message)
        with self._lock:
            req_id = self._next_id
            self._next_id += 1
            req = _StandInRequest(
                req_id, worktree, ordered,
                stop_on_failure=self.stop_on_failure or stop_on_failure or not keep_going,
                stop_siblings_on_failure=stop_siblings_on_failure,
                early_occurrences=self.nothing_else_queued and early_occurrences_over is not None,
                spec_map=spec_map,
                attempt_id=effective_attempt,
                request_kind=effective_kind,
                chat_id=effective_chat,
            )
            if dry is not None:
                req.queued = {str(item["occurrence"]): item for item in dry["queue"]}
                req.test_cases = dict(dry["test_cases"])
                req.commit = str(dry["checkouts"][0]["head"]) if dry["checkouts"] else ""
                req.checkouts = list(dry["checkouts"])
                req.records = records if records.store is not None else None
            self._requests[req_id] = req
            self.submissions.append({
                "id": req_id,
                "worktree": worktree,
                "base": base,
                "mode": mode,
                "jobs": list(jobs or ()),
                "job_specs": [dict(spec) for spec in (job_specs or ())],
                "ordered": list(ordered),
                "select_all": select_all,
                "dirty": dirty,
                "ignore_proofs": ignore_proofs,
                "record_proofs": record_proofs,
                "only": tuple(only),
                "focus": tuple(focus),
                "repeat": repeat,
                "contention_seed": contention_seed,
                "extra_env": dict(extra_env or {}),
                "assets": list(assets or ()),
                "queue": queue or default_queue,
                "priority": effective_prio,
                "replace_key": replace_key,
                "replaceable": replaceable,
                "attempt_id": effective_attempt,
                "request_kind": effective_kind,
                "chat_id": effective_chat,
                "export_paths": tuple(export_paths),
                "export_dir": export_dir,
                "export_evidence_only": export_evidence_only,
                "local_only": local_only,
                "early_occurrences_over": (None if early_occurrences_over is None
                                           else list(early_occurrences_over)),
            })

        worker = threading.Thread(
            target=self._run_request,
            args=(req, defs, env_snapshot, tuple(only), tuple(focus), max(1, int(repeat)),
                  tuple(export_paths), export_dir),
            name=f"stand-in-sds-{req_id}",
            daemon=True,
        )
        req.thread = worker
        worker.start()
        return {"id": req_id, "state": "active", "jobs": ordered}

    def run_adhoc(
        self,
        workdir: Path,
        exec_cmd: str,
        *,
        kind: str = "check",
        label: str = "adhoc",
        dirty: bool = True,
        local_only: bool = False,
        memory_mib: int | None = None,
        cache: str | None = None,
        extra_env: Mapping[str, str] | None = None,
        assets: Sequence[dict] | None = None,
        queue: str | None = None,
        priority: int | Sequence[int] | None = None,
        replace_key: str | None = None,
        attempt_id: str | None = None,
        request_kind: str | None = None,
        chat_id: str | None = None,
        export_paths: Sequence[str] = (),
        export_dir: Path | None = None,
        export_evidence_only: bool = False,
        root: Path | None = None,
        sock_path: Path | None = None,
        auto_start: bool = True,
    ) -> dict:
        import test_job_model

        workdir = Path(workdir).resolve()
        job_id = label or "adhoc"
        synthetic = test_job_model.Job(id=job_id, kind=kind, command=exec_cmd, description=label)
        defs = test_job_model.Definitions((synthetic,), {}, (), ())
        env_snapshot = dict(os.environ)
        for name in (
            "VM_KEEP_GOING",
            "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING",
            "SEEDDESK_VM_RETAIN_FAILURES",
            "SEEDDESK_VM_FAILED_APP_BUILDS",
        ):
            env_snapshot.pop(name, None)
        if assets is not None and len(assets) == 0:
            env_snapshot.pop("SEEDDESK_APP_REPOSITORIES", None)
        if extra_env:
            env_snapshot.update(extra_env)
        env_snapshot["SEEDDESK_SDSCHEDULER_PLACED"] = "1"
        env_snapshot["SEEDDESK_TEST_WORKER_CPUS"] = "2"
        import sdscheduler_client as sds

        default_queue, default_prio = sds.default_standing()
        effective_prio = default_prio if priority is None else sds.parse_priority(priority)
        with self._lock:
            req_id = self._next_id
            self._next_id += 1
            req = _StandInRequest(
                req_id, workdir, [job_id],
                attempt_id=attempt_id,
                request_kind=request_kind,
                chat_id=chat_id,
            )
            self._requests[req_id] = req
            self.submissions.append({
                "id": req_id,
                "command": "run",
                "workdir": workdir,
                "exec": exec_cmd,
                "kind": kind,
                "label": label,
                "dirty": dirty,
                "local_only": local_only,
                "memory_mib": memory_mib,
                "queue": queue or default_queue,
                "priority": effective_prio,
                "attempt_id": attempt_id,
                "request_kind": request_kind,
                "chat_id": chat_id,
                "export_paths": tuple(export_paths),
                "export_dir": export_dir,
                "export_evidence_only": export_evidence_only,
            })

        worker = threading.Thread(
            target=self._run_request,
            args=(req, defs, env_snapshot, (), (), 1, tuple(export_paths), export_dir),
            name=f"stand-in-sds-adhoc-{req_id}",
            daemon=True,
        )
        req.thread = worker
        worker.start()
        return {"id": req_id, "state": "active", "jobs": [job_id]}

    def _export(self, worktree: Path, export_paths: tuple[str, ...], export_dir: Path | None) -> None:
        if not export_paths or export_dir is None:
            return
        dest_root = Path(export_dir).resolve()
        if dest_root == worktree:
            return
        for rel in export_paths:
            src = worktree / rel
            if not src.exists():
                continue
            dst = dest_root / rel
            if src.is_dir():
                shutil.copytree(src, dst, dirs_exist_ok=True)
            else:
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst)

    @staticmethod
    def _collect_job_telemetry(output_dir: Path, result_obj) -> dict[str, object]:
        telemetry: dict[str, object] = {}
        if result_obj is not None:
            vm_runs = list(getattr(result_obj, "vm_runs", ()) or ())
            if vm_runs:
                telemetry["vm_runs"] = vm_runs
            dropped = int(getattr(result_obj, "vm_runs_dropped", 0) or 0)
            if dropped > 0:
                telemetry["vm_runs_dropped"] = dropped
        events_path = output_dir / "progress" / "events.jsonl"
        if events_path.is_file():
            try:
                import check_observation

                collector = check_observation.Collector()
                raw_lines = events_path.read_text(encoding="utf-8", errors="replace").splitlines()
                for line in raw_lines:
                    if not line.strip():
                        continue
                    with contextlib.suppress(ValueError):
                        ev = json.loads(line)
                        if isinstance(ev, dict):
                            collector.observe(ev)
                doc = collector.document(
                    attempt="standin",
                    scope="full",
                    exit_status=0,
                    signal=None,
                    truncated=False,
                    host={},
                    durations=True,
                )
                checks_doc = {
                    "executed": doc["executed"],
                    "skipped": doc["skipped"],
                    "unidentified": doc["unidentified"],
                    "failures": doc["failures"],
                    "failures_dropped": doc["failures_dropped"],
                    "failed_steps": doc["failed_steps"],
                    "durations": doc.get("durations", {}),
                }
                if (checks_doc["executed"] or checks_doc["skipped"] or checks_doc["unidentified"]
                        or checks_doc["failures"] or checks_doc["failed_steps"] or checks_doc["durations"]):
                    telemetry["checks"] = checks_doc
            except Exception:
                pass
        return telemetry

    def _run_one_job(
        self,
        req: _StandInRequest,
        occ_id: str,
        job_obj,
        env_snapshot: dict[str, str],
        only: tuple[str, ...],
        focus: tuple[str, ...],
        repeat: int,
    ) -> tuple[bool, int, float, str, dict[str, object]]:
        import atomic_file
        import test_job_runner

        forward_trace = env_snapshot.get("SEEDDESK_GATE_PROGRESS_DIRECTORY", "")
        last_log = ""
        last_telemetry: dict[str, object] = {}
        total_seconds = 0.0
        # counted wait: exempt — executes the declared number of job repetitions
        for _ in range(repeat):
            if req.cancel_event.is_set():
                return False, 143, total_seconds, last_log, last_telemetry
            output_dir = test_job_runner.run_directory(req.worktree, job_obj)
            job_file = output_dir / "job.json"
            atomic_file.write_text(job_file, json.dumps(test_job_runner.job_document(job_obj)))
            log_path = output_dir / test_job_runner.LOG_NAME
            last_log = os.fspath(log_path)
            with self._lock:
                req.jobs[occ_id]["local_log"] = last_log
                req.jobs[occ_id]["log"] = last_log
            cmd = [
                sys.executable, "-B", os.fspath(self._runner_script), "run-one",
                "--root", os.fspath(req.worktree),
                "--job-file", os.fspath(job_file),
                "--output", os.fspath(output_dir),
            ]
            if forward_trace and Path(forward_trace).is_dir():
                cmd += ["--forward-trace", forward_trace]
            if env_snapshot.get("VM_KEEP_GOING") == "1" or env_snapshot.get("SEEDDESK_VM_CASE_CHAIN_KEEP_GOING") == "1":
                cmd.append("--vm-keep-going")
            if env_snapshot.get("SEEDDESK_VM_RETAIN_FAILURES") == "1":
                cmd.append("--retain-vm-failures")
            failed_app_json = env_snapshot.get("SEEDDESK_VM_FAILED_APP_BUILDS")
            if failed_app_json:
                cmd += ["--diagnostic-app-failures", failed_app_json]
            for name in only:
                cmd += ["--only", name]
            for name in focus:
                cmd += ["--focus", name]
            started = time.monotonic()
            proc = subprocess.Popen(
                cmd,
                cwd=req.worktree,
                env=env_snapshot,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
            )
            with req.procs_lock:
                req.procs[occ_id] = proc
            if req.cancel_event.is_set():
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGTERM)
            rc = proc.wait()
            elapsed = time.monotonic() - started
            total_seconds += elapsed
            with req.procs_lock:
                req.procs.pop(occ_id, None)
            if req.cancel_event.is_set():
                return False, 143, total_seconds, last_log, last_telemetry
            result = None
            try:
                result = test_job_runner.read_result(output_dir)
                passed = bool(result.passed)
                exit_status = int(result.exit_status)
                elapsed = float(result.seconds)
            except Exception:
                passed = rc == 0
                exit_status = rc
            last_telemetry = self._collect_job_telemetry(output_dir, result)
            if not passed:
                return False, exit_status, elapsed, last_log, last_telemetry
        return True, 0, total_seconds, last_log, last_telemetry

    @staticmethod
    def _record_pass(req: _StandInRequest, occurrence: str, log_path: str) -> dict[str, object]:
        """Record a pass as SDScheduler does: the job's proof, and a pass of each flake target it ran for."""

        item = req.queued.get(occurrence)
        if item is None or req.records is None:
            return {}
        # SDScheduler runs a snapshot of the commits it planned; this stand-in runs the checkouts themselves, so a
        # run that met a moved or edited checkout ran other content and records nothing.
        for checkout in req.checkouts:
            state = subprocess.run(["git", "-C", checkout["path"], "status", "--porcelain=v1", "--untracked-files=normal"],
                                   capture_output=True, text=True, check=False)
            head = subprocess.run(["git", "-C", checkout["path"], "rev-parse", "HEAD"],
                                  capture_output=True, text=True, check=False)
            if checkout.get("dirty"):
                continue
            if state.stdout.strip() or head.stdout.strip() != checkout["head"]:
                return {}
        recorded: dict[str, object] = {}
        case = req.test_cases.get(str(item["job"])) or {}
        if item.get("record_proof") and case.get("environment") is not None:
            req.records.run("proofs", "record-job", document={"key": item["key"]})
            note_proven_job(req.records.store, str(item["key"]), str(item["job"]))
        established = 0
        started = req.started_wall.get(occurrence, time.time())
        for target in item.get("flake_targets") or ():
            if started <= req.flake_failed_at.get(target["key"], float("-inf")):
                continue
            reply = req.records.run("proofs", "record-flake-pass", document={"key": target["key"]})
            established += reply["passes"] >= 5
            recorded["flake_recorded"] = True
        if recorded:
            recorded["flake_established"] = established
        return recorded

    @staticmethod
    def _record_failure(req: _StandInRequest, occurrence: str, exit_status: int) -> None:
        """Delete the passes of each flake target a failed run ran for, as SDScheduler does."""

        del exit_status
        item = req.queued.get(occurrence)
        if item is None or req.records is None:
            return
        for target in item.get("flake_targets") or ():
            req.flake_failed_at[target["key"]] = time.time()
            req.records.run("proofs", "fail-flake", document={"key": target["key"]})

    def _run_request(
        self,
        req: _StandInRequest,
        defs,
        env_snapshot: dict[str, str],
        only: tuple[str, ...],
        focus: tuple[str, ...],
        repeat: int,
        export_paths: tuple[str, ...],
        export_dir: Path | None,
    ) -> None:
        ordered = list(req.job_ids)
        remaining = list(ordered)
        done_states: dict[str, str] = {}
        failed_base_jobs: set[str] = set()
        in_flight: dict = {}
        any_failed = False
        vm_keep_going = (
            env_snapshot.get("SEEDDESK_VM_CASE_CHAIN_KEEP_GOING") == "1"
            or any(
                (spec.get("env") or {}).get("SEEDDESK_VM_CASE_CHAIN_KEEP_GOING") == "1"
                for spec in req.spec_map.values()
            )
        )
        failed_apps: dict[str, str] = {}
        tolerates_app_failure = {"build-runtime", "build-runtime-fault", "build-runtime-fault-mutator"}

        base_job_of = req.base_job

        def deps_of(occ_id: str) -> list[str]:
            base_id = base_job_of(occ_id)
            deps = [d for d in defs.by_id[base_id].depends_on if d in req.jobs]
            spec = req.spec_map.get(occ_id)
            if spec is not None and not req.early_occurrences:
                for after in spec.get("after_occurrences") or ():
                    after_id = str(after)
                    if after_id in req.jobs and after_id not in deps:
                        deps.append(after_id)
            return deps

        def drop_settled(occ_id: str) -> None:
            remaining.remove(occ_id)
            done_states[occ_id] = "proven"
            with self._lock:
                req.jobs[occ_id]["state"] = "proven"
            req.emit(
                f"Blocked {occ_id}: stopped as already settled",
                {
                    "event": "job_blocked",
                    "job": occ_id,
                    "base_job": base_job_of(occ_id),
                    "reason": "stopped as already settled",
                    "settled": True,
                },
            )

        def app_failure_tolerated(jid: str, dep: str) -> bool:
            if not vm_keep_going or not dep.startswith("build-app-"):
                return False
            base_id = base_job_of(jid)
            return base_id in tolerates_app_failure or defs.by_id[base_id].kind == "vm"

        try:
            with ThreadPoolExecutor(max_workers=self.max_workers) as pool:
                while remaining or in_flight:
                    if req.cancel_event.is_set():
                        break
                    stop_new = req.stop_admission_event.is_set() or (any_failed and req.stop_on_failure)
                    if not stop_new:
                        with req.procs_lock:
                            explicitly_stopped = set(req.stopped_jobs)
                        for occ_id in list(remaining):
                            if occ_id in explicitly_stopped or base_job_of(occ_id) in explicitly_stopped:
                                drop_settled(occ_id)
                        if req.stop_siblings_on_failure and failed_base_jobs:
                            for occ_id in list(remaining):
                                base_id = base_job_of(occ_id)
                                if base_id in failed_base_jobs:
                                    remaining.remove(occ_id)
                                    done_states[occ_id] = "blocked"
                                    with self._lock:
                                        req.jobs[occ_id]["state"] = "blocked"
                                    req.emit(
                                        f"Blocked {occ_id}: sibling {base_id} failed",
                                        {
                                            "event": "job_blocked",
                                            "job": occ_id,
                                            "base_job": base_id,
                                            "reason": f"sibling {base_id} failed",
                                            "settled": False,
                                        },
                                    )
                        progressed = True
                        while progressed:
                            progressed = False
                            for jid in list(remaining):
                                deps = deps_of(jid)
                                bad_dep = next(
                                    (d for d in deps
                                     if done_states.get(d) in ("failed", "blocked")
                                     and not (done_states.get(d) == "failed" and app_failure_tolerated(jid, d))),
                                    None,
                                )
                                if bad_dep is not None:
                                    remaining.remove(jid)
                                    done_states[jid] = "blocked"
                                    with self._lock:
                                        req.jobs[jid]["state"] = "blocked"
                                    req.emit(
                                        f"Blocked {jid}: dependency {bad_dep} failed",
                                        {
                                            "event": "job_blocked",
                                            "job": jid,
                                            "base_job": base_job_of(jid),
                                            "reason": f"dependency {bad_dep} failed",
                                            "settled": False,
                                        },
                                    )
                                    progressed = True
                        for jid in list(remaining):
                            if len(in_flight) >= self.max_workers:
                                break
                            deps = deps_of(jid)
                            if all(
                                done_states.get(d) in ("passed", "proven")
                                or (done_states.get(d) == "failed" and app_failure_tolerated(jid, d))
                                for d in deps
                            ):
                                with req.procs_lock:
                                    # A stop since the drop above still finds this occurrence queued.
                                    stopped = jid in req.stopped_jobs or base_job_of(jid) in req.stopped_jobs
                                    if not stopped:
                                        req.started_jobs.add(jid)
                                if stopped:
                                    drop_settled(jid)
                                    continue
                                remaining.remove(jid)
                                base_id = base_job_of(jid)
                                spec = req.spec_map.get(jid)
                                with self._lock:
                                    req.jobs[jid]["state"] = "running"
                                req.started_wall[jid] = time.time()
                                job_env = dict(env_snapshot)
                                queued = req.queued.get(jid)
                                case = req.test_cases.get(base_id) or {}
                                if queued is not None and not queued.get("dirty") and case.get("key"):
                                    job_env["SEEDDESK_JOB_ID"] = base_id
                                    job_env["SEEDDESK_JOB_KEY"] = str(case["key"])
                                    job_env["SEEDDESK_JOB_ENVIRONMENT"] = json.dumps(case.get("environment"),
                                                                                    sort_keys=True)
                                if spec is not None:
                                    if spec.get("contention_seed") is not None:
                                        job_env["SEEDDESK_LOCK_CONTENTION_SEED"] = str(spec["contention_seed"])
                                    for k, v in (spec.get("env") or {}).items():
                                        job_env[str(k)] = str(v)
                                if failed_apps and (base_id in tolerates_app_failure or defs.by_id[base_id].kind == "vm"):
                                    job_env["SEEDDESK_VM_FAILED_APP_BUILDS"] = json.dumps(failed_apps)
                                job_only = tuple(spec.get("only") or ()) if spec is not None else only
                                job_focus = tuple(spec.get("focus") or ()) if spec is not None else focus
                                req.emit(
                                    f"Starting {jid} on local",
                                    {
                                        "event": "job_started",
                                        "job": jid,
                                        "base_job": base_id,
                                        "runner": "local",
                                        "extra": False,
                                    },
                                )
                                fut = pool.submit(
                                    self._run_one_job, req, jid, defs.by_id[base_id], job_env, job_only, job_focus,
                                    1 if spec is not None else repeat,
                                )
                                in_flight[fut] = jid
                    if not in_flight:
                        break
                    from concurrent.futures import FIRST_COMPLETED, wait as wait_futures
                    finished, _ = wait_futures(list(in_flight.keys()), return_when=FIRST_COMPLETED)
                    for fut in finished:
                        jid = in_flight.pop(fut)
                        base_id = base_job_of(jid)
                        passed, exit_status, elapsed, log_path, telemetry = fut.result()
                        with req.procs_lock:
                            was_stopped = jid in req.killed_jobs
                        if req.cancel_event.is_set() or was_stopped:
                            done_states[jid] = "cancelled"
                            with self._cond:
                                req.jobs[jid]["state"] = "cancelled"
                                self._cond.notify_all()
                            continue
                        if passed:
                            done_states[jid] = "passed"
                            telemetry = {**telemetry, **self._record_pass(req, jid, log_path)}
                            with self._cond:
                                req.jobs[jid]["state"] = "passed"
                                req.jobs[jid]["exit"] = 0
                                req.jobs[jid].update(telemetry)
                                self._cond.notify_all()
                            req.emit(
                                f"Finished {jid} (exit 0, {elapsed:.2f} s)",
                                {
                                    "event": "job_finished",
                                    "job": jid,
                                    "base_job": base_id,
                                    "state": "passed",
                                    "exit": 0,
                                    "seconds": elapsed,
                                    "runner": "local",
                                    "log": log_path,
                                    "local_log": log_path,
                                    **telemetry,
                                },
                            )
                        else:
                            any_failed = True
                            failed_base_jobs.add(base_id)
                            if exit_status == 78:
                                req.stop_admission_event.set()
                            if base_id.startswith("build-app-"):
                                failed_apps[base_id.removeprefix("build-app-")] = base_id
                            done_states[jid] = "failed"
                            if exit_status != 78:
                                self._record_failure(req, jid, exit_status)
                            tail_text = ""
                            if log_path and Path(log_path).is_file():
                                with contextlib.suppress(OSError):
                                    tail_text = Path(log_path).read_text(encoding="utf-8", errors="replace")[-131072:]
                            with self._cond:
                                req.jobs[jid]["state"] = "failed"
                                req.jobs[jid]["exit"] = exit_status
                                if tail_text:
                                    req.jobs[jid]["log_tail"] = tail_text
                                req.jobs[jid].update(telemetry)
                                self._cond.notify_all()
                            req.emit(
                                f"Failed {jid} (exit {exit_status}, {elapsed:.2f} s)",
                                {
                                    "event": "job_finished",
                                    "job": jid,
                                    "base_job": base_id,
                                    "state": "failed",
                                    "exit": exit_status,
                                    "seconds": elapsed,
                                    "runner": "local",
                                    "log": log_path,
                                    "local_log": log_path,
                                    "log_tail": tail_text,
                                    **telemetry,
                                },
                            )
            if not req.cancel_event.is_set() and not any_failed:
                self._export(req.worktree, export_paths, export_dir)
        except Exception as exc:
            any_failed = True
            req.emit(f"Failed stand-in-error (exit 1, 0.00 s): {exc!r}")
        finally:
            with self._cond:
                if req.cancel_event.is_set():
                    req.state = "cancelled"
                elif any_failed:
                    req.state = "failed"
                else:
                    req.state = "passed"
                req.done_event.set()
                req.lines.put(None)
                self._cond.notify_all()

    def status(
        self,
        req_id: int | None = None,
        *,
        attempt_id: str | None = None,
        root: Path | None = None,
        sock_path: Path | None = None,
        auto_start: bool = False,
    ) -> dict:
        if req_id is None and not attempt_id:
            return {
                "protocol_version": 1,
                "features": sorted({
                    "job_specs", "stop_jobs", "job_events", "read_log",
                    "job_stats", "history", "subscribe", "wait_reasons",
                    "attempt_status", "job_telemetry", *self.features,
                }),
                "machines": [{"runner": "local", "free": {"cpuCount": self.max_workers}}],
                "requests": [],
            }
        with self._lock:
            if req_id is not None:
                req = self._requests.get(int(req_id))
            else:
                req = next(
                    (cand for cand in reversed(list(self._requests.values())) if cand.attempt_id == attempt_id),
                    None,
                )
            if req is None:
                return {"id": int(req_id or 0), "state": "unknown", "jobs": []}
            reply: dict[str, object] = {
                "id": req.req_id,
                "state": req.state,
                "jobs": [dict(entry) for entry in req.jobs.values()],
            }
            if req.attempt_id:
                reply["attempt_id"] = req.attempt_id
            if req.request_kind:
                reply["request_kind"] = req.request_kind
            if req.chat_id:
                reply["chat_id"] = req.chat_id
            return reply

    def cancel(
        self,
        req_id: int,
        *,
        wait: bool = True,
        root: Path | None = None,
        sock_path: Path | None = None,
        timeout: float = 10.0,
    ) -> dict:
        del wait, root, sock_path, timeout
        with self._lock:
            req = self._requests.get(int(req_id))
        if req is not None:
            req.kill_all()
            if req.thread is not None and req.thread.is_alive():
                req.thread.join(timeout=15.0)
        return {"cancelled": True, "id": int(req_id)}

    def read_log(
        self,
        req_id: int,
        job: str,
        *,
        max_bytes: int = 262144,
        root: Path | None = None,
        sock_path: Path | None = None,
    ) -> str | None:
        with self._lock:
            req = self._requests.get(int(req_id))
            entry = dict(req.jobs.get(job) or {}) if req is not None else None
        if not entry:
            return None
        if entry.get("log_tail"):
            return str(entry["log_tail"])[-max_bytes:]
        log_path = entry.get("local_log") or entry.get("log")
        if log_path and Path(str(log_path)).is_file():
            with contextlib.suppress(OSError):
                return Path(str(log_path)).read_text(encoding="utf-8", errors="replace")[-max_bytes:]
        return None

    def stop_jobs(
        self,
        req_id: int,
        job_ids: Sequence[str] = (),
        *,
        stop_admission: bool = True,
        kill_running: bool = True,
        root: Path | None = None,
        sock_path: Path | None = None,
    ) -> dict:
        with self._lock:
            req = self._requests.get(int(req_id))
        if req is not None:
            req.stop_jobs(job_ids, stop_admission=stop_admission, kill_running=kill_running)
        return {"stopped": list(job_ids), "id": int(req_id)}

    def follow_wait(
        self,
        req_id: int,
        *,
        on_line: Callable[[str], None] | None = None,
        on_event: Callable[[dict], None] | None = None,
        on_poll: Callable[[], bool] | None = None,
        root: Path | None = None,
        sock_path: Path | None = None,
        cancel_on_signal: bool = True,
        poll_interval: float = 0.05,
    ):
        import sdscheduler_client as sds

        with self._lock:
            req = self._requests.get(int(req_id))
        if req is None:
            raise sds.SchedulerError(f"unknown stand-in request {req_id}")

        outcome = sds.WaitOutcome(request_id=req.req_id, state="unknown", verdict={})
        signalled: list[int] = []
        previous_handlers: dict[int, object] = {}

        def _on_signal(signum: int, _frame) -> None:
            if not signalled:
                signalled.append(signum)

        if cancel_on_signal:
            with contextlib.suppress(ValueError):
                for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                    previous_handlers[sig] = signal.signal(sig, _on_signal)

        try:
            wait_step = max(0.01, min(0.05, poll_interval))
            while True:
                if signalled:
                    outcome.signal_number = signalled[0]
                    self.cancel(req.req_id)
                elif on_poll is not None and not req.cancel_event.is_set():
                    if on_poll():
                        outcome.cancelled_by_poll = True
                        self.cancel(req.req_id)
                try:
                    raw_item = req.lines.get(timeout=wait_step)
                except queue.Empty:
                    if req.done_event.is_set() and req.lines.empty():
                        break
                    continue
                if raw_item is None:
                    break
                if isinstance(raw_item, dict):
                    event_msg = raw_item
                    line = str(raw_item.get("line", ""))
                else:
                    event_msg = None
                    line = str(raw_item)
                if line:
                    outcome.lines.append(line)
                    m_fail = sds._FAILED_EXIT_RE.match(line)
                    if m_fail:
                        outcome.failed_exits[m_fail.group(1)] = int(m_fail.group(2))
                    else:
                        m_fin = sds._FINISHED_RE.match(line)
                        if m_fin:
                            outcome.job_durations[m_fin.group(1)] = float(m_fin.group(2))
                        else:
                            m_start = sds._STARTING_RE.match(line)
                            if m_start:
                                outcome.job_runners[m_start.group(1)] = m_start.group(2)
                            else:
                                m_block = sds._BLOCKED_RE.match(line)
                                if m_block:
                                    outcome.blocked_reasons[m_block.group(1)] = m_block.group(2)
                    if on_line is not None:
                        on_line(line)
                if event_msg is not None and "event" in event_msg and on_event is not None:
                    on_event(event_msg)
            if req.thread is not None and req.thread.is_alive():
                req.thread.join(timeout=15.0)
            outcome.state = req.state
            outcome.verdict = {"done": True, "state": req.state}
            return outcome
        finally:
            for sig, handler in previous_handlers.items():
                with contextlib.suppress(ValueError, OSError):
                    signal.signal(sig, handler)

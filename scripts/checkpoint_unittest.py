#!/usr/bin/env python3
"""The Python test runner: one runner, whatever is observing it.

Every Python test job runs its modules through this script. What composes onto
it depends only on what the enclosing operation supplied, never on which
script was chosen: the gate-progress observer when the attempt has a trace.
Enabling it changes no discovery, order, fixture or exit status; that is what
`tests/vm/test_observed_gate_parity.py` holds it to.

Inside a module the runner keeps unittest's discovery order, and modules run
in the order their patterns were given. A module too long for one job is split
into shares: `--share MODULE:K/N` runs the K-th of N shares of that module's
tests, each test in the share a fixed hash of its id decides, so the N jobs
that run shares 1 to N together run every test once, on every machine alike,
and a test added to the module joins a share by itself. A module that fails to
load stays visible in every share; a share of a module that discovers no test
fails the run. `make tree-check` holds the jobs of a shared module to exactly
one of each share (`scripts/test_job_coverage.py`). A failed module never stops
the modules after it: a job reports every fault it met.

The runner owns what a test leaves behind. It is a child subreaper for its
whole run, so an orphan a test's process tree drops is re-parented to it, and
it reaps such an orphan as it exits. Each test runs with a temporary directory
of its own (`TMPDIR` and `tempfile.tempdir`) below the job's scratch
directory. When the test has ended — its tear-down and cleanups included —
every process it left running is killed and reaped, and the test fails as an
error naming how many it left and their executable names; then its temporary
directory is removed. Processes that existed before the test, and the
interpreter's own `multiprocessing` helpers, are not the test's. A module's
class and module fixtures are held to the same rule when the module ends.

The runner sets the world its tests run in, whoever started it (`enter_world`):
the job's file mask, search path, locale and time zone, and one fixed hash
seed. A test's result must not follow what differs between two runs of
one commit and nobody set, and the innermost place every Python test passes is
this program: the pool gives a job that world, but a run started by hand, by a
stage tool or by a wrapper nobody has written yet inherits its starter's.

A run that a signal cancels ends, whatever threads its tests left. unittest
stops at a cancellation or Ctrl+C without the interrupted test's tear-down or
cleanups, so a thread that only they would stop is still running, and the
interpreter's exit would wait for it for ever. The runner names such threads
and ends by the signal that cancelled it, as an interrupted run would have.
"""

import os
import sys

sys.dont_write_bytecode = True


# Must match test_job_runner.JOB_UMASK, sdscheduler/src/host.cpp, tests/vm/test_process_scope.py,
# and rust_test_runtime.world_environment; duplicated rather than imported because copied-runner
# fixtures run standalone and world setup precedes other imports.
WORLD_UMASK = 0o022
WORLD_ENVIRONMENT = {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                     "LANG": "C.UTF-8", "TZ": "UTC"}
# Python randomizes set/dict hash seeds per process unless PYTHONHASHSEED is set before interpreter
# startup, causing order-dependent test flakes.
HASH_SEED_ENV = "PYTHONHASHSEED"
# One more than the largest seed the interpreter takes.
HASH_SEED_COUNT = 1 << 32
# Fixed seed for deterministic runs across gates and flake hunts (not special, just constant so
# order-dependent bugs fail consistently). Never change it to make a test pass; callers only
# override PYTHONHASHSEED for manual debugging.
FIXED_HASH_SEED = 0
# What a runner that started itself again carries into that start, once.
WORLD_RESTART_ENV = "_SEEDDESK_TEST_WORLD_RESTART"


def hash_seed(environment) -> int:

    number = environment.get(HASH_SEED_ENV, "")
    if number.isascii() and number.isdigit() and int(number) < HASH_SEED_COUNT:
        return int(number)
    return FIXED_HASH_SEED


def world_environment(environment) -> dict[str, str]:
    """Normalize environment to declared PATH/LANG/TZ and PYTHONHASHSEED, stripping login LANGUAGE
    and LC_* overrides (retaining LC_ALL=C.UTF-8 as expected by Cargo's wrapper and Rust jobs).
    """

    world = {name: value for name, value in environment.items()
             if name != "LANGUAGE" and (not name.startswith("LC_")
                                        or name == "LC_ALL" and value == WORLD_ENVIRONMENT["LANG"])}
    world.update(WORLD_ENVIRONMENT)
    world[HASH_SEED_ENV] = str(hash_seed(environment))
    return world


def hash_seed_words(environment) -> str:

    seed = int(environment[HASH_SEED_ENV])
    origin = ("the one fixed seed of every run" if seed == FIXED_HASH_SEED
              else f"named by whoever started this run; every other run uses {FIXED_HASH_SEED}")
    return (f"Python hash seed {seed} ({origin}); {HASH_SEED_ENV}={seed} repeats this run's order of sets "
            "and dictionaries.")


def enter_world(script: str) -> None:
    """Set umask and ensure declared env/PYTHONHASHSEED before imports: if standalone and outside
    the world, re-exec once with WORLD_RESTART_ENV (refusing -E/-I or a second restart, as ignored
    PYTHONHASHSEED cannot be fixed). In-process callers (e.g. guest component runner) update env in
    place without re-execing, relying on the host's seed.
    """

    os.umask(WORLD_UMASK)
    restarted = os.environ.pop(WORLD_RESTART_ENV, None) is not None
    world = world_environment(os.environ)
    given = os.environ.get(HASH_SEED_ENV, "")
    # Whether this interpreter runs under the seed its environment names: it read
    # the name as it started, and it draws no seed exactly where the name is 0
    # (a name written into the environment later, or `-R`, leaves it drawing).
    named = (given.isascii() and given.isdigit() and int(given) < HASH_SEED_COUNT
             and not sys.flags.ignore_environment
             and bool(sys.flags.hash_randomization) == (int(given) != 0))
    if named and world == dict(os.environ):
        return
    own = bool(sys.executable) and any(os.path.realpath(argument) == os.path.realpath(script)
                                       for argument in sys.orig_argv[1:])
    if own and not restarted and not sys.flags.ignore_environment:
        # The same command line, word for word: whatever reads this process's
        # command sees one program, started once.
        os.execve(sys.executable, sys.orig_argv, {**world, WORLD_RESTART_ENV: "1"})
    if own and sys.flags.ignore_environment:
        refusal = (f"its interpreter was told to ignore its environment (-E or -I), so it ignores {HASH_SEED_ENV} "
                   "and orders sets by a seed nobody can name; start it without that option")
    elif own:
        refusal = ("it was started again in the declared world and is still outside it (an interpreter option "
                   "such as -R draws a hash seed whatever the environment names)")
    elif not named:
        refusal = (f"the program that runs it in its own process must start it with {HASH_SEED_ENV} naming a "
                   "number, which cannot be set once an interpreter runs")
    else:
        import time
        for name in tuple(os.environ):
            if name not in world:
                del os.environ[name]
        os.environ.update(world)
        time.tzset()
        return
    print(f"The Python test runner runs no test outside the declared world (file mask {WORLD_UMASK:03o}, "
          f"{', '.join(WORLD_ENVIRONMENT)} and a named hash seed): {refusal}.", file=sys.stderr, flush=True)
    raise SystemExit(2)


if __name__ == "__main__":
    enter_world(__file__)

import argparse
import hashlib
from collections import defaultdict
from contextlib import ExitStack
from fnmatch import fnmatchcase
import json
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
import time
import traceback
import unittest

from gate_test_progress import TestObserver, test_result_class
from only_suggestions import hints as only_hints
import job_trace
import host_storage
import process_scope
import python_test_cgroup
import persistent_test_filesystem as persistent_fs
import test_capabilities

# `gate_plan.STORE_ENVIRONMENT`, named here rather than imported so the
# fixtures that copy this runner alone keep working;
# tests/vm/test_test_job_runner.py holds the two names together.
PROOF_STORE_ENV = "SEEDDESK_PROOF_STORE"
# `component_store.STORE_ENVIRONMENT`, named here for the same reason.
COMPONENT_STORE_ENV = "SEEDDESK_COMPONENT_STORE"
COMPONENT_STORE_READ_ONLY_ENV = "SEEDDESK_COMPONENT_STORE_READ_ONLY"
# `app_location.HOST_REPOSITORIES_ENVIRONMENT`, named here for the same reason.
ASSET_REPOSITORIES_ENV = "SEEDDESK_APP_REPOSITORIES"
# Caller identity is pool admission
# context, not a fixture's identity. A fixture supplies its own when needed.
MUTATOR_BRANCH_ENV = "SEEDDESK_MUTATOR_BRANCH"
# The person's own agent provider state. A gate started from an agent's
# terminal inherits these; a test that points HOME at a temporary home would
# otherwise still read and write the person's real Claude or Codex
# profile through them. A test that needs one sets its own.
PROVIDER_STATE_ENV = ("CLAUDE_CONFIG_DIR", "CODEX_HOME")
# Git 2.47+ detaches background 'git maintenance run --auto' after writes, racing test teardown and
# LeftRunning checks. Prepend rather than replace GIT_CONFIG_PARAMETERS so caller params,
# GIT_CONFIG_COUNT, and -c flags keep precedence.
GIT_CONFIG_PARAMETERS_ENV = "GIT_CONFIG_PARAMETERS"
GIT_NO_BACKGROUND_MAINTENANCE = "'gc.auto=0' 'maintenance.auto=false'"


def disable_git_background_maintenance(environment) -> None:
    existing = environment.get(GIT_CONFIG_PARAMETERS_ENV, "").strip()
    if not existing:
        environment[GIT_CONFIG_PARAMETERS_ENV] = GIT_NO_BACKGROUND_MAINTENANCE
    elif (existing != GIT_NO_BACKGROUND_MAINTENANCE
          and not existing.startswith(f"{GIT_NO_BACKGROUND_MAINTENANCE} ")):
        environment[GIT_CONFIG_PARAMETERS_ENV] = f"{GIT_NO_BACKGROUND_MAINTENANCE} {existing}"
# `SEEDDESK_TEST_JOB_CGROUP`, set in sdscheduler/src/host.cpp, named here for the same reason.
TEST_CGROUP_ENV = "SEEDDESK_TEST_JOB_CGROUP"
# `test_job_runner.ONLY_ENVIRONMENT`: the tests a diagnosis (`make job
# ONLY=...`) narrows the job to, one per line: a module, a class or a test id.
ONLY_ENV = "SEEDDESK_TEST_JOB_ONLY"
# Matches test_job_runner.FOCUS_ENVIRONMENT (one test id/file per line for Flake Gate). Unlike ONLY,
# a focus matching no tests in the job runs the whole job because a changed shared helper may affect
# every test.
FOCUS_ENV = "SEEDDESK_TEST_JOB_FOCUS"
# Matches test_job_runner.SCRATCH_ENVIRONMENT (cleaned by job runner after the job). Per-test temp
# dirs sit directly under it with short names because tests size Unix socket paths against them.
SCRATCH_ENV = "SEEDDESK_JOB_SCRATCH_DIRECTORY"
# Sandboxes mount a fresh /dev (bwrap --dev /dev); product sandboxes and the Rust test seal do not
# bind scratch back (unlike tests/vm/sandbox_scratch.py, checked by
# scripts/scratch_hidden_check.py), so scratch under /dev vanishes inside them.
HIDDEN_SCRATCH_TREES = (Path("/dev"),)


def scratch_refusal(root: Path) -> str | None:
    resolved = root.resolve()
    for tree in HIDDEN_SCRATCH_TREES:
        if resolved == tree or tree in resolved.parents:
            return (f"This run's scratch directory {root} lies under {tree}, which tests replace with a fresh, "
                    f"empty {tree} in their own sandboxes, so their files there would vanish and the outcome would "
                    f"depend on where the scratch was put; use a TMPDIR under /tmp (as the gate does), for example "
                    f"one made by mktemp -d /tmp/xy-XXXXXX.")
    return None


class LeftRunning(Exception):
    """A test, or a module's fixtures, ended with processes still running."""


def leftover_message(subject: str, names: list[str]) -> str:
    count = len(names)
    return (f"{subject} left {count} process{'' if count == 1 else 'es'} running after it ended: "
            f"{', '.join(sorted(names))}")


def runner_helpers() -> set[int]:
    """The interpreter's own long-lived helper processes, which serve every
    test after the one that first needed them."""
    helpers = set()
    tracker = sys.modules.get("multiprocessing.resource_tracker")
    if tracker is not None:
        helpers.add(getattr(getattr(tracker, "_resource_tracker", None), "_pid", None))
    forkserver = sys.modules.get("multiprocessing.forkserver")
    if forkserver is not None:
        helpers.add(getattr(getattr(forkserver, "_forkserver", None), "_forkserver_pid", None))
    return {pid for pid in helpers if isinstance(pid, int)}


class TestOwnership:

    def __init__(self, root: Path):
        self.root = root
        self.created = 0
        self.children = None
        self.directory = None
        self.previous = None
        self.cgroup_scope = None

    def begin(self) -> None:
        self.children = process_scope.child_identities()
        # The shortest unique name: a number. Another runner may share the
        # scratch directory, so a name already taken is skipped.
        while True:
            self.created += 1
            directory = self.root / str(self.created)
            try:
                directory.mkdir(mode=0o700)
                break
            except FileExistsError:
                continue
        self.directory = directory
        self.previous = (tempfile.tempdir, os.environ.get("TMPDIR"))
        tempfile.tempdir = os.fspath(self.directory)
        os.environ["TMPDIR"] = os.fspath(self.directory)
        self.cgroup_scope = python_test_cgroup._test_scope()
        self.cgroup_scope.__enter__()

    def end(self, subject: str) -> list[str]:
        problems = []
        try:
            names = process_scope.retire_children(self.children, runner_helpers())
            if names:
                problems.append(leftover_message(subject, names))
        except Exception as error:
            problems.append(f"{subject} left processes the runner could not retire: {error!r}")
        finally:
            try:
                self.cgroup_scope.__exit__(None, None, None)
            except Exception as error:
                problems.append(f"{subject} left fixture cgroups the runner could not retire: {error!r}")
            self.cgroup_scope = None
            tempfile.tempdir, previous = self.previous
            if previous is None:
                os.environ.pop("TMPDIR", None)
            else:
                os.environ["TMPDIR"] = previous
        try:
            process_scope.remove_tree(self.directory)
        except OSError as error:
            problems.append(f"{subject} left its temporary directory unremovable: {error}")
        self.children = self.directory = self.previous = None
        return problems


def owned_result_class(base, ownership: TestOwnership):
    class Result(base):
        def addSkip(self, test, reason):
            if isinstance(test, DeclaredSkip):
                super().addSkip(test, reason)
            else:
                message = f"{test.id()} skipped outside {test_capabilities.POLICY_FILE}: {reason}"
                self.addError(test, (test_capabilities.CapabilityError,
                                    test_capabilities.CapabilityError(message), None))

        def startTest(self, test):
            ownership.begin()
            super().startTest(test)

        def stopTest(self, test):
            for problem in ownership.end(test.id()):
                self.addError(test, (LeftRunning, LeftRunning(problem), None))
            super().stopTest(test)

    return Result


class DeclaredSkip(unittest.TestCase):
    """Report a selected method without running its class/module fixtures."""

    def __init__(self, original, decision):
        super().__init__()
        self.original = original
        self.decision = decision

    def id(self):
        return self.original.id()

    def run(self, result=None):
        result.startTest(self)
        try:
            test_capabilities.report(f"harness:{self.id()}", self.decision)
            result.addSkip(self, f"missing capability {self.decision['capability']}: {self.decision['reason']}")
        finally:
            result.stopTest(self)
        return result


class OwnedModule(unittest.TestSuite):
    """One module's tests; its class and module fixtures answer for the
    processes they leave once its last tear-down has run."""

    def __init__(self, module: str, tests):
        super().__init__(tests)
        self.module = module

    def run(self, result, debug=False):
        before = process_scope.child_identities()
        super().run(result, debug)
        names = process_scope.retire_children(before, runner_helpers())
        if names:
            message = leftover_message(f"the fixtures of {self.module}", names)
            result.addError(unittest.suite._ErrorHolder(f"fixtures ({self.module})"),
                            (LeftRunning, LeftRunning(message), None))
        return result


def narrowed(cases_found: list[unittest.TestCase], only: list[str]) -> list[unittest.TestCase]:
    """The cases that are one of `only` or lie below one, and every module
    that failed to load, whose failure would otherwise go unseen."""
    return [case for case in cases_found
            if type(case).__name__ == "_FailedTest"
            or any(case.id() == entry or case.id().startswith(entry + ".") for entry in only)]


def cases(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from cases(item)
        else:
            yield item


def select_patterns(patterns: list[str]) -> list[str]:
    """Normalize names exactly like unittest's repeatable `-k` option."""
    return [pattern if "*" in pattern else f"*{pattern}*" for pattern in patterns]


def discover(start_directory: str, patterns: list[str],
             name_patterns: list[str] | None = None) -> list[unittest.TestCase]:
    """Every test each pattern selects, pattern by pattern, exactly as a lane
    run with that one pattern would discover them."""
    loader = unittest.defaultTestLoader
    previous = loader.testNamePatterns
    try:
        if name_patterns:
            # The loader matches full module/class/method names with
            # fnmatchcase and retains import failures regardless of the names.
            loader.testNamePatterns = select_patterns(name_patterns)
        return [
            case
            for pattern in dict.fromkeys(patterns)
            for case in cases(loader.discover(start_directory, pattern=pattern))
        ]
    finally:
        loader.testNamePatterns = previous


class ProcessCase(unittest.TestCase):

    def __init__(self, runner: Path, identity: str):
        super().__init__()
        self.runner = runner
        self.identity = identity
        self.module = identity.split(".", 1)[0]

    def id(self):
        return self.identity

    def runTest(self):
        completed = subprocess.run(["/usr/bin/python3", "-I", "-B", str(self.runner),
                                    "--case", self.identity], capture_output=True, text=True, check=False)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)


def discover_process(runner: Path, patterns: list[str]) -> list[unittest.TestCase]:
    command = ["/usr/bin/python3", "-I", "-B", str(runner), "--list"]
    for pattern in dict.fromkeys(patterns):
        command.extend(["--pattern", pattern])
    completed = subprocess.run(command, capture_output=True, text=True, check=True)
    identities = json.loads(completed.stdout)
    if (not isinstance(identities, list) or not identities
            or any(not isinstance(name, str) or not name for name in identities)
            or len(identities) != len(set(identities))):
        raise ValueError("the independent test process returned an invalid case inventory")
    return [ProcessCase(runner, name) for name in identities]


class ShareError(Exception):
    """A --share that cannot divide the discovered modules."""


SHARE = re.compile(r"(?P<module>[A-Za-z_][\w.]*):(?P<index>[1-9][0-9]*)/(?P<count>[1-9][0-9]*)\Z")


def share_of(identity: str, count: int) -> int:
    """The share, 1 to `count`, the test `identity` belongs to: a fixed hash of
    its id, the same on every machine, interpreter and run."""
    return int.from_bytes(hashlib.sha256(identity.encode("utf-8")).digest()[:8], "big") % count + 1


def parse_share(text: str) -> tuple[str, int, int]:
    match = SHARE.match(text)
    if match is None or int(match["index"]) > int(match["count"]) or int(match["count"]) < 2:
        raise ShareError(f"--share {text} is not MODULE:K/N with 1 <= K <= N and N >= 2")
    return match["module"], int(match["index"]), int(match["count"])


def failed_import_of(case) -> str:
    """The module a loader's failed-import stand-in reports: unittest names
    the stand-in's one method after the module that raised on import."""
    return getattr(case, "_testMethodName", "")


def shared(cases_found: list[unittest.TestCase], shares: list[str]) -> list[unittest.TestCase]:
    """Filter cases to the requested module shares (--share); unsharded modules run in full, and
    failed-import modules are included in every share so each reports the import traceback while
    running its other modules.
    """
    chosen: dict[str, tuple[int, int]] = {}
    for text in shares:
        module, index, count = parse_share(text)
        if module in chosen:
            raise ShareError(f"the job names more than one share of {module}")
        if not any(failed_import_of(case) == module if type(case).__name__ == "_FailedTest"
                   else case_module(case) == module for case in cases_found):
            raise ShareError(f"--share {text} names a module whose tests this job does not discover")
        chosen[module] = (index, count)

    def kept(case) -> bool:
        if type(case).__name__ == "_FailedTest":
            return True
        share = chosen.get(case_module(case))
        return share is None or share_of(case.id(), share[1]) == share[0]

    return [case for case in cases_found if kept(case)]


def case_module(case):
    return case.module if isinstance(case, ProcessCase) else type(case).__module__


def print_aggregate_summary(totals: dict[str, int], elapsed: float, failed: bool) -> None:
    """Summarize only this invocation's module results, never child output."""
    count = totals.get("testsRun", 0)
    print(f"\nRan {count} test{'' if count == 1 else 's'} in {elapsed:.3f}s\n", file=sys.stderr)
    details = []
    for field, label in (("failures", "failures"), ("errors", "errors"), ("skipped", "skipped"),
                         ("expectedFailures", "expected failures"),
                         ("unexpectedSuccesses", "unexpected successes")):
        if totals.get(field, 0):
            details.append(f"{label}={totals[field]}")
    status = "FAILED" if failed else "OK"
    print(status + (f" ({', '.join(details)})" if details else ""), file=sys.stderr, flush=True)


def run(start_directory: str, patterns: list[str], only: list[str], observer: TestObserver,
        root: Path, policy=None, capabilities=None, process_runner=None, focus: list[str] | None = None,
        name_patterns: list[str] | None = None, aggregate_summary: bool = False,
        shares: list[str] | None = None) -> int:
    if policy is None:
        from app_test_capabilities import runtime_policy
        policy = runtime_policy(test_capabilities.ROOT, Path(start_directory))
    modules = defaultdict(list)
    with test_capabilities.fixture_identities_only():
        if process_runner is None:
            discovered = discover(start_directory, patterns, name_patterns)
        else:
            discovered = discover_process(process_runner, patterns)
            if name_patterns:
                selected_names = select_patterns(name_patterns)
                discovered = [case for case in discovered
                              if any(fnmatchcase(case.id(), name) for name in selected_names)]
    if shares:
        try:
            discovered = shared(discovered, shares)
        except ShareError as error:
            print(error, file=sys.stderr)
            if aggregate_summary:
                print_aggregate_summary({}, 0.0, True)
            return 1
    if only:
        selected = narrowed(discovered, only)
        if not selected:
            print(f"ONLY={' '.join(only)} matched no test this job runs", file=sys.stderr)
            print(only_hints([case.id() for case in discovered], only, "."), file=sys.stderr)
            if aggregate_summary:
                print_aggregate_summary({}, 0.0, True)
            return 1
        discovered = selected
    if focus:
        focused = narrowed(discovered, focus)
        if focused:
            discovered = focused
        else:
            print(f"The focus {' '.join(focus)} names no test of this job, so every test of the job runs.",
                  flush=True)
    selected_modules = {case_module(case) for case in discovered}
    selected_declarations = [entry for entry in policy.skips if entry["runner"] == "python"
                             and entry["module"] in selected_modules]
    if capabilities is None:
        capabilities = test_capabilities.host_capabilities(
            policy=policy, needed={entry["capability"] for entry in selected_declarations}
        ) if selected_declarations else {}
    for case in discovered:
        module = case_module(case)
        decision = policy.decision("python", capabilities, module=module)
        modules[module].append(DeclaredSkip(case, decision) if decision else case)
    observer.call(job_trace.plan, [test.id() for tests in modules.values() for test in tests])
    result_class = owned_result_class(test_result_class(observer), TestOwnership(root))
    failed = False
    executed = 0
    totals = defaultdict(int)
    started = time.perf_counter() if aggregate_summary else None
    for module, tests in modules.items():
        with test_capabilities.fixture_identities_only():
            result = unittest.TextTestRunner(resultclass=result_class).run(OwnedModule(module, tests))
        if aggregate_summary:
            totals["testsRun"] += result.testsRun
            for field in ("failures", "errors", "skipped", "expectedFailures", "unexpectedSuccesses"):
                totals[field] += len(getattr(result, field))
        if getattr(result, "host_unusable", False):
            if aggregate_summary:
                print_aggregate_summary(totals, time.perf_counter() - started, True)
            return host_storage.HOST_UNAVAILABLE_STATUS
        if not result.wasSuccessful():
            failed = True
        executed += result.testsRun - len(result.skipped)
    if executed == 0:
        print("The Python job executed no test; all selected tests were skipped or the selection was empty.",
              file=sys.stderr)
        failed = True
    if aggregate_summary:
        print_aggregate_summary(totals, time.perf_counter() - started, failed)
    return 1 if failed else 0


def main() -> int:
    test_capabilities.initialize_reports()
    capabilities, condition = test_capabilities.consume_runner_context()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--start-directory", required=True)
    parser.add_argument("--process-runner", type=Path,
                        help="list and run independent component cases through their process interface")
    parser.add_argument("--pattern", action="append",
                        help="a module file pattern; repeat it to run several modules in one "
                             "lane, in the order given (default: test_*.py)")
    parser.add_argument("--name-pattern", action="append",
                        help="a case-sensitive test name filter, like unittest -k; repeat for OR "
                             "matching (substring unless the pattern contains '*')")
    parser.add_argument("--share", action="append", metavar="MODULE:K/N",
                        help="run only the K-th of N shares of MODULE's tests; repeat it for other modules")
    parser.add_argument("--aggregate-summary", action="store_true",
                        help="append one overall unittest summary across this runner's module results")
    args = parser.parse_args()
    # Strip store and host-repo env vars so tests and their subprocesses cannot write to the shared
    # proof/component stores or test the host's asset repositories instead of fixture ones.
    os.environ.pop(PROOF_STORE_ENV, None)
    os.environ.pop(COMPONENT_STORE_ENV, None)
    os.environ.pop(COMPONENT_STORE_READ_ONLY_ENV, None)
    os.environ.pop(ASSET_REPOSITORIES_ENV, None)
    # A fixture's stand-in host may number CPUs which this machine does not
    # have. Inheriting the outer chat would send its simulated compile jobs
    # through the real chat's bounded lane and pin them to those fake CPUs.
    os.environ.pop(MUTATOR_BRANCH_ENV, None)
    for name in PROVIDER_STATE_ENV:
        os.environ.pop(name, None)
    disable_git_background_maintenance(os.environ)
    # The runner alone keeps the admitted parent. Test bodies and children
    # inherit no root; the explicit fixture API issues only fresh owned children.
    cgroup_parent = os.environ.pop(TEST_CGROUP_ENV, None)
    # Integer text is not close authority: validate the runner's exact held
    # allocation inode first. Python test bodies and copied-runtime fixtures
    # inherit neither this root nor its location.
    filesystem_root = persistent_fs.consume_root(Path(__file__).resolve().parents[1], os.environ)
    if filesystem_root is not None:
        os.close(filesystem_root)
    only = [entry for entry in os.environ.pop(ONLY_ENV, "").splitlines() if entry.strip()]
    focus = [entry for entry in os.environ.pop(FOCUS_ENV, "").splitlines() if entry.strip()]
    observer = TestObserver()
    try:
        if condition:
            raise test_capabilities.CapabilityHostUnavailable(condition)
        with ExitStack() as lifetime:
            lifetime.enter_context(python_test_cgroup._runner(cgroup_parent))
            scratch = os.environ.get(SCRATCH_ENV)
            if scratch and Path(scratch).is_dir():
                root = Path(scratch)
            else:
                root = Path(tempfile.mkdtemp(prefix="p"))
                lifetime.callback(process_scope.remove_tree, root)
            refusal = scratch_refusal(root)
            if refusal is not None:
                print(refusal, file=sys.stderr)
                return 2
            lifetime.enter_context(process_scope.subreaper())
            before = process_scope.child_identities()
            lifetime.callback(lambda: process_scope.retire_children(before, runner_helpers()))
            lifetime.enter_context(process_scope.reaping_adopted_orphans())
            return run(args.start_directory, args.pattern or ["test_*.py"], only, observer, root,
                       capabilities=capabilities,
                       process_runner=args.process_runner.resolve() if args.process_runner else None,
                       focus=focus, name_patterns=args.name_pattern, aggregate_summary=args.aggregate_summary,
                       shares=args.share)
    except BaseException as error:
        if isinstance(error, test_capabilities.CapabilityHostUnavailable):
            print('SeedDesk host unusable: ' + str(error), file=sys.stderr)
            return 78
        if host_storage.storage_error(error):
            return host_storage.report(error)
        raise


def threads_left() -> list[str]:
    return sorted(thread.name for thread in threading.enumerate()
                  if thread is not threading.main_thread() and not thread.daemon and thread.is_alive())


def end_interrupted_run(error: BaseException) -> None:
    """unittest re-raises KeyboardInterrupt (Ctrl+C or CommandCancelled) without running
    tearDown/cleanups, leaving non-daemon threads that would hang interpreter exit forever. Report
    remaining threads and terminate with the interrupting signal if any exist.
    """
    names = threads_left()
    if not names:
        return
    number = getattr(error, "signal_number", 0) or (signal.SIGINT if isinstance(error, KeyboardInterrupt) else 0)
    cause = f"cancelled by signal {number}" if number else f"stopped by {type(error).__name__}"
    traceback.print_exception(error)
    print(f"LeftRunning: the run was {cause} while {len(names)} thread{'' if len(names) == 1 else 's'} "
          f"a test started still ran: {', '.join(names)}", file=sys.stderr, flush=True)
    sys.stdout.flush()
    if number:
        signal.signal(number, signal.SIG_DFL)
        signal.pthread_sigmask(signal.SIG_UNBLOCK, {number})
        os.kill(os.getpid(), number)
    os._exit(1)


if __name__ == "__main__":
    print(hash_seed_words(os.environ), file=sys.stderr, flush=True)
    try:
        status = main()
    except SystemExit:
        raise
    except BaseException as error:
        end_interrupted_run(error)
        raise
    if status == 1:
        print(hash_seed_words(os.environ), file=sys.stderr, flush=True)
    raise SystemExit(status)

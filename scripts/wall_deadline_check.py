"""No test loop fails because real time ran out: a `make tree-check` rule.

A test that polls in a loop and fails once the machine's clock passes a deadline lets
the machine's speed decide its outcome: on a busy enough machine the deadline passes
before a correct product gets there. `SupervisorTests.tick_until` in
`tests/vm/test_flake_hunt.py` ticked the flake hunt until a condition held or
`dilated(60)` real seconds had passed, and
`test_a_build_runs_first_and_a_failure_parks_its_job_and_queues_a_report` stood and
failed so on a build server at load 94 to 100. `make tree-check`, which runs first in every
gate, the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_wall_deadline_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test under `tests/` (`counted_wait_check.scanned` says which files), and in
the VM harness under `tests/vm/vm_acceptance/`, which host tests drive in process, a
`while` loop whose failure the real clock decides (`time.monotonic`, `time.time`,
`time.perf_counter`, `time.monotonic_ns`, `time.time_ns`):

* inside the loop (not in a nested function), an `if` whose condition reads that clock,
  itself or through a name the loop assigns from it (`remaining = deadline -
  time.monotonic()`), and whose body fails (`self.fail`, an `assert…` call or a `raise`),
  or an assertion whose arguments read it (`self.assertLess(time.monotonic(), deadline)`,
  `assert time.monotonic() < deadline`);
* or a loop whose own condition reads that clock, followed directly by such a failure
  (its `else`, or the statement after it);

In the harness also every `if` on its module's real clock that raises, in a loop or a
budget helper (`_remaining`): the audio actor's ten seconds per command ran out
mid-restore on a loaded server while `test_audio_actor` drove it, with no if in any test.
A harness that reads time through a clock its caller gives (`audio_relay.AudioClock`) is
not read as the real clock. Each without a comment carrying `wall deadline: <reason>` (a
reason is required) on the loop's or `if`'s first line or in the comment lines directly
above it. A file on the list `PENDING` may
keep that many such loops until they are converted; the list only shrinks: a file with
fewer is a finding of its own (lower its number, or take it off).

What to do instead
==================

Wait for the event itself (`directory_watch.wait_until(..., seconds=None)` on a process
ending or a directory changing, a descriptor becoming readable) and let the job's own
bound catch a real hang. Where a loop ticks a fixture, bound it on the fixture's own
clock (`SupervisorTests.tick_until`: `SUPERVISOR_PATIENCE` seconds of the stand-in
host's clock). Where nothing offers an event (a guest's console), say why with the mark.

What it cannot see
==================

It reads one loop at a time, by its shape. A deadline compared in a helper the loop
calls, a clock read into a name before the loop or through a second name, a clock
imported by name (`from time import monotonic`) or a clock module bound to another name,
or a bounded single wait (`select` with a timeout, `process.wait(timeout=)`) passes.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
import tokenize
from typing import Iterable, Mapping

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt, _own, scanned as _tests  # noqa: E402
from tree_check_rule import TreeCheckRule  # noqa: E402

MARKER = "wall deadline:"
CLOCKS = frozenset({"monotonic", "time", "perf_counter", "monotonic_ns", "time_ns"})
#: Loops a real-time deadline still decides, by file: they are to wait for their events
#: instead. Only shrinks.
PENDING: dict[str, int] = {
    # Harness budgets the real clock ends: each leaves by a clock its host test gives (as
    # vm_acceptance/audio_relay.AudioClock) or, where only a guest runs it, by its mark.
    "tests/vm/vm_acceptance/account_settings_probe.py": 4,
    "tests/vm/vm_acceptance/full_media_recording.py": 1,
    "tests/vm/vm_acceptance/network_fixture_service.py": 1,
    "tests/vm/vm_acceptance/network_shares_servers.py": 3,
    "tests/vm/vm_acceptance/printing_probe.py": 1,
    "tests/vm/vm_acceptance/repetition.py": 1,
    "tests/vm/vm_acceptance/sshfs_sftp.py": 6,
}
RULE = ("a test loop that fails once the real clock passes a deadline: on a busy enough machine a correct product "
        "fails it (tick_until in tests/vm/test_flake_hunt.py did); wait for the event itself and let the job's own "
        "bound catch a hang, bound a fixture's ticks on its own clock, or say why nothing offers an event with "
        f"`# {MARKER} <reason>` on the loop's first line or the comment lines directly above it")
STALE = ("PENDING in scripts/wall_deadline_check.py counts more real-time deadline loops in a file than it holds: "
         "lower the number, or take the file off")

__all__ = ["gone", "CLOCKS", "HARNESS", "MARKER", "PENDING", "RULE", "STALE", "deadline_loops", "findings", "scanned", "stale_findings",
           "tree_findings", "working_tree_findings"]


HARNESS = "tests/vm/vm_acceptance/"


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python test files under `tests/` (`counted_wait_check.scanned`), and the VM
    harness under `tests/vm/vm_acceptance/`, which host tests also drive in process."""
    paths = list(paths)
    tests = [path for path in _tests(paths) if path.startswith("tests/")]
    return [*tests, *(path for path in paths if path.startswith(HARNESS) and path.endswith(".py")
                      and path not in tests)]


def _reads_clock(node: ast.AST, clocked: frozenset[str] = frozenset()) -> bool:
    """Whether `node` reads the real clock, itself or through a name in `clocked`."""
    return any((isinstance(inner, ast.Call) and isinstance(inner.func, ast.Attribute) and inner.func.attr in CLOCKS
                and isinstance(inner.func.value, ast.Name) and inner.func.value.id == "time")
               or (isinstance(inner, ast.Name) and inner.id in clocked)
               for inner in ast.walk(node))


def _asserts_on_clock(node: ast.AST, clocked: frozenset[str]) -> bool:
    """Whether `node` is an assertion whose arguments read the real clock
    (`self.assertLess(time.monotonic(), deadline)`), which fails once time runs out."""
    return (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr.startswith("assert")
            and any(_reads_clock(argument, clocked) for argument in node.args)) \
        or (isinstance(node, ast.Assert) and _reads_clock(node.test, clocked))


def _clocked_names(body: list[ast.stmt]) -> frozenset[str]:
    """The names a loop's body assigns from an expression that reads the real clock
    (`remaining = deadline - time.monotonic()`), one level deep."""
    names = set()
    for node in _own(body):
        if isinstance(node, ast.Assign) and _reads_clock(node.value):
            targets = node.targets
        elif isinstance(node, (ast.AnnAssign, ast.AugAssign)) and node.value is not None and _reads_clock(node.value):
            targets = [node.target]
        else:
            continue
        names.update(target.id for target in targets if isinstance(target, ast.Name))
    return frozenset(names)


def _fails(statements: list[ast.stmt]) -> bool:
    for node in _own(statements):
        if isinstance(node, ast.Raise):
            return True
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) \
                and (node.func.attr == "fail" or node.func.attr.startswith("assert")):
            return True
    return False


def _blocks(tree: ast.AST) -> Iterable[list[ast.stmt]]:
    for node in ast.walk(tree):
        for field in ("body", "orelse", "finalbody", "handlers"):
            block = getattr(node, field, None)
            if isinstance(block, list) and block and isinstance(block[0], ast.stmt):
                yield block


def _budget_helpers(tree: ast.AST) -> set[int]:
    """In harness code: the lines of every `if` on the module's real clock, itself or
    through a name its function assigns from it, whose body raises: a budget the real
    clock ends, in a loop or a helper (`_remaining`)."""
    found = set()
    for function in ast.walk(tree):
        if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        clocked = _clocked_names(function.body)
        found.update(node.lineno for node in _own(function.body)
                     if isinstance(node, ast.If) and _reads_clock(node.test, clocked)
                     and any(isinstance(inner, ast.Raise) for inner in _own(node.body)))
    return found


def deadline_loops(source: str, path: str = "<test>") -> list[int]:
    """The first lines of the `while` loops in this source whose failure the real clock decides,
    and in harness code every budget the real clock ends (`_budget_helpers`)."""
    found = set()
    if path.startswith(HARNESS):
        found |= _budget_helpers(ast.parse(source, filename=path))
    for block in _blocks(ast.parse(source, filename=path)):
        for index, statement in enumerate(block):
            if not isinstance(statement, ast.While):
                continue
            clocked = _clocked_names(statement.body)
            inside = any((isinstance(node, ast.If) and _reads_clock(node.test, clocked) and _fails(node.body))
                         or _asserts_on_clock(node, clocked)
                         for node in _own(statement.body))
            after = _reads_clock(statement.test) and (_fails(statement.orelse) or _fails(block[index + 1:index + 2]))
            if inside or after:
                found.add(statement.lineno)
    return sorted(found)


def _unmarked(path: str, source: str) -> list[int]:
    marked, preamble = _comments(source, MARKER)
    return [line for line in deadline_loops(source, path) if not _exempt(line, marked, preamble)]


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    lines = _unmarked(path, source)
    if len(lines) <= PENDING.get(path, 0):
        return []
    text = source.splitlines()
    return [(f"{path}:{line}: {text[line - 1].strip()}", RULE) for line in lines]


def gone(paths: Iterable[str]) -> list[str]:
    """The files PENDING lists that are not among `paths`: they must leave the list, so a new
    file at that path inherits no allowance (the repository test holds the tree to it)."""
    present = set(scanned(list(paths)))
    return sorted(path for path in PENDING if path not in present)


def stale_findings(contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
    """Every file PENDING counts more loops for than it holds, as (path, finding, rule)."""
    stale = []
    for path, count in sorted(PENDING.items()):
        if path not in contents:
            continue  # A tree without the file (a gate fixture's) has nothing of it to convert.
        try:
            held = len(_unmarked(path, contents[path].decode("utf-8")))
        except (UnicodeDecodeError, SyntaxError, ValueError, tokenize.TokenError):
            continue  # Its own finding says so.
        if held < count:
            stale.append(("scripts/wall_deadline_check.py", f"PENDING[{path!r}]: {count}, holds {held}", STALE))
    return stale


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable="its loops cannot be checked", stale_findings=stale_findings,
    parallel=True, namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

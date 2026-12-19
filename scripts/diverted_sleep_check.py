"""No stand-in clock in a Python test ends every sleeper's sleep on one event: the check behind `make tree-check`.

A test that replaces an object's clock with a stand-in whose `sleep` waits for
an event (the host coming back, a gate opening) instead of for time means one
sleep: a reconnect wait, a retry wait. But a clock is shared by every task of
the object that holds it, and the stand-in serves whichever of them sleeps on
it. Which task gets there first, and whether the one meant gets there at all,
is decided by load and thread scheduling, not by the test's inputs. In the
scheduler's runtime tests, `lose_host` diverted the monitor's reconnect wait
to the host's return; the samples lane of the lost connection slept on the
same stand-in first, woke when the host came back and handed the monitor its
manual clock back, and the reconnect wait then needed manual time the test
never gave it: under load the runtime suite hung.

`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check (`scripts/test_jobs.py check`), so a new diverted
sleep fails every gate whatever its change makes pending.
`tests/vm/test_diverted_sleep_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files), an
`async def sleep(...)` (a method of a stand-in clock, or a function installed
as one) whose own body awaits a `.wait()` call (an event's, a condition's,
`asyncio.wait`), and does not name `current_task`.

What to do instead
==================

Name the sleeper the event is for: compare `asyncio.current_task()` with that
task (in `lose_host`, the monitor's own task) and let every other sleeper
sleep on the clock it replaced. A stand-in installed where only one task can
ever sleep on it says so where it stands: a comment carrying
`diverted sleep: exempt <reason>` (a reason is required) on the `async def`
line or in the comment lines directly above it.

What it cannot see
==================

It reads each `sleep` by its shape. It does not see a sleep that ends on a
bare future, a queue or a lock instead of a `.wait()` call, a stand-in whose
sleep has another name, nor whether naming `current_task` really picks the
right sleeper.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt, _own, scanned  # noqa: E402
import python_source  # noqa: E402
from tree_check_rule import TreeCheckRule  # noqa: E402

MARKER = "diverted sleep: exempt"
RULE = ("a stand-in clock's sleep that ends on an event serves every task sleeping on that clock, and load decides "
        "which one reaches it: compare asyncio.current_task() with the task it is for and let every other sleeper "
        f"sleep on the clock it replaced, or mark a clock only one task sleeps on with `# {MARKER} <reason>` on its "
        "`async def` line or the comment lines directly above it")


def _waits_for_an_event(sleep: ast.AsyncFunctionDef) -> bool:
    """Whether the body itself awaits a `.wait()` call: an event's, a condition's or `asyncio.wait`."""
    return any(isinstance(node, ast.Await) and any(
        isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and call.func.attr == "wait"
        for call in ast.walk(node.value)) for node in _own(sleep.body))


def _names_its_sleeper(sleep: ast.AsyncFunctionDef) -> bool:
    return any(isinstance(node, ast.Attribute) and node.attr == "current_task"
               or isinstance(node, ast.Name) and node.id == "current_task" for node in _own(sleep.body))


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "def sleep" not in source:
        return []
    tree = python_source.parse(source, filename=path)
    marked, preamble = _comments(source, MARKER)
    found = []
    for node in python_source.walk(tree):
        if not (isinstance(node, ast.AsyncFunctionDef) and node.name == "sleep"):
            continue
        if _waits_for_an_event(node) and not _names_its_sleeper(node) and not _exempt(node.lineno, marked, preamble):
            header = source.splitlines()[node.lineno - 1].strip()
            found.append((f"{path}:{node.lineno}: {header}", RULE))
    return sorted(found, key=lambda item: int(item[0].split(":")[1]))


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its sleeps cannot be checked", namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

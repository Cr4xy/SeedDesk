"""No Python test lets a wall-clock bound decide its outcome: a `make tree-check` rule.

A test in the scenario model is decided by its inputs and its manual clock. A wait bounded in wall
seconds (`asyncio.wait_for(…, 5)`) is decided by the machine instead: on a loaded machine the event
it waits for comes later, and the bound turns a slow start into a failure. On a build server at 99%
processor use, with five lane guests beside the gate, `py-scheduler-service` failed so twice: `test_capture_program_recovery_refusal_withholds_runtime_and_closes_authority` and
`test_release_control_file_changes_refresh_the_real_queued_command` waited 5 s for the service's
start to record its refusal, and the start took longer. Holding that step by an input until the
bound passed fails them the same way. The rule SeedDesk's maintainer set: load never fails a test. `make
tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`). `tests/vm/test_hang_guard_check.py` tests it and holds the
repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files), an asyncio wait with a wall-clock
bound: `asyncio.wait_for(…)` with a timeout that is not `None`, `asyncio.wait(…, timeout=…)` with one
that is not `None`, `asyncio.timeout(…)` or `asyncio.timeout_at(…)` with one that is not `None`,
unless a comment carrying `hang guard: <reason>` (a reason is required) stands on the call's first
line or in the comment lines directly above it.

What to do instead
==================

Wait for the event itself, and end at once when the task that should bring it about ends first: a
recorded fault, not a slow start. A bound that
only ends a hang decides nothing about speed: give it a value no load reaches and say so with the
mark. A latency claim is counted (steps, passes, round trips), never timed.

The waits that were in the tree when this check came are listed in `EXISTING` by test file and
function: none of them was seen to fail, and each is still to be moved onto an event or given its
reason. The list can only shrink: an entry that no longer names an unmarked bounded wait is itself
refused, so a repaired function leaves the list in the same change. A tree that does not hold an
entry's file (a fixture tree) is not judged by it; the rule's repository test refuses an entry
whose file left the repository.

The VM layer's fixed caps
=========================

The VM layer (`tests/vm/vm_transport.py`, `tests/vm/vm_acceptance/` and the other guest-polling
code `sleep_check.GUEST_POLLING` names, and the harness modules beside the tests) bounds its waits
by the current operation's budget, which `Deadline.after` makes generous under load.
`bounded_seconds(seconds, …)` caps a wait at the smaller of `seconds` and what is left of that
budget, so a fixed `seconds` there is a wall-clock bound load can cross while the operation still
has time: QMP's ten-second socket bound failed `vm-full-protocols` in the sixth full run at 185.7 s
of a 300 s wait, the monitor answering a screendump late on a loaded server. Outside the files
named `test_*.py`, the check refuses `bounded_seconds(…)` whose first argument is a number, an
upper-case constant or an attribute of `self`, unless the call is a pause (an argument of a
`sleep` call), a quiet window (`negative=True`), or carries the same `hang guard: <reason>` mark.
Make the cap generous (`host_pressure.dilated(…)`) or let the operation's budget bound the wait.

What it cannot see
==================

It reads the call's shape: a wait reached under another name (`from asyncio import wait_for`, a
helper that passes a bound on), a thread's `Event.wait(timeout)` or `Condition.wait_for(…,
timeout=…)`, and `subprocess` timeouts are not seen. In the VM layer it sees only
`bounded_seconds`. A fixed bound handed directly to a socket, a process wait, a `subprocess`
call or a `bounded_wait` frame in `tests/vm/vm_acceptance/`, the guest stage tool or the guest
programs beside them (`portal_client.py`, `interactive_input.py`) is `guest_bound_check`'s,
which refuses it where its running out may fail and honours no mark; one carried in a
lower-case variable, or standing in `vm_transport.py`, is seen by neither rule. It cannot check
the reason given.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
import counted_wait_check  # noqa: E402
from counted_wait_check import _comments, _exempt  # noqa: E402
from sleep_check import GUEST_POLLING  # noqa: E402
from tree_check_rule import FUNCTIONS as _FUNCTIONS, ExistingCheckRule, ast_parents, call_name as _name  # noqa: E402

MARKER = "hang guard:"
RULE = ("a wait with a wall-clock bound decides the test's outcome by the machine's load: wait for the event and "
        "end at once when the task that should bring it about ends first, or, for a bound that only ends a hang, "
        f"say so with `# {MARKER} <reason>` on the call's first line or the comment lines directly above it")
CAP_RULE = ("a fixed cap on a VM-layer wait is a wall-clock bound load can cross while the operation still has "
            "time: make it generous with `dilated(…)` or let the operation's budget bound the wait, or, for a bound "
            f"that only ends a hang, say so with `# {MARKER} <reason>` on the call's first line or the comment lines "
            "directly above it")
STALE = "an EXISTING entry that names no unmarked bounded wait any more: remove it from scripts/hang_guard_check.py"

#: The test functions that held unmarked bounded waits when this check came, as `path::qualified name`. Only shrinks.
EXISTING = frozenset()

__all__ = ["CAP_RULE", "EXISTING", "MARKER", "RULE", "STALE", "findings", "gone", "python_findings", "scanned", "stale_existing",
           "stale_findings", "tree_findings", "working_tree_contents", "working_tree_findings"]


def _bound(node: ast.Call) -> ast.AST | None:
    """The wall-clock bound of an asyncio wait, or None when it has none (or `None`)."""
    if not (isinstance(node.func, ast.Attribute) and isinstance(node.func.value, ast.Name)
            and node.func.value.id == "asyncio"):
        return None
    keyword = next((item.value for item in node.keywords if item.arg in ("timeout", "when")), None)
    if node.func.attr == "wait_for":
        bound = node.args[1] if len(node.args) > 1 else keyword
    elif node.func.attr == "wait":
        bound = keyword
    elif node.func.attr in ("timeout", "timeout_at"):
        bound = node.args[0] if node.args else keyword
    else:
        return None
    if bound is None or isinstance(bound, ast.Constant) and bound.value is None:
        return None
    return bound


def _waits(tree: ast.Module) -> list[tuple[str, ast.Call]]:
    """Every bounded asyncio wait with the qualified name of the function it stands in ('' at module level)."""
    found = []
    def visit(node: ast.AST, prefix: str, owner: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".", owner)
            elif isinstance(child, _FUNCTIONS):
                visit(child, prefix + child.name + ".", prefix + child.name)
            else:
                if isinstance(child, ast.Call) and _bound(child) is not None:
                    found.append((owner, child))
                visit(child, prefix, owner)
    visit(tree, "", "")
    return found


def scanned(paths: Iterable[str]) -> list[str]:
    """The files this check reads: the Python tests `counted_wait_check.scanned` names, and the VM layer's
    guest-polling code that one leaves out."""
    paths = list(paths)
    tests = set(counted_wait_check.scanned(paths))
    return [path for path in paths if path in tests or (path.endswith(".py") and path.startswith(GUEST_POLLING))]


def _fixed(node: ast.AST) -> bool:
    """Whether a cap is a fixed amount: a number, an upper-case constant or an attribute of `self`."""
    if isinstance(node, ast.Constant):
        return isinstance(node.value, (int, float)) and not isinstance(node.value, bool)
    if isinstance(node, ast.Name):
        return node.id.isupper()
    return isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == "self"


def _caps(tree: ast.Module) -> list[tuple[str, ast.Call]]:
    """Every `bounded_seconds` with a fixed cap that is no pause and no quiet window, with its function."""
    parents = ast_parents(tree)
    found = []
    def visit(node: ast.AST, prefix: str, owner: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".", owner)
            elif isinstance(child, _FUNCTIONS):
                visit(child, prefix + child.name + ".", prefix + child.name)
            else:
                if (isinstance(child, ast.Call) and _name(child.func) == "bounded_seconds" and child.args
                        and _fixed(child.args[0])
                        and not any(item.arg == "negative" for item in child.keywords)
                        and not (isinstance(parents.get(child), ast.Call) and _name(parents[child].func) == "sleep")):
                    found.append((owner, child))
                visit(child, prefix, owner)
    visit(tree, "", "")
    return found


def _harness(path: str) -> bool:
    """Whether the VM layer's cap rule reads `path`: everything this check reads but the test files."""
    return not Path(path).name.startswith("test_")


def _unmarked(path: str, source: str, *, kind: str | None = None) -> list[tuple[str, ast.Call]]:
    """The unmarked bounded waits (`kind` "wait"), fixed caps ("cap") or both (None) of one file."""
    tree = ast.parse(source, filename=path)
    marked, preamble = _comments(source, MARKER)
    found = []
    if kind in (None, "wait") and "asyncio" in source:
        found += _waits(tree)
    if kind in (None, "cap") and _harness(path) and "bounded_seconds" in source:
        found += _caps(tree)
    return [(owner, call) for owner, call in found if not _exempt(call.lineno, marked, preamble)]


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every unmarked bounded wait and fixed cap of one file outside `EXISTING`, as (finding, rule)."""
    if "asyncio" not in source and "bounded_seconds" not in source:
        return []
    lines = source.splitlines()
    return [(f"{path}:{call.lineno}: {lines[call.lineno - 1].strip()}", rule)
            for kind, rule in (("wait", RULE), ("cap", CAP_RULE))
            for owner, call in _unmarked(path, source, kind=kind) if f"{path}::{owner}" not in EXISTING]


_DRIVER = ExistingCheckRule(
    scanned, python_findings, _unmarked, unreadable="its waits cannot be checked", stale=STALE, namespace=globals(),
)
(findings, stale_existing, gone, stale_findings,
 tree_findings, working_tree_contents, working_tree_findings) = _DRIVER.existing_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

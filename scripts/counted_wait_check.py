"""No Python test waits by counting how often it looked: the check behind `make tree-check`.

A test that waits for something another thread or process does, by looking
again a fixed number of times, races that work. How many looks the work
needs depends on the machine's load and on thread scheduling, so the count
either runs out on a busy machine, and a correct product fails, or is so
large that a real stall takes minutes to report. Either way the test's
outcome depends on something other than its inputs and the manual clock.
`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check (`scripts/test_jobs.py check`), so a new counted
wait fails every gate whatever its change makes pending.
`tests/vm/test_counted_wait_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`scanned` says which files), a loop bounded by a number
whose body calls or awaits something and leaves early on a condition:

* `for … in range(N)` (or `range(start, N)`, `range(start, N, step)`) where N
  is a literal or a name (a named constant or a parameter such as `turns`),
  whose body contains a `break`, or a `return` or `yield` of its function;
* `while` on a counter: a condition that names a variable the body counts up
  or down (`+=`, `-=`), with such an early exit in its body.

A loop that leaves only by running out of iterations is a real number of
iterations and never refused, nor is one bounded by a collection's size
(`range(len(items))`) or by anything but a number.

What to do instead
==================

Wait for the event itself: the change notification of what is awaited (in
the scheduler's runtime tests, `until_announced`, which asks again only after
the Runtime announces a change), a future, a process ending, a descriptor
becoming readable. A real hang is then a stall, which the job's own bound
catches. Where the loop is a real number of attempts, or nothing announces
the change, it stays and says why where it stands: a comment carrying
`counted wait: exempt <reason>` (a reason is required) on the loop's first
line or in the comment lines directly above it.

What it cannot see
==================

It reads one loop at a time, by its shape. It does not see a wait counted in
a helper's recursion, in a comprehension, by `itertools.count` or a list's
length, nor a wall-clock deadline, nor a loop whose count lives in another
object (`while self.turns:`); it cannot tell a loop that waits from one that
searches a fixed number of candidates, which then carries an exemption.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
import python_source  # noqa: E402
from sleep_check import GUEST_POLLING  # noqa: E402
from tree_check_rule import (  # noqa: E402
    SCOPES as _SCOPES, TreeCheckRule, comment_marked, line_exempt as _exempt, own_body_nodes as _own, python_comments,
)

MARKER = "counted wait: exempt"
RULE = ("a loop bounded by a count that leaves early waits by counting how often it looked, which load decides: "
        "wait for the event itself (in the runtime tests, until_announced), or mark a real count with "
        f"`# {MARKER} <reason>` on its first line or the comment lines directly above it")

# Python test code: the VM and harness tests, and every tests directory or
# test_ module elsewhere.
TEST_ROOTS = ("tests/",)


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python test files of a listing: every `.py` file under `TEST_ROOTS`, in a
    `tests` directory, or named `test_*.py` outside `scripts/` (whose `test_*`
    modules are the gate's own tooling), apart from vendored `third-party/`
    sources and the guest-polling code the sleep check also leaves alone
    (`sleep_check.GUEST_POLLING`): a guest offers no event to wait on, and
    `tests/vm/test_scenario_bounds.py` holds those waits to derived bounds."""
    found = []
    for path in paths:
        if not path.endswith(".py") or path.startswith("third-party/") or "/third-party/" in path \
                or path.startswith(GUEST_POLLING):
            continue
        parts = path.split("/")
        if path.startswith(TEST_ROOTS) or "tests" in parts[:-1] \
                or (parts[-1].startswith("test_") and not path.startswith("scripts/")):
            found.append(path)
    return found


def _marked(comment: str, marker: str = MARKER) -> bool:
    return comment_marked(comment, marker)


def _comments(source: str, marker: str = MARKER) -> tuple[set[int], set[int]]:
    """The lines whose comment carries the exemption (`marker` and a reason), and the
    lines holding only a comment. scripts/diverted_sleep_check.py reads its own marker so."""
    return python_comments(source, marker)


def _leaves_early(loop: ast.For | ast.AsyncFor | ast.While) -> bool:
    """Whether the body breaks out of this loop, or returns or yields from its function."""
    exits = (ast.Return, ast.Yield, ast.YieldFrom)
    stack = [node for node in loop.body if not isinstance(node, _SCOPES)]
    while stack:
        node = stack.pop()
        if isinstance(node, (*exits, ast.Break)):
            return True
        if isinstance(node, (ast.For, ast.AsyncFor, ast.While)):
            # A break in an inner loop's body leaves that loop only; a return still leaves
            # this one, and its else clause's break leaves this one too.
            if any(isinstance(inner, exits) for inner in _own(node.body)):
                return True
            stack.extend(inner for inner in node.orelse if not isinstance(inner, _SCOPES))
            continue
        stack.extend(child for child in ast.iter_child_nodes(node) if not isinstance(child, _SCOPES))
    return False


def _acts(loop: ast.For | ast.AsyncFor | ast.While) -> bool:
    """Whether the body calls or awaits anything."""
    return any(isinstance(node, (ast.Call, ast.Await)) for node in _own(loop.body))


def _numeric_bound(node: ast.expr) -> bool:
    """A literal number, or a name or attribute standing for one."""
    if isinstance(node, ast.Constant):
        return isinstance(node.value, int) and not isinstance(node.value, bool)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return _numeric_bound(node.operand)
    if isinstance(node, ast.BinOp):
        return _numeric_bound(node.left) and _numeric_bound(node.right)
    return isinstance(node, (ast.Name, ast.Attribute))


def _data_uses(name: str, nodes: Iterable[ast.AST]) -> bool:
    """Whether `name` is read anywhere in these nodes except in an f-string or a
    comparison: a message, or "is this the last turn", is all a turn number is good
    for in a wait."""
    stack = list(nodes)
    while stack:
        node = stack.pop()
        if isinstance(node, (ast.JoinedStr, ast.Compare)):
            continue
        if isinstance(node, ast.Name) and node.id == name and isinstance(node.ctx, ast.Load):
            return True
        stack.extend(ast.iter_child_nodes(node))
    return False


def _counted_range(loop: ast.For | ast.AsyncFor) -> bool:
    """`for turn in range(N)` with N a number, where the turn is the same look again:
    its variable is unused, or used only in a message. A variable the body computes
    with (an index, a coordinate, a candidate) makes it a search, not a wait."""
    call = loop.iter
    if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == "range"
            and call.args and not call.keywords):
        return False
    bound = call.args[0] if len(call.args) == 1 else call.args[1]
    if not _numeric_bound(bound):
        return False
    if isinstance(loop.target, ast.Name):
        return not _data_uses(loop.target.id, loop.body)
    return False


def _counter_names(loop: ast.While) -> set[str]:
    """The names the body counts up or down by one, as a turn count."""
    return {node.target.id for node in _own(loop.body)
            if isinstance(node, ast.AugAssign) and isinstance(node.op, (ast.Add, ast.Sub))
            and isinstance(node.target, ast.Name) and isinstance(node.value, ast.Constant) and node.value.value == 1}


def _counted_while(loop: ast.While) -> bool:
    """`while turns < N:` (or `while turns:`) with the body counting turns by one and
    using the count for nothing else."""
    named = {node.id for node in ast.walk(loop.test) if isinstance(node, ast.Name)}
    # Counting stores to the counter; reading it anywhere but a message is data.
    return any(not _data_uses(counter, loop.body) for counter in _counter_names(loop) & named)


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "range(" not in source and "while" not in source:
        return []
    tree = python_source.parse(source, filename=path)
    marked, preamble = _comments(source)
    found = []
    for node in python_source.walk(tree):
        if isinstance(node, (ast.For, ast.AsyncFor)):
            counted = _counted_range(node)
        elif isinstance(node, ast.While):
            counted = _counted_while(node)
        else:
            continue
        if counted and _acts(node) and _leaves_early(node) and not _exempt(node.lineno, marked, preamble):
            header = source.splitlines()[node.lineno - 1].strip()
            found.append((f"{path}:{node.lineno}: {header}", RULE))
    return sorted(found, key=lambda item: int(item[0].split(":")[1]))


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its loops cannot be checked", parallel=True, namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

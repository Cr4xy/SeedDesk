"""No Python test waits for the object it tests to call a stand-in without saying why that call must come: a `make tree-check` rule.

Tests of the scheduler Runtime and its Worker service often put a function of their own in place of one of the
tested object's methods (`self.subject._producer_cleanup_eligibility = checked`) and let that function resolve a
future or set an event, which the test then awaits. Such a test waits for the object to make that call. Whether
and when it does depends on the object's own state, and its lanes run beside the test: it may have made the call
before the stand-in was in place, or have no reason to make it at all. Then the test stands still.
`RuntimeTests.cleanup_pass` waited so for the closure pass to check an allocation of a group. When a later gate's
own check had already authorized the old stage's cleanup and renewed the group, the group listed no allocation,
the pass checked nothing, and
`test_a_later_gate_waits_out_a_stage_no_worker_can_read_when_its_build_needs_other_outputs` stood still: once in
ten to thirty runs on a loaded build server, and in a landing candidate's runtime suite. The
helper now also ends its wait when the pass finds nothing to check.
`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`). `tests/vm/test_stand_in_wait_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files), a statement that puts a stand-in in place of an
attribute of the tested object, or of something reached through it: an assignment to `subject.NAME`,
`self.subject.NAME` or `self.subject.controller.NAME` (several at once count as one statement), a call
`setattr(<that object>, "NAME", F)`, or `mock.patch.object(<that object>, "NAME", F)` with F as its third argument,
`new=F` or `side_effect=F`. The stand-in F is a lambda, or a function the file defines under that name (the
nearest enclosing definition). It counts when its code resolves a waiter: it calls `….set_result(…)`,
`….set_exception(…)`, `….call_soon_threadsafe(…)` or `….set()` with no argument.

The sites that stood when the rule began are counted by file in `LISTED`. A listed file may hold fewer than
listed, and then the check asks for its count to be lowered (or its entry removed), so the list only shrinks; it
may never hold more, and a file not listed may hold none. A listed file that is gone must leave the list too; the
rule's own test holds the repository to that, because `make tree-check` also checks the small fixture trees tests
build, which hold none of the listed files.

What to do instead
==================

Wait for the state the call would leave, with the fixture's `until(lambda: …)`, which asks again at each change
the object announces. Where only the call can show what the test claims (a check that was made and declined),
let the stand-in end the wait on every outcome of the step it watches, make the test's own action cause that
step, and say why the step must come after the stand-in is in place: a comment carrying `stand-in wait: <reason>`
(a reason is required) on a line of the statement up to the end of the assignment or call that installs the
stand-in, or in the comment lines directly above the statement or that call. A marked site is not counted.

What it cannot see
==================

A stand-in on the tested object under another name (`restarted.prepare_assignment = …`), a stand-in defined in
another file, built by a call (`functools.partial`) or held in a variable first, a `Mock` that only records its
calls, a waiter resolved through another name (`resolve = done.set_result`) or in a function the stand-in calls,
and whether the reason given is true. Within a listed file it counts, it does not place: a site removed and
another added keeps the count, and passes.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Mapping

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt, scanned  # noqa: E402
from tree_check_rule import FUNCTIONS as _FUNCTIONS, ListedCheckRule, ast_parents as _parents, own_nodes as _own  # noqa: E402

MARKER = "stand-in wait:"
RESOLVERS = frozenset({"set_result", "set_exception", "call_soon_threadsafe"})
RULE = ("a test that waits for the object it tests to call a stand-in it put in place of one of that object's methods "
        "stands still whenever the object made the call before the stand-in was in place or has no reason to make it "
        "(RuntimeTests.cleanup_pass waited for a closure check of a group a waiting gate had already renewed, which "
        "listed nothing to check): wait for the state the call would leave with `until(lambda: …)`, or let the "
        "stand-in end the wait on every outcome of the step it watches and say why that step must come after it is "
        f"in place with `# {MARKER} <reason>` on the statement or the comment lines directly above it "
        "(scripts/stand_in_wait_check.py)")

__all__ = ["LISTED", "MARKER", "RULE", "findings", "gone", "listing", "scanned", "sites", "tree_findings",
           "working_tree_contents", "working_tree_findings"]

# Every unmarked stand-in wait in a Python test when the rule began, by file. Lower a count when a site is
# converted or marked, and remove the entry when none is left; never raise one or add a file.
LISTED: dict[str, int] = {}


def _statement(node: ast.AST, parents: Mapping[ast.AST, ast.AST]) -> ast.AST:
    while not isinstance(node, ast.stmt) and node in parents:
        node = parents[node]
    return node


def _reaches_subject(node: ast.AST, *, itself: bool) -> bool:
    """Whether an attribute or item chain names the tested object: `subject`, or an attribute `….subject`.

    With `itself`, the chain may be that object; otherwise it must reach something below it."""
    if not itself:
        if not isinstance(node, (ast.Attribute, ast.Subscript)):
            return False
        node = node.value
    while True:
        if isinstance(node, ast.Name):
            return node.id == "subject"
        if isinstance(node, ast.Attribute) and node.attr == "subject":
            return True
        if not isinstance(node, (ast.Attribute, ast.Subscript)):
            return False
        node = node.value


def _resolves(function: ast.AST) -> bool:
    """Whether a stand-in's code resolves a waiter: a future's result or exception, a call handed to a loop,
    or an event set."""
    for node in ast.walk(function):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            if node.func.attr in RESOLVERS:
                return True
            if node.func.attr == "set" and not node.args and not node.keywords:
                return True
    return False


def _installed(node: ast.AST) -> list[tuple[ast.expr, int]]:
    """The values a statement or call puts in place of an attribute of the tested object, with the line of each."""
    if isinstance(node, (ast.Assign, ast.AnnAssign)):
        targets = node.targets if isinstance(node, ast.Assign) else [node.target]
        pairs = []
        for target in targets:
            if isinstance(target, (ast.Tuple, ast.List)) and isinstance(node.value, (ast.Tuple, ast.List)) \
                    and len(target.elts) == len(node.value.elts):
                pairs.extend(zip(target.elts, node.value.elts))
            elif node.value is not None:
                pairs.append((target, node.value))
        return [(value, node.lineno) for target, value in pairs if _reaches_subject(target, itself=False)]
    if not isinstance(node, ast.Call):
        return []
    function = node.func
    if isinstance(function, ast.Name) and function.id == "setattr" and len(node.args) == 3:
        return [(node.args[2], node.lineno)] if _reaches_subject(node.args[0], itself=True) else []
    if isinstance(function, ast.Attribute) and function.attr == "object" and node.args \
            and (isinstance(function.value, ast.Name) and function.value.id == "patch"
                 or isinstance(function.value, ast.Attribute) and function.value.attr == "patch") \
            and _reaches_subject(node.args[0], itself=True):
        values = list(node.args[2:3]) + [keyword.value for keyword in node.keywords if keyword.arg in ("new", "side_effect")]
        return [(value, node.lineno) for value in values]
    return []


def _definition(name: str, at: ast.AST, parents: Mapping[ast.AST, ast.AST], tree: ast.Module) -> ast.AST | None:
    """The function a name installed at `at` stands for: defined in the nearest enclosing function, else the module."""
    scope = parents.get(at)
    while scope is not None:
        if isinstance(scope, _FUNCTIONS):
            found = [node for node in _own(scope) if isinstance(node, _FUNCTIONS) and node.name == name]
            if found:
                return found[-1]
        scope = parents.get(scope)
    found = [node for node in tree.body if isinstance(node, _FUNCTIONS) and node.name == name]
    return found[-1] if found else None


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Every unmarked stand-in wait of one file, as (line, the line's text), one per statement."""
    if "subject" not in source:
        return []
    tree = ast.parse(source, filename=path)
    parents = _parents(tree)
    marked, preamble = _comments(source, MARKER)
    lines = source.splitlines()
    found: dict[int, str] = {}
    for node in ast.walk(tree):
        for value, line in _installed(node):
            if isinstance(value, ast.Lambda):
                function = value
            elif isinstance(value, ast.Name):
                function = _definition(value.id, node, parents, tree)
            else:
                function = None
            if function is None or not _resolves(function):
                continue
            first = _statement(node, parents).lineno
            if marked.intersection(range(first, node.end_lineno + 1)) \
                    or _exempt(line, marked, preamble) or _exempt(first, marked, preamble):
                continue
            found[first] = lines[first - 1].strip()
    return sorted(found.items())


_DRIVER = ListedCheckRule(
    scanned, sites, rule=RULE, unreadable="its stand-in waits cannot be checked",
    count_label="unmarked stand-in waits", self_path="scripts/stand_in_wait_check.py", namespace=globals(),
)
(findings, tree_findings, gone, listing,
 working_tree_contents, working_tree_findings) = _DRIVER.listed_entry_points()
main = _DRIVER.main

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

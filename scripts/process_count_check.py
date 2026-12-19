"""No Python test reads a count every thread of the process moves without saying why it holds: a `make tree-check` rule.

The interpreter's allocated blocks (`sys.getallocatedblocks`), its frozen objects
(`gc.get_freeze_count`) and its collector's generation counts (`gc.get_count`,
`gc.get_stats`) belong to the whole process: any thread that allocates or frees an
object moves them, at any moment. A test that compares such a count with an exact
value, a difference or a margin depends on what other threads do meanwhile.
`CollectorTests.test_what_a_pass_leaves_alive_is_frozen_and_never_scanned_again`
failed so once ("977 not greater than or equal to 1000"): the collector counted what
a pass froze as the difference of two frozen counts, and another thread freed an
already frozen object in between. `make tree-check`, which runs first in every gate,
the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_process_count_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`scanned` says which files), a call of `sys.getallocatedblocks`,
`gc.get_freeze_count`, `gc.get_count` or `gc.get_stats`.

What to do instead
==================

Give the code under test the count as an input and set it in the test
(an argument of the collector), or observe the
object itself (whether `gc.get_objects()` lists it). A read whose use no other
thread can move says why where it stands: a comment carrying `process-wide count:
<reason>` (a reason is required) on its first line or in the comment lines directly
above it, for example a frozen count that is zero right after `gc.unfreeze()`, which
frees cannot raise.

What it cannot see
==================

It reads names: the functions reached under another name, or a count read through
a helper outside the tests, pass. It cannot check that the reason given is true.
"""

from __future__ import annotations

import ast
from typing import Iterable

from tree_check_rule import TreeCheckRule, comment_marked, line_exempt, python_comments

MARKER = "process-wide count:"
COUNTS = {("sys", "getallocatedblocks"), ("gc", "get_freeze_count"), ("gc", "get_count"), ("gc", "get_stats")}
RULE = ("a test that reads a count of the whole process (`sys.getallocatedblocks`, `gc.get_freeze_count`, `gc.get_count`, "
        "`gc.get_stats`): every thread that allocates or frees moves it at any moment, so an exact value, a difference "
        "or a margin of it follows what other threads do; give the code under test the count as an input, or observe "
        f"the object itself, or say why no other thread can move this use with `# {MARKER} <reason>` on its first line "
        "or the comment lines directly above it")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python files under `tests/`."""
    return [path for path in paths if path.startswith("tests/") and path.endswith(".py")]


def _marked(comment: str) -> bool:
    return comment_marked(comment, MARKER)


def _reads(tree: ast.AST) -> set[int]:
    lines = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and isinstance(node.func.value, ast.Name) \
                and (node.func.value.id, node.func.attr) in COUNTS:
            lines.add(node.lineno)
    return lines


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every unmarked read of a process-wide count in one source, as (finding, rule)."""
    lines = source.splitlines()
    read = sorted(_reads(ast.parse(source, filename=path)))
    marked, preamble = python_comments(source, MARKER)
    return [(f"{path}:{line}: {lines[line - 1].strip()}", RULE)
            for line in read if not line_exempt(line, marked, preamble)]


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its code cannot be checked", parallel=True, namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

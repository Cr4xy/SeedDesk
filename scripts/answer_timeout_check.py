"""No program bounds a peer's answer by a short wall-clock timeout without saying why.

A local peer that will never answer says so by an event: its end of the
connection closes (a read meets EOF or a reset), or its process ends (a pidfd
turns readable). A short socket timeout on its answer lets the host's load
decide instead: the retained executor gave an original parent one second to
answer an exchange, and the original answers after its durable journal save,
so on a loaded disk the exchange ended as `TimeoutError('timed out')`
(`test_scheduler_manual.RetainedHostTests.test_worker_and_original_exchange_
real_frames_and_the_same_lease_without_reforking`, in a loaded run of
py-test-job-gate). `scheduler_retained_executor.await_answer` is the wait that
ends on those events; a bound remains there only as a stall detector of
`ANSWER_STALL_SECONDS`, which fails loudly.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake
hunt, runs this check (`scripts/test_jobs.py check`), so a new short timeout
fails every gate whatever its change makes pending.
`tests/vm/test_answer_timeout_check.py` tests it and holds the repository to it.

What it refuses
===============

In a program under `scripts/` or `tools/` (not a test module), a call
`<socket>.settimeout(<seconds>)` whose seconds are a number below
`MINIMUM_SECONDS` (60) and above 0, written out or as a name the file assigns
that number once at module level (arithmetic of such numbers included), without
a comment carrying `answer timeout: exempt <reason>` (a reason is required) on
that line, in the comment lines directly above it, or on its function's `def`
line. `settimeout(0)` (non-blocking) and `settimeout(None)` wait for nothing.

What to do instead
==================

Wait for the answer until an event says none will come, as `await_answer`
does, and keep a bound of at least `MINIMUM_SECONDS` only to detect a stall,
which is then an error of its own and never a quiet retry. Wait for one peer on
a thread of its own, or among others in one poll, so that one which stalls holds
no other. Where wall time really is all there is, say why in the marker: a
remote machine that vanishes sends no end, or the loop only decides how often
it looks at its own stop.

The timeouts that were in the tree when this check came are listed in
`EXISTING`: none of them was seen to fail, and each is still to be given its
reason or changed. The list can only shrink: an entry that no longer names a
finding is itself refused. A tree that does not hold an entry's file (a fixture
tree) is not judged by it; the rule's repository test refuses an entry whose
file left the repository.

What it cannot see
==================

It judges only numbers it can read in the file: a timeout passed in as an
argument, read from an attribute or computed by a call is not judged, nor a
deadline given to `select`, `poll`, `wait` or `create_connection`, nor whether
the reason given is right.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Iterable, Mapping

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import scanned as test_files  # noqa: E402
from tree_check_rule import (  # noqa: E402
    ExistingCheckRule, ast_number as _number, program_files, qualified_function_lines, unexplained_functions,
)

MARKER = "answer timeout: exempt"
MINIMUM_SECONDS = 60
RULE = ("a local peer that will never answer says so by an event (its end of the connection closes, its process "
        "ends), while a short wall-clock timeout lets load decide: wait until the answer or such an event, "
        "keep a bound of at least "
        f"{MINIMUM_SECONDS} s only as a stall detector that fails loudly, or say why wall time may decide here with "
        f"`# {MARKER} <reason>`")
SELF = "scripts/answer_timeout_check.py"
STALE = "no longer an unexplained short answer timeout: remove it from EXISTING in scripts/answer_timeout_check.py"

# Short timeouts in the tree when this check came, as `path::Qualified.function`. Only shrinks.
EXISTING = frozenset({
    "scripts/background_work.py::enroll",
    "scripts/dependency_security_attempt.py::_serve_connection_with_refusal",
    "scripts/generation_bundle_cleanup.py::broker_supports_lifetimes.query",
    "tools/fresh-install/fresh_install.py::Machine.qmp",
})


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python programs of a listing: `.py` files under `scripts/` or `tools/` that are not test modules, apart from this check."""
    return program_files(paths, SELF, test_files)


def _constants(tree: ast.Module) -> dict[str, float]:
    """The names the module assigns exactly once at its top level, to a number it can read."""
    assigned: dict[str, list[ast.expr | None]] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    assigned.setdefault(target.id, []).append(node.value)
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            assigned.setdefault(node.target.id, []).append(node.value)
    known: dict[str, float] = {}
    pending = {name: values[0] for name, values in assigned.items() if len(values) == 1 and values[0] is not None}
    changed = True
    while changed:
        changed = False
        for name, value in tuple(pending.items()):
            number = _number(value, known)
            if number is not None:
                known[name] = number
                del pending[name]
                changed = True
    return known


def _short(node: ast.AST, known: Mapping[str, float]) -> bool:
    if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "settimeout"
            and len(node.args) == 1 and not node.keywords):
        return False
    seconds = _number(node.args[0], known)
    return seconds is not None and 0 < seconds < MINIMUM_SECONDS


def _timeouts(tree: ast.Module) -> list[tuple[str, ast.AST, list[int]]]:
    """Every function setting a short timeout in its own body, with its qualified name and the lines doing so."""
    known = _constants(tree)
    return qualified_function_lines(tree, lambda item: _short(item, known))


def _unexplained(path: str, source: str) -> list[tuple[str, int]]:
    return unexplained_functions(path, source, _timeouts, MARKER)


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "settimeout" not in source:
        return []
    return [(f"{path}:{line}: {name}", RULE) for name, line in _unexplained(path, source)
            if f"{path}::{name}" not in EXISTING]


_DRIVER = ExistingCheckRule(
    scanned, python_findings, _unexplained, unreadable="its answer timeouts cannot be checked", stale=STALE,
    namespace=globals(),
)
(findings, stale_existing, gone, stale_findings,
 tree_findings, working_tree_contents, working_tree_findings) = _DRIVER.existing_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

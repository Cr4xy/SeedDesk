"""A test that builds a VM plan owns the forwarding-port lock it names: a `make tree-check` rule.

A VM plan names the lock its guest takes a forwarding-port slot in
(`vm_substrate.slot_layout`), and making that lock's folder is part of
building it. A guest the scheduler starts, from whatever copy of the source,
is handed the host's lock; anything
else derives the lock from the Git storage of the checkout it runs from
(`vm_acceptance.slot_locking.vm_slot_lock_path`). A test that builds a plan
starts no guest and is handed nothing, so without a lock of its own its
outcome depends on that checkout: in a chat's checkout the canonical Git
storage already holds the folder and the test passes; from a sealed copy of
the source, whose Git storage is read-only and holds none, it fails. That is
how `test_vm_interactive`'s plan test passed in every ordinary gate and failed
in the full run from a sealed capture of the commit. `make tree-check`, which
runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`); `tests/vm/test_vm_slot_lock_check.py` tests it
and holds the repository to it.

What it refuses
===============

In a test module (`scanned` says which files), a call that builds a VM plan or
its slot layout (`vm_substrate.build_plan`, `vm_substrate.slot_layout`,
`vm_substrate.main`, or `vm_substrate.py plan` or `slots` as a command line)
inside a function that names no lock of its own: neither
`VM_LOCK_PATH_ENV` nor `SEEDDESK_VALIDATION_VM_LOCK` appears in the function.

What to do instead
==================

Hand the plan a lock in the test's own temporary directory through
`vm_test.VM_LOCK_PATH_ENV`, as every guest the scheduler starts is handed one.
A plan the test stops before its slot layout carries
`# vm slot lock: exempt <why it never reaches the slot layout>` on the call's
line.

What it cannot see
==================

It reads calls as written, through the module name `vm_substrate`: a plan
built through another name for that module or its functions passes, and so
does a lock the function's caller owns.
"""

from __future__ import annotations

import ast
from pathlib import PurePosixPath
import re
from typing import Iterable

from tree_check_rule import TreeCheckRule

RULE = ("a test that builds a VM plan names the forwarding-port lock its guest would take, and without a lock of "
        "its own it derives that lock from the Git storage of the checkout it runs from, which a sealed copy of "
        "the source cannot write: hand the plan a lock in the test's own temporary directory through "
        "vm_test.VM_LOCK_PATH_ENV, or mark a plan that stops before its slot layout "
        "`# vm slot lock: exempt <reason>`")
#: What builds a plan or its slot layout, through the harness module's name.
PLAN = re.compile(r"\bvm_substrate\.(?:build_plan|slot_layout|main)\s*\("
                  r"|vm_substrate\.py['\"]?\s*,\s*['\"](?:plan|slots)['\"]")
#: What a function that owns its lock names.
OWNED = re.compile(r"\b(?:VM_LOCK_PATH_ENV|SEEDDESK_VALIDATION_VM_LOCK)\b")
EXEMPT = re.compile(r"#\s*vm slot lock:\s*exempt\s+\S")
#: This check's own tests, whose fixtures are the refused calls as text.
OWN_TESTS = "tests/vm/test_vm_slot_lock_check.py"


def scanned(paths: Iterable[str]) -> list[str]:
    """The test modules: every `test_*.py` below `tests/` but `OWN_TESTS`."""
    return [path for path in paths if path.startswith("tests/") and path.endswith(".py")
            and PurePosixPath(path).name.startswith("test_") and path != OWN_TESTS]


def _functions(tree: ast.AST) -> list[tuple[int, int]]:
    return [(node.lineno, node.end_lineno or node.lineno) for node in ast.walk(tree)
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))]


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every plan built in a test function that owns no lock, as (finding, rule)."""
    try:
        tree = ast.parse(source, filename=path)
    except SyntaxError as error:
        return [(f"{path}:{error.lineno}: is no Python a check can read ({error.msg})", "its plans cannot be checked")]
    lines = source.splitlines()
    functions = _functions(tree)
    found = []
    for match in PLAN.finditer(source):
        line = source.count("\n", 0, match.start()) + 1
        if EXEMPT.search(lines[line - 1]):
            continue
        # The outermost function: a test that owns the lock may build its plan in a helper inside it.
        enclosing = [(start, end) for start, end in functions if start <= line <= end]
        start, end = min(enclosing) if enclosing else (1, len(lines))
        if not OWNED.search("\n".join(lines[start - 1:end])):
            found.append((f"{path}:{line}: builds a VM plan without a slot lock of its own", RULE))
    return found


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its plans cannot be checked", parse_errors=(), parallel=True,
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

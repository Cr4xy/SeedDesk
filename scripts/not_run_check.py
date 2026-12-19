"""A gate job becomes "not run" only where its decision is recorded: the check behind `make tree-check`.

A full run of every job once lost 417 of its 544 jobs, each recorded as "not
run because the operation was cancelled", and no reason survived: one catch-all
in `FullRepositoryGate.run` gave every job still waiting that one sentence, over
whatever had decided it. A job that will not run now says who
decided it (the gate or the scheduler), which decision and why, at the place
the decision is made: `JobGate.mark_not_run` (`scripts/test_job_gate.py`) is the
only way a gate job's state becomes "not-run", and a summary refuses a not-run
job without that record.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake
hunt, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_not_run_check.py` tests it and holds the repository to it.

What it refuses
===============

In a gate's Python file (`GATE_FILES`), an assignment that writes the string
"not-run" into an attribute named `state` (`job.state = "not-run"`, a tuple
assignment that does so, or a conditional expression that can give it),
anywhere but inside a function named `mark_not_run`.

What to do instead
==================

Call `mark_not_run(job, by=..., source=..., reason=...)` of the gate where the
decision is made, naming who decided, which decision and why.

What it cannot see
==================

A state written through `setattr`, a dictionary, or a variable holding
"not-run", and files outside `GATE_FILES`.
"""

from __future__ import annotations

import ast
import sys
from typing import Iterable

from tree_check_rule import TreeCheckRule

#: The files whose jobs a gate reports: the gate, its dispatchers and the gates built on it.
GATE_FILES = frozenset({"scripts/test_job_gate.py", "scripts/flake_hunt.py",
                        "scripts/flake_gate.py", "scripts/asset_repository_build.py"})
OWNER = "mark_not_run"
RULE = ("a not-run job must say who decided it, which decision and why, where that decision is made: call the gate's "
        "mark_not_run(job, by=..., source=..., reason=...) instead of writing \"not-run\" into its state "
        "(a catch-all once gave 417 jobs of a full run one wrong reason)")


def scanned(paths: Iterable[str]) -> list[str]:
    """The files this rule reads."""
    return [path for path in paths if path in GATE_FILES]


def _gives_not_run(value: ast.AST) -> bool:
    return any(isinstance(node, ast.Constant) and node.value == "not-run" for node in ast.walk(value))


def _writes_not_run(target: ast.AST, value: ast.AST) -> bool:
    if isinstance(target, (ast.Tuple, ast.List)):
        if isinstance(value, (ast.Tuple, ast.List)) and len(value.elts) == len(target.elts):
            return any(_writes_not_run(left, right) for left, right in zip(target.elts, value.elts))
        return any(_writes_not_run(left, value) for left in target.elts)
    return isinstance(target, ast.Attribute) and target.attr == "state" and _gives_not_run(value)


def sites(source: str) -> list[int]:
    """The lines that write "not-run" into a `state` attribute outside `mark_not_run`."""
    tree = ast.parse(source)
    owned = {id(node) for function in ast.walk(tree)
             if isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)) and function.name == OWNER
             for node in ast.walk(function)}
    found = set()
    for node in ast.walk(tree):
        if id(node) in owned:
            continue
        if isinstance(node, ast.Assign) and any(_writes_not_run(target, node.value) for target in node.targets):
            found.add(node.lineno)
        elif isinstance(node, ast.AnnAssign) and node.value is not None and _writes_not_run(node.target, node.value):
            found.add(node.lineno)
    return sorted(found)


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    lines = source.splitlines()
    return [(f"{path}:{line}: {lines[line - 1].strip()}", RULE) for line in sites(source)]


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable="its not-run decisions cannot be checked",
    parse_errors=(SyntaxError, ValueError), namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

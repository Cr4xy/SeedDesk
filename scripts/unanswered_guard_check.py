"""Whether a guard's provider merely gave no answer is decided by the answer, never by the kind of guard: a `make
tree-check` rule.

A VM operation prepares its input (the point picker confirms the control), reads the guest again, and refuses when the
condition it requires (`requires=`) has changed. An application that misses the desktop's inventory window in that
read is reported unavailable with no nodes: it observed nothing, so the executor reads it again instead of refusing.
That decision once named the kinds of condition it applied to (ControlFlags, FieldValue, TextSelection, ModalState),
and each kind left out failed a case on a loaded machine: desktop.transfer-devices' text field,
desktop.sshfs-recovery's dialog state, and desktop.transfer-devices' Import press, whose resource and location
conditions failed a gate. `make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check (`scripts/test_jobs.py check`). `tests/vm/test_unanswered_guard_check.py` tests it and
holds the repository to it.

What it refuses
===============

In `tests/vm/vm_acceptance/operation_executor.py`, inside `_unanswered_providers` or `_provider_unanswered` (the
functions that decide whether a guard waits only on a silent provider): a type test, `type(x) is`, `is not`, `==`,
`!=`, `in` or `not in` and `isinstance(x, …)`, naming anything other than `AllOf` (to walk a conjunction) and
`ControlRef` (the kind of target a provider's answer is read for). A file without `_unanswered_providers` is refused
too: the decision moved, and this rule has to move with it.

What to do instead
==================

Decide from the observation: the condition is not known false, its target is a `ControlRef`, and that control's one
provider answered `unavailable` with no nodes. Whatever the condition reads of the control, a provider that observed
nothing hides no change.

What it cannot see
==================

It reads type tests in those two functions: a kind decided through a helper they call, an attribute or a lookup
table, and every other file.
"""

from __future__ import annotations

import ast
import sys
from typing import Iterable

from tree_check_rule import TreeCheckRule

FILES = ("tests/vm/vm_acceptance/operation_executor.py",)
DECIDERS = ("_unanswered_providers", "_provider_unanswered")
REQUIRED = "_unanswered_providers"
ALLOWED = frozenset({"AllOf", "ControlRef"})
RULE = ("whether a guard waits only on a provider that gave no answer is decided by that answer, never by the kind of "
        "condition: a provider reported unavailable with no nodes observed nothing, whatever the condition reads, and "
        "every kind once left out failed a VM case on a loaded machine; name only `AllOf` and `ControlRef` here")
MOVED = ("the decision whether a guard waits only on a silent provider has moved out of `_unanswered_providers`: move "
         "scripts/unanswered_guard_check.py with it")

__all__ = ["ALLOWED", "DECIDERS", "FILES", "RULE", "findings", "python_findings", "scanned", "tree_findings",
           "working_tree_findings"]


def scanned(paths: Iterable[str]) -> list[str]:
    """The files of a listing this check reads: the operation executor."""
    return [path for path in paths if path in FILES]


def _names(node: ast.AST) -> set[str]:
    """Every kind a type test's right-hand side names, as written."""
    if isinstance(node, ast.Name):
        return {node.id}
    if isinstance(node, ast.Attribute):
        return {node.attr}
    if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
        return set().union(*(_names(item) for item in node.elts)) if node.elts else set()
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        return _names(node.left) | _names(node.right)
    return {ast.unparse(node)}


def _is_type_call(node: ast.AST) -> bool:
    return (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "type"
            and len(node.args) == 1)


def _kinds_tested(function: ast.AST) -> list[tuple[int, set[str]]]:
    """Every type test in the function, with the kinds it names."""
    found = []
    for node in ast.walk(function):
        if isinstance(node, ast.Compare):
            sides = [node.left, *node.comparators]
            for operator, left, right in zip(node.ops, sides, sides[1:]):
                if not isinstance(operator, (ast.Is, ast.IsNot, ast.Eq, ast.NotEq, ast.In, ast.NotIn)):
                    continue
                if _is_type_call(left):
                    found.append((node.lineno, _names(right)))
                elif _is_type_call(right) and not isinstance(operator, (ast.In, ast.NotIn)):
                    found.append((node.lineno, _names(left)))
        elif (isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
              and node.func.id in ("isinstance", "issubclass") and len(node.args) == 2):
            found.append((node.lineno, _names(node.args[1])))
    return found


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every kind of condition the silent-provider decision names, as (finding, rule)."""
    lines = source.splitlines()
    tree = ast.parse(source, filename=path)
    functions = [node for node in ast.walk(tree)
                 if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in DECIDERS]
    if not any(function.name == REQUIRED for function in functions):
        return [(f"{path}: defines no {REQUIRED}", MOVED)]
    found = set()
    for function in functions:
        for line, kinds in _kinds_tested(function):
            if kinds - ALLOWED:
                found.add(line)
    return [(f"{path}:{line}: {lines[line - 1].strip()}", RULE) for line in sorted(found)]


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its silent-provider decision cannot be checked",
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

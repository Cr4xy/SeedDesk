"""A widget pick says why it ended, and lives as long as its caller's operation: a `make tree-check` rule.

The VM harness starts `seeddesk-wayland-probe --widget-pick` in the guest and reads what it leaves in its state
directory. The probe writes `finished` when it ends, and why beside it: the desktop's own reason in `cancelled` (its
`cancelled` event) or its own failure in `error`. vm-desktop-removable-media (item 45) read `finished` and `error` only,
so a pick refused by a desktop that had locked itself was reported as "the point picker ended before acquiring input"
with its reason unread. And the probe's own default bound, twenty seconds, once expired the moment a guest the host
had stopped for twenty seconds resumed; the caller's remaining deadline is what bounds it now (`--timeout-seconds`).
`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`); `tests/vm/test_widget_pick_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python file under `tests/` or `tools/`:

* a string that starts the probe's pick (it names the `wayland-probe` and `--widget-pick`) without passing the
  caller's bound (`--timeout-seconds`) in the same string: the probe would fall back to a fixed bound of its own;
* in a module that starts the pick or names its state directory (`PICK_STATES`), a function (or the module's top
  level) that names a state directory's `finished` record (`/finished` right after an
  f-string's computed directory, or ending a literal absolute path) without also naming its `cancelled` and `error`
  records the same way: whoever learns that the probe ended learns why only from those two. `vm_acceptance.interactive.pick_markers` names the three together, and
  `read_pick_outcome` reads them in one look.

There is no list of allowed sites and no exemption marker; docstrings are not read.

What it cannot see
==================

A record name built at run time (`"/" + name`), a probe started through a variable holding its arguments, and
programs a test writes as text for another interpreter to the extent their strings are not literals here. It reads
Python only: the Mutator's own VM controller (crates/seeddesk-mutator) is product code and is judged by its own tests.
"""

from __future__ import annotations

import ast
import re
from typing import Iterable

from tree_check_rule import TreeCheckRule, ast_docstrings as _docstrings, own_nodes

RULE_LIFETIME = ("a widget pick lives as long as the operation that started it: the probe is passed the caller's "
                 "remaining deadline (--timeout-seconds), never left to a fixed bound of its own "
                 "(scripts/widget_pick_check.py)")
RULE_REASON = ("a widget pick's `finished` record is read with the `cancelled` and `error` records that say why it "
               "ended (vm_acceptance.interactive.pick_markers and read_pick_outcome): a pick refused by the desktop "
               "otherwise fails with its reason unread (scripts/widget_pick_check.py)")
#: The state directories the harness and the interactive VM controller give the pick.
PICK_STATES = ("seeddesk-vm-inventory-pick", "seeddesk-vm-widget-pick")
_SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.Module)
#: A record named after a directory computed at run time (`f"{state}/finished"`)...
_AFTER_DIRECTORY = re.compile(r"^/(finished|cancelled|error)(?![\w.-])")
#: ...or at the end of a literal absolute path (`/run/user/1000/pick/finished`).
_IN_PATH = re.compile(r"(?:^|[\s'\"=])/(?:[^\s/'\"]+/)+(finished|cancelled|error)(?![\w.-])")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python files of the test trees and the tools, apart from vendored sources."""
    return [path for path in paths
            if path.endswith(".py") and path.startswith(("tests/", "tools/"))
            and "/third-party/" not in path and not path.startswith("third-party/")]


def _strings(tree: ast.AST, skip: set[int]):
    """Each string literal as (node, its literal text, the records it names): f-strings by their literal parts."""
    inside = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.JoinedStr):
            inside.update(id(part) for part in node.values)
    for node in ast.walk(tree):
        if id(node) in skip or id(node) in inside:
            continue
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            yield node, node.value, {match.group(1) for match in _IN_PATH.finditer(node.value)}
        elif isinstance(node, ast.JoinedStr):
            records, parts = set(), []
            for before, part in zip([None, *node.values], node.values):
                if isinstance(part, ast.Constant) and isinstance(part.value, str):
                    parts.append(part.value)
                    records.update(match.group(1) for match in _IN_PATH.finditer(part.value))
                    if isinstance(before, ast.FormattedValue):
                        records.update(match.group(1) for match in _AFTER_DIRECTORY.finditer(part.value))
            yield node, "\0".join(parts), records


def _scope_nodes(scope: ast.AST):
    """The nodes of `scope`'s own body, without those of the functions defined in it."""
    return own_nodes(scope, stop=_SCOPES)


def sites(source: str) -> list[tuple[int, str]]:
    """Each refused site of one file: (line, what it does)."""
    tree = ast.parse(source)
    skip = _docstrings(tree)
    found = []
    strings = list(_strings(tree, skip))
    records = {id(node): names for node, _text, names in strings}
    starts = [node for node, text, _names in strings if "--widget-pick" in text and "wayland-probe" in text]
    for node in starts:
        if "--timeout-seconds" not in next(text for held, text, _names in strings if held is node):
            found.append((node.lineno, "starts a widget pick without passing the caller's bound (--timeout-seconds)"))
    # Only the pick's own records are judged: a module that starts the pick or
    # names its state directory. Another probe may honestly keep a finished
    # marker with nothing beside it.
    if not starts and not any(directory in text for _node, text, _names in strings for directory in PICK_STATES):
        return sorted(set(found))
    for scope in ast.walk(tree):
        if not isinstance(scope, _SCOPES):
            continue
        named: dict[str, int] = {}
        for node in _scope_nodes(scope):
            for name in records.get(id(node), ()):
                named[name] = min(named.get(name, node.lineno), node.lineno)
        if "finished" in named and not {"cancelled", "error"} <= named.keys():
            missing = " and ".join(name for name in ("cancelled", "error") if name not in named)
            found.append((named["finished"], f"reads a pick's finished record without its {missing} record"))
    return sorted(set(found))


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    return [(f"{path}:{line}: {what}", RULE_LIFETIME if "--timeout-seconds" in what else RULE_REASON)
            for line, what in sites(source)]


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable="its widget picks cannot be checked", combined_error=True,
    precheck=lambda content: b"--widget-pick" in content or any(state.encode() in content for state in PICK_STATES),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

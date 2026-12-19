"""No VM launch wait demands the keyboard: a `make tree-check` rule.

A launch is its window. The desktop's own launches (menu, Meta+Q, Meta+A) get the keyboard whenever their window
arrives; a launch made at a program's request (Open terminal here, a file question, Settings opened by an app) gets
it only if its window arrives within `FOREGROUND_LAUNCH_MICROS` (crates/seeddesk-desktop/src/desktop/foreground.rs),
so a launch wait that also demands focus waits, on a loaded machine, for a focus nothing will bring.
vm-desktop-sshfs-recovery (item 47) did: its terminal opened about 20 seconds after Open terminal here, and
`NewApplication("seedterm", focused=True)` was looked at 994 times over 450 seconds. A case waits for the window
alone, then gives a window launched at a program's request the keyboard by a declared step
(`ensure(GiveKeyboard(window), WindowState(window, mapped=True, focused=True))`, or
`application_focus.focus_owned_window` where the code drives the guest itself), or observes the desktop handing its
own launch the keyboard (`await_keyboard_on_arrival`). `make tree-check`, which runs
first in every gate, the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`);
`tests/vm/test_launch_focus_check.py` tests it and holds the repository to it.

What it refuses
===============

In the harness's own Python (files under `tests/` and `tools/` that are not `test_*.py` unit tests):

* a `NewApplication(...)` call with a `focused=` keyword: a launch outcome demanding the keyboard;
* an `….await_instance(...)` call with a `focused=` keyword: a native launch watch demanding the keyboard;
* an `await_condition(...)` whose producer or predicate (positional or `observe=`/`accepts=`) reads a launch's `.candidates(...)` and whose predicate
  reads `.focused` (following a function of the same file passed by name): a wait for a new window that demands
  the keyboard in the same breath.

The first two no longer take the keyword, so such a call also fails where it runs; this rule says so before a VM
does.
There is no list of allowed sites and no exemption marker.

What it cannot see
==================

A demand written another way: a `WindowState(..., focused=True)` wait straight after a launch at a program's
request with no step giving the keyboard, or a candidates wait whose producer is built elsewhere. Those are read in
review; `GiveKeyboard` and `await_keyboard_on_arrival` are the declared forms.
"""

from __future__ import annotations

import ast
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule, call_name

RULE = ("a VM launch is waited for by its window alone; a launch made at a program's request gets the keyboard only "
        "if its window arrives within FOREGROUND_LAUNCH_MICROS (crates/seeddesk-desktop/src/desktop/foreground.rs), "
        "so it is given the keyboard by a declared step (GiveKeyboard), and the desktop's own launch is observed "
        "taking it (await_keyboard_on_arrival), never demanded of the launch wait (scripts/launch_focus_check.py)")
OUTCOME = "a launch outcome demands the keyboard (NewApplication(..., focused=...))"
WATCH = "a launch watch demands the keyboard (await_instance(..., focused=...))"
CANDIDATES = "a launch wait demands the keyboard (.focused over launch candidates)"


def scanned(paths: Iterable[str]) -> list[str]:
    """The harness's own Python under tests/ and tools/, without unit tests and vendored sources."""
    return [path for path in paths
            if path.endswith(".py") and path.startswith(("tests/", "tools/"))
            and not path.rsplit("/", 1)[-1].startswith("test_")
            and "/third-party/" not in path]


def _callee(node: ast.Call) -> str | None:
    return call_name(node.func) or None


def _functions(scope: ast.AST) -> dict[str, ast.AST]:
    """The functions defined directly in one scope (and in any scope, as a fallback), by name."""
    return {node.name: node for node in ast.walk(scope) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))}


def _reads(node: ast.AST, functions: Mapping[str, ast.AST], seen: frozenset = frozenset()) -> tuple[bool, bool]:
    """Whether `node` (following functions named in it) calls `.candidates(` and reads `.focused`."""
    candidates = focused = False
    for part in ast.walk(node):
        if isinstance(part, ast.Call) and isinstance(part.func, ast.Attribute) and part.func.attr == "candidates":
            candidates = True
        if isinstance(part, ast.Attribute) and part.attr == "focused" and isinstance(part.ctx, ast.Load):
            focused = True
        if isinstance(part, ast.Name) and part.id in functions and part.id not in seen:
            more = _reads(functions[part.id], functions, seen | {part.id})
            candidates, focused = candidates or more[0], focused or more[1]
    return candidates, focused


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    tree = ast.parse(source)
    found = []
    functions = _functions(tree)
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and _callee(node) == "await_condition":
            handed = dict(zip(("observe", "accepts"), node.args))
            handed.update((keyword.arg, keyword.value) for keyword in node.keywords
                          if keyword.arg in ("observe", "accepts"))
            produced = _reads(handed["observe"], functions) if "observe" in handed else (False, False)
            accepted = _reads(handed["accepts"], functions) if "accepts" in handed else (False, False)
            if (produced[0] or accepted[0]) and accepted[1]:
                found.append((node.lineno, CANDIDATES))
        if not isinstance(node, ast.Call) or not any(keyword.arg == "focused" for keyword in node.keywords):
            continue
        name = _callee(node)
        if name == "NewApplication":
            found.append((node.lineno, OUTCOME))
        elif name == "await_instance":
            found.append((node.lineno, WATCH))
    return [(f"{path}:{line}: {what}", RULE) for line, what in sorted(set(found))]


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable=RULE, combined_error=True, error_type_only=True,
    precheck=lambda content: b"focused" in content, namespace=globals(),
)


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused call in one file, as (finding, the rule it breaks)."""
    if path.rsplit("/", 1)[-1].startswith("test_"):
        return []
    return _DRIVER.findings(path, content)


tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

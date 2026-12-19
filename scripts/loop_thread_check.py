"""A test's event loop ends waiting for the threads it handed work to: a `make tree-check` rule.

`loop.close()` cancels no task and shuts the loop's default executor down without waiting for its threads, so work the
code under test handed to `to_thread` or `run_in_executor` goes on while the test's cleanups run. The capture
composition test removed its fixture's folder while the scheduler Runtime still minted a capture's cleanup spec into
it on such a thread ("Directory not empty: 'seeddesk'"); whether a test fails so is up to the host's scheduling of
threads. `asyncio.run`, `asyncio.Runner` and `IsolatedAsyncioTestCase` end a loop on the test's own thread waiting for
those threads; `LoopThread` (tests/vm/loop_thread.py) does the same for an in-process service's loop that must run on a
thread of its own while synchronous code under test waits for it. `make tree-check`, which runs first in every gate,
the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`); `tests/vm/test_loop_thread_check.py`
tests it and holds the repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files: the test trees and `test_*.py` outside `scripts/`):

* any use of a loop's `run_until_complete`: a loop run by hand is ended by hand, and `loop.close()` does not wait
  (the same defect on the test's own thread as on one of its own);
* any use of a loop's `run_forever`: a loop run until stopped is one another thread stops, a loop on a thread of its
  own, except in `LoopThread._run` of the module at `FIXTURE`;
* a thread started on `asyncio.run` (`threading.Thread(target=…)`, `Thread(group, target)`,
  `_thread.start_new_thread`, an executor's `submit`, a loop's `run_in_executor`): directly, through
  `functools.partial`, a lambda, or a function or method of the same module whose own body calls it, and a
  `threading.Thread` subclass whose `run` calls it. Such a loop does end waiting, but its thread is the test's to
  join and its in-process service is what LoopThread is for: one way to write it.

The fixture is told apart by where it is: the module at `FIXTURE`, and there only `LoopThread._run` may call
`run_forever`. There is no list of allowed sites and no exemption marker. Product code under `scripts/` is not read.

What it cannot see
==================

`asyncio.run` reached under another name (`from asyncio import run`, an alias of `asyncio`, `getattr`), a thread
started on a function of another module that calls it, and loops in programs a test writes as text for another
interpreter. `run_until_complete` and `run_forever` are refused by their attribute name, whatever reaches them. It
reads Python only.
"""

from __future__ import annotations

import ast
import os
import sys
from typing import Mapping

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from counted_wait_check import scanned  # noqa: E402,F401  (the files this rule reads)
from tree_check_rule import FUNCTIONS as _FUNCTIONS, TreeCheckRule, call_name as _name, own_nodes as _own_nodes  # noqa: E402

#: The module of `LoopThread`, whose `_run` runs its loop until `LoopThread.end` ends it as `asyncio.run` does.
FIXTURE = "tests/vm/loop_thread.py"
RULE = ("a test runs an event loop through asyncio.run, asyncio.Runner or IsolatedAsyncioTestCase on its own thread, "
        "or through tests/vm/loop_thread.py's LoopThread on a thread of its own: these end it waiting for the threads "
        "it handed work to; a loop run by hand (run_until_complete, run_forever) and closed by hand, or run on a thread "
        "started otherwise, leaves that work running while the test's cleanups run (scripts/loop_thread_check.py)")
BY_HAND = "runs an event loop by hand (run_until_complete), whose close does not wait for the threads it handed work to"
FOREVER = "runs an event loop until another thread stops it (run_forever), not through LoopThread"
STARTED = "starts a thread that runs an event loop (asyncio.run), not through LoopThread"
SUBCLASS = "a Thread subclass whose run runs an event loop (asyncio.run), not through LoopThread"


def _is_asyncio_run(node: ast.AST) -> bool:
    return isinstance(node, ast.Attribute) and node.attr == "run" and _name(node.value) == "asyncio"


def _calls_asyncio_run(body: ast.AST) -> bool:
    """Whether `body`, or its own body when it is a function, calls `asyncio.run`."""
    return any(isinstance(node, ast.Call) and _is_asyncio_run(node.func) for node in (body, *_own_nodes(body)))


def _runs_asyncio(target: ast.AST, functions: Mapping[str, list]) -> bool:
    """Whether a thread started on `target` runs `asyncio.run`: itself, through a partial, a lambda, or a function of
    the same module named by it."""
    if isinstance(target, ast.Call) and _name(target.func) == "partial" and target.args:
        return _runs_asyncio(target.args[0], functions)
    if _is_asyncio_run(target):
        return True
    if isinstance(target, ast.Lambda):
        return _calls_asyncio_run(target.body)
    if isinstance(target, (ast.Name, ast.Attribute)):
        return any(_calls_asyncio_run(function) for function in functions.get(_name(target), ()))
    return False


def _targets(call: ast.Call) -> list[ast.AST]:
    """What a call starts on another thread: a Thread's target, start_new_thread's function, an executor's submitted
    function, run_in_executor's function."""
    called = _name(call.func)
    targets = [keyword.value for keyword in call.keywords if keyword.arg in ("target", "fn")]
    if called == "start_new_thread" and call.args:
        targets.append(call.args[0])
    elif called == "Thread" and len(call.args) >= 2:
        targets.append(call.args[1])  # Thread(group, target, ...)
    elif called == "submit" and call.args:
        targets.append(call.args[0])
    elif called == "run_in_executor" and len(call.args) >= 2:
        targets.append(call.args[1])
    return targets if called in ("Thread", "start_new_thread", "submit", "run_in_executor") else []


def _fixture_run(tree: ast.Module) -> set[int]:
    """The ids of the nodes of `LoopThread._run`, where the fixture's module may call run_forever."""
    allowed = set()
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == "LoopThread":
            for method in node.body:
                if isinstance(method, _FUNCTIONS) and method.name == "_run":
                    allowed.update(id(inner) for inner in ast.walk(method))
    return allowed


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Each refused site of one file: (line, what it does)."""
    tree = ast.parse(source)
    functions = {}
    for node in ast.walk(tree):
        if isinstance(node, _FUNCTIONS):
            functions.setdefault(node.name, []).append(node)
    allowed = _fixture_run(tree) if path == FIXTURE else set()
    found = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Attribute) and node.attr == "run_until_complete":
            found.append((node.lineno, BY_HAND))
        elif isinstance(node, ast.Attribute) and node.attr == "run_forever" and id(node) not in allowed:
            found.append((node.lineno, FOREVER))
        elif isinstance(node, ast.Call) and any(_runs_asyncio(target, functions) for target in _targets(node)):
            found.append((node.lineno, STARTED))
        elif isinstance(node, ast.ClassDef) and any(_name(base) == "Thread" for base in node.bases):
            found.extend((method.lineno, SUBCLASS) for method in node.body
                         if isinstance(method, _FUNCTIONS) and method.name == "run" and _calls_asyncio_run(method))
    return sorted(set(found))


_DRIVER = TreeCheckRule(
    scanned, analyze=lambda path, source: [(f"{path}:{line}: {what}", RULE) for line, what in sites(path, source)],
    unreadable="its event loops cannot be checked", combined_error=True,
    precheck=lambda content: any(token in content for token in (b"run_forever", b"run_until_complete", b"asyncio.run")),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()
working_tree_contents = _DRIVER.working_tree_contents

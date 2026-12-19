"""A failed `pidfd_open` is read as "gone" only through `process_scope.pin_process`: a `make tree-check` rule.

`pidfd_open` says in more than one way that a number names no process to pin.
ESRCH when no task has the number; EINVAL, on kernels before 6.16, when no
thread-group leader has it, which is what a reaped process-group or session
leader leaves while members of its group or session still run; from 6.16
ESRCH for that and ENOENT for a thread's number. Code that caught only
`ProcessLookupError` met EINVAL on the guests' kernel 6.8: stage
supervision_restart passed every step and then failed in its final cleanup,
`process_scope._kill_tree` raising "OSError: [Errno 22] Invalid argument" for
a number its walk had read from a child list just before the parent reaped
that process. `process_scope.pin_process` raises `ProcessLookupError` for every
answer that means the process is not there, and nothing else. `make
tree-check`, which runs first in every gate, the Flake Gate and the flake hunt,
runs this check (`scripts/test_jobs.py check`);
`tests/vm/test_pidfd_pin_check.py` tests it and holds the repository to it.

What it refuses
===============

In every Python file (`scanned` says which), an `os.pidfd_open(...)` call (or
any `.pidfd_open(...)` or `pidfd_open(...)` call) inside the body of a `try`,
or of a `with contextlib.suppress(...)`, of the same function, when what
guards it reads a failure as an answer:

- a handler that names `ProcessLookupError`: it expects a vanishing process
  and knows only one of the kernel's answers for one;
- a handler that mentions `ESRCH`, for the same reason;
- a handler of `OSError` (or `EnvironmentError`, `IOError`, `Exception`,
  `BaseException`, or a bare `except`) whose body does not end by raising, or
  a `suppress` of one of those or of `ProcessLookupError`: it goes on past any
  failure, a gone process among them, and so cannot satisfy this rule by
  silencing more.

`process_scope.pin_process` itself is the one place that reads the kernel's
answers. The files the person's installed build owns (`root/`, `src/`), which
a lane cannot change, are listed in `LISTED` with how many such calls each
has: a listed file may have fewer, and then the check asks for its count to be
lowered (or the entry removed), so the list only shrinks; it may never have
more, and a file not listed may have none.

What to do instead
==================

Call `process_scope.pin_process(pid)` and catch `ProcessLookupError` from it.
A call that pins a process whose number cannot name anything else, such as a
child not yet waited for, says so on its line:
`# pidfd pin: exempt <why its number always names that process>`.

What it cannot see
==================

It reads calls as written: `pidfd_open` through another name, a guard in
another function (a caller's `try`), or code inside a string passes.
"""

from __future__ import annotations

import ast
import re
from typing import Iterable

from tree_check_rule import TreeCheckRule, call_name, shrinking_list_deficit

RULE = ("a failed pidfd_open is read as \"gone\" only through process_scope.pin_process: the kernel answers EINVAL "
        "(before 6.16) or ENOENT, not only ESRCH, for a number no process has, and a reaped group or session leader "
        "whose members run answers EINVAL on the guests' 6.8; call pin_process and catch ProcessLookupError, or mark "
        "a pin whose number cannot name anything else `# pidfd pin: exempt <reason>` (scripts/pidfd_pin_check.py)")
EXEMPT = re.compile(r"#\s*pidfd pin:\s*exempt\s+\S")
#: The one function that reads the kernel's answers itself.
HELPER = ("scripts/process_scope.py", "pin_process")
#: This check's own tests, whose fixtures are the refused calls as text.
OWN_TESTS = "tests/vm/test_pidfd_pin_check.py"
#: Exceptions that cover a failed pidfd_open's OSError.
COVERING = {"OSError", "EnvironmentError", "IOError", "Exception", "BaseException"}
# Every such call when the rule began in the files a lane cannot change, by file. Lower a count when a call
# goes through the privileged side's own copy of the helper, and remove the entry when none is left; never
# raise one or add a file.
LISTED: dict[str, int] = {
    "root/privileged_service/operations/dedicated_cores/engine.py": 2,
    "src/compositor/headless/printing_services.py": 1,
}


def scanned(paths: Iterable[str]) -> list[str]:
    """Every Python file but `OWN_TESTS`."""
    return [path for path in paths if path.endswith(".py") and path != OWN_TESTS]


def _names(node: ast.expr | None) -> set[str]:
    if node is None:
        return {"<bare>"}
    if isinstance(node, ast.Tuple):
        return set().union(*(_names(element) for element in node.elts))
    if isinstance(node, ast.Name):
        return {node.id}
    if isinstance(node, ast.Attribute):
        return {node.attr}
    return set()


def _mentions_esrch(body: list[ast.stmt]) -> bool:
    return any((isinstance(node, ast.Name) and node.id == "ESRCH")
               or (isinstance(node, ast.Attribute) and node.attr == "ESRCH")
               for statement in body for node in ast.walk(statement))


def _handler_reads_failure(handler: ast.ExceptHandler) -> str | None:
    """Why that handler reads a failed pidfd_open as an answer, or None."""
    caught = _names(handler.type)
    if "ProcessLookupError" in caught:
        return "catches ProcessLookupError"
    if _mentions_esrch(handler.body):
        return "tells ESRCH apart"
    if caught & (COVERING | {"<bare>"}) and not isinstance(handler.body[-1], ast.Raise):
        return f"goes on past {'/'.join(sorted(caught & (COVERING | {'<bare>'})))}"
    return None


def _suppression(item: ast.withitem) -> str | None:
    call = item.context_expr
    if not isinstance(call, ast.Call) or call_name(call.func) != "suppress":
        return None
    caught = set().union(*(_names(argument) for argument in call.args)) if call.args else set()
    covered = caught & (COVERING | {"ProcessLookupError"})
    return f"suppresses {'/'.join(sorted(covered))}" if covered else None


def _is_pidfd_open(node: ast.AST) -> bool:
    return isinstance(node, ast.Call) and call_name(node.func) == "pidfd_open"


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Every refused call, as (line, why), in line order."""
    tree = ast.parse(source, filename=path)
    lines = source.splitlines()
    found: list[tuple[int, str]] = []

    def visit(node: ast.AST, guards: tuple[str, ...], function: str | None) -> None:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            guards, function = (), node.name
        elif isinstance(node, (ast.Lambda, ast.ClassDef)):
            guards = ()
        if _is_pidfd_open(node) and guards and (path, function) != HELPER \
                and not EXEMPT.search(lines[node.lineno - 1]):
            found.append((node.lineno, guards[0]))
        if isinstance(node, (ast.Try, ast.TryStar)):
            reasons = tuple(reason for reason in map(_handler_reads_failure, node.handlers) if reason)
            for statement in node.body:
                visit(statement, reasons + guards, function)
            for part in (node.handlers, node.orelse, node.finalbody):
                for statement in part:
                    visit(statement, guards, function)
            return
        if isinstance(node, (ast.With, ast.AsyncWith)):
            reasons = tuple(reason for reason in map(_suppression, node.items) if reason)
            for item in node.items:
                visit(item, guards, function)
            for statement in node.body:
                visit(statement, reasons + guards, function)
            return
        for child in ast.iter_child_nodes(node):
            visit(child, guards, function)

    visit(tree, (), None)
    return sorted(found)


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused call in one file, as (finding, the rule it breaks), against its listed count."""
    allowed = LISTED.get(path, 0)
    if b"pidfd_open" not in content and not allowed:
        return []
    try:
        found = sites(path, content.decode("utf-8"))
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", "its pidfd_open calls cannot be checked")]
    except SyntaxError as error:
        return [(f"{path}:{error.lineno}: is no Python a check can read ({error.msg})",
                 "its pidfd_open calls cannot be checked")]
    if len(found) > allowed:
        return [(f"{path}:{line}: pidfd_open {why}", RULE) for line, why in found]
    if len(found) < allowed:
        return [shrinking_list_deficit(path, len(found), allowed, "such pidfd_open calls", "scripts/pidfd_pin_check.py")]
    return []


def gone(paths: Iterable[str]) -> list[str]:
    """Listed files that are not among `paths`. A tree without them is no finding of `tree_findings` (the small
    fixture trees tests build hold none); the repository's own test asks this of the working tree."""
    present = set(paths)
    return sorted(path for path in LISTED if path not in present)


_DRIVER = TreeCheckRule(scanned, findings=findings, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

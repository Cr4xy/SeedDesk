"""No command the harness hands a guest terminal carries a bound of its own: a `make tree-check` rule.

A command typed or submitted into a guest terminal, or a script written for one to run, goes on while the harness
does other steps and later waits for what the command leaves behind. A real-time bound inside it (`timeout`, a
counted loop) runs out on a loaded guest while the harness is still within its own budget, and the harness then
waits for an event that can no longer come. vm-mutator-window-control (item 48) typed `if timeout 90 sh -c '…
while test ! -e …exit; do …; done'; then touch …consumed && exit; fi`; the harness's own step before its
poke took 129 seconds, `timeout` ended the wait, and the harness waited 300 seconds for the receipt. The command
waits for its event alone; the harness owns the bound and the failure text, and its cleanup ends what is left.
`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`); `tests/vm/test_guest_wait_bound_check.py` tests it and holds the repository to it.

What it refuses
===============

In the harness's own Python (files under `tests/` and `tools/` that are not `test_*.py` unit tests), a bound of the
guest's own -- the `timeout` command with a duration (a number, `{…}` or `$…`), a `$(seq …)` loop, or a loop
counted in shell arithmetic (`$((n + 1))` with a `-lt`, `-le`, `-gt` or `-ge` test) -- in:

* the text handed to `type_text`, `type_terminal_command`, `submit_terminal_command`, `….submit_terminal`,
  `SubmitLine` or `EnterText`, or the `"text"` of a `{"operation": "type_text", …}` request, read from its string
  constants and the literal parts of its f-strings, and through a name assigned in the same function or module;
* a script written for the guest: a string, f-string or `+` of them whose text starts with `#!`; and what a call
  hands a function of the same file for a parameter that function splices into such a script (the input clients'
  `start(command)` launcher was one).

A pause that only paces a loop its event ends (`while test ! -e x; do …; done`) decides nothing and is not
refused. Neither is a bound in a command the harness runs over ssh and waits on itself: that bound is the
harness's own. There is no list of allowed sites and no exemption marker.

What it cannot see
==================

A command built elsewhere and passed in (a parameter of a function that types rather than writes a script, a
call's result, an attribute, a keyword argument to a typing call), a script whose `#!` line is joined on from
another string, a bound spelled through a variable (`$t`), and a loop counted by other means.
"""

from __future__ import annotations

import ast
import re
from typing import Iterable

from tree_check_rule import FUNCTIONS, TreeCheckRule, call_name, own_nodes

RULE = ("a command the harness types or submits into a guest terminal, or a script it writes for one, waits for its "
        "event alone: the harness owns the bound, and a bound of the guest's own runs out while the harness is "
        "still within its budget and leaves it waiting for what can no longer come (scripts/guest_wait_bound_check.py)")
TYPED = "a command typed into the guest carries a bound of its own"
SCRIPT = "a script written for the guest carries a bound of its own"
TYPING = {"type_text": 1, "type_terminal_command": 1, "submit_terminal_command": 1, "submit_terminal": 1,
          "SubmitLine": 1, "EnterText": 1}
_TIMEOUT = re.compile(r"(?<![\w.-])timeout\s+(?:-\S+\s+)*(?:\d|\{|\$)")
_SEQ = re.compile(r"\$\(\s*seq\b")
_COUNT = re.compile(r"\$\(\(\s*\w+\s*[+-]\s*1\s*\)\)")
_TEST = re.compile(r"\s-(?:lt|le|gt|ge)\s")


def scanned(paths: Iterable[str]) -> list[str]:
    """The harness's own Python under tests/ and tools/, without unit tests and vendored sources."""
    return [path for path in paths
            if path.endswith(".py") and path.startswith(("tests/", "tools/"))
            and not path.rsplit("/", 1)[-1].startswith("test_")
            and "/third-party/" not in path]


def bound(text: str) -> str | None:
    """The guest-side bound in one shell text, named, or None."""
    if _TIMEOUT.search(text):
        return "timeout"
    if _SEQ.search(text) or (_COUNT.search(text) and _TEST.search(text)):
        return "a counted loop"
    return None


def _literal(node: ast.AST) -> str:
    """The literal text of one string expression: constants, f-string parts (`{}` for each value), and `+`."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.JoinedStr):
        return "".join(part.value if isinstance(part, ast.Constant) and isinstance(part.value, str) else "{}"
                       for part in node.values)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return _literal(node.left) + _literal(node.right)
    return ""


def _assigned(scope: ast.AST) -> dict[str, list[ast.AST]]:
    """The values assigned to each plain name directly in one function or module body (not nested functions)."""
    found: dict[str, list[ast.AST]] = {}
    for node in own_nodes(scope, include_stop=False):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    found.setdefault(target.id, []).append(node.value)
    return found


def _text(node: ast.AST, names: dict[str, list[ast.AST]]) -> str:
    """The literal text of a command argument, following a name once to what this scope assigns it."""
    if isinstance(node, ast.Name):
        return "\n".join(_literal(value) for value in names.get(node.id, ()))
    return "\n".join(_literal(part) for part in ast.walk(node)
                     if isinstance(part, (ast.Constant, ast.JoinedStr)) and part is not None) or _literal(node)


def _typed_argument(node: ast.Call) -> ast.AST | None:
    index = TYPING.get(call_name(node.func))
    if index is not None and len(node.args) > index:
        return node.args[index]
    return None


def _typed_request(node: ast.Dict) -> ast.AST | None:
    keys = {key.value: value for key, value in zip(node.keys, node.values)
            if isinstance(key, ast.Constant) and isinstance(key.value, str)}
    operation = keys.get("operation")
    if isinstance(operation, ast.Constant) and operation.value == "type_text":
        return keys.get("text")
    return None


def _own_nodes(scope: ast.AST):
    """The nodes of one function or module body, not those of the functions defined inside it."""
    return own_nodes(scope, stop=FUNCTIONS, include_stop=False)


def _script(node: ast.AST) -> bool:
    return isinstance(node, (ast.Constant, ast.JoinedStr, ast.BinOp)) and _literal(node).startswith("#!")


def _script_writers(tree: ast.Module) -> dict[str, tuple[list[str], set[str]]]:
    """The functions of this file that write a `#!` script from a parameter: name -> (parameters, those spliced)."""
    writers = {}
    for function in ast.walk(tree):
        if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        parameters = [argument.arg for argument in function.args.posonlyargs + function.args.args]
        every = set(parameters) | {argument.arg for argument in function.args.kwonlyargs}
        spliced = {part.id for node in _own_nodes(function) if _script(node)
                   for part in ast.walk(node) if isinstance(part, ast.Name) and part.id in every}
        if spliced:
            writers[function.name] = (parameters, spliced)
    return writers


def _spliced_arguments(node: ast.Call, writers) -> list[ast.AST]:
    """What a call hands a script-writing function for the parameters it splices into its script."""
    name = node.func.id if isinstance(node.func, ast.Name) else None
    if name not in writers:
        return []
    parameters, spliced = writers[name]
    handed = [argument for index, argument in enumerate(node.args)
              if index < len(parameters) and parameters[index] in spliced]
    return handed + [keyword.value for keyword in node.keywords if keyword.arg in spliced]


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    tree = ast.parse(source)
    found = set()
    writers = _script_writers(tree)
    scopes = [tree] + [node for node in ast.walk(tree) if isinstance(node, FUNCTIONS)]
    module_names = _assigned(tree)
    for scope in scopes:
        names = {**module_names, **_assigned(scope)} if scope is not tree else module_names
        for node in _own_nodes(scope):
            argument = (_typed_argument(node) if isinstance(node, ast.Call)
                        else _typed_request(node) if isinstance(node, ast.Dict) else None)
            if argument is not None:
                what = bound(_text(argument, names))
                if what is not None:
                    found.add((node.lineno, f"{TYPED} ({what})"))
            if _script(node):
                what = bound(_literal(node))
                if what is not None:
                    found.add((node.lineno, f"{SCRIPT} ({what})"))
            if isinstance(node, ast.Call):
                for argument in _spliced_arguments(node, writers):
                    what = bound(_text(argument, names))
                    if what is not None:
                        found.add((node.lineno, f"{SCRIPT} ({what})"))
    return [(f"{path}:{line}: {what}", RULE) for line, what in sorted(found)]


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable=RULE, combined_error=True, error_type_only=True,
    namespace=globals(),
)


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused command or script in one file, as (finding, the rule it breaks)."""
    if path.rsplit("/", 1)[-1].startswith("test_"):
        return []
    return _DRIVER.findings(path, content)


tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

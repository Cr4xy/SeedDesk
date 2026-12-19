"""No Python test binds or connects an abstract unix socket by a name every process of its machine shares: a `make tree-check` rule.

Linux keeps abstract unix socket names (addresses that start with a NUL byte) in one namespace per network
namespace, so every process of a machine that has not unshared its network sees the same names, as a test run
under bwrap has not. Two runs of a test on one machine that bind or connect the same fixed abstract name collide:
one meets "Address already in use", or a client connects to the other run's listener. Such a test's outcome
depends on what other processes of its machine do, which no input and no manual clock of the test decides.
`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`). `tests/vm/test_machine_name_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files):

* a call `….bind(ADDRESS)`, `….connect(ADDRESS)` or `….connect_ex(ADDRESS)` whose address is a fixed string or bytes
  that starts with a NUL byte: an abstract socket name.

A value is fixed when it is a string or bytes literal, an f-string without a placeholder, `+` or `*` of fixed values
and integer literals, `bytes.fromhex(…)`, `bytes(…)` or `….encode(…)` of a fixed value, or a name or `self.`
attribute assigned a fixed value: a name in its own function, an enclosing function or at module level, a `self.`
attribute in any method of its class. One fixed assignment is enough; a parameter is not fixed.

The sites that stood when the rule began are counted by file in `LISTED`. A listed file may hold fewer than listed,
and then the check asks for its count to be lowered (or its entry removed), so the list only shrinks; it may never
hold more, and a file not listed may hold none. A listed file that is gone must leave the list too; the rule's own
test holds the repository to that.

What to do instead
==================

Give the test a token of its own (`secrets.token_hex(16)`) and build the abstract socket name from it. Where nothing
binds the name while another process could (a stand-in socket, or a value that is only compared), say so with a
comment carrying `machine name: <reason>` (a reason is required) on the call's first line or in the comment lines
directly above it.

What it cannot see
==================

A fixed address held under another name, passed through a helper or read from another file or a fixed configuration
file; a fixed TCP or UDP port; a fixed path outside the test's own folder; and whether the reason given is true.
Within a listed file it counts, it does not place: a site removed and another added keeps the count, and passes.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt, _own, scanned  # noqa: E402
from tree_check_rule import ListedCheckRule, call_name  # noqa: E402

MARKER = "machine name:"
RULE = ("a machine-wide abstract socket name made from a fixed value. Abstract socket names are shared by every "
        "process of the machine, so another run of this test on the same machine takes the same name and meets "
        "\"Address already in use\" or connects to the other run's listener. Build the name from a fresh per-test "
        "token (`secrets.token_hex(16)`), or say why nothing binds the name with `# {MARKER} <reason>` on the call's "
        "first line or the comment lines directly above it").format(MARKER=MARKER)

#: The socket calls whose first argument is the address.
ADDRESSES = ("bind", "connect", "connect_ex")
#: A fixed value repeated more often than this is evaluated this often: only its kind and first bytes matter.
REPEATS = 4096

#: The unmarked sites that stood when the rule began, by file; the list only shrinks.
LISTED: dict[str, int] = {}

__all__ = ["LISTED", "MARKER", "RULE", "findings", "gone", "listing", "scanned", "sites", "tree_findings",
           "working_tree_contents", "working_tree_findings"]

_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)


def _targets(target: ast.AST, value: ast.AST | None) -> list[tuple[ast.AST, ast.AST | None]]:
    """(target, value) pairs of one assignment, tuple targets paired with tuple values item by item."""
    if isinstance(target, (ast.Tuple, ast.List)):
        if isinstance(value, (ast.Tuple, ast.List)) and len(value.elts) == len(target.elts) \
                and not any(isinstance(item, ast.Starred) for item in (*target.elts, *value.elts)):
            return [pair for item, part in zip(target.elts, value.elts) for pair in _targets(item, part)]
        return [pair for item in target.elts for pair in _targets(item, None)]
    return [(target, value)]


def _assignments(nodes: list[ast.stmt]) -> list[tuple[ast.AST, ast.AST | None]]:
    """(target, value) of every assignment among these statements, outside nested scopes."""
    pairs = []
    for node in _own(nodes):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                pairs.extend(_targets(target, node.value))
        elif isinstance(node, ast.AnnAssign) and node.value is not None:
            pairs.append((node.target, node.value))
    return pairs


def _self_attribute(node: ast.AST) -> str | None:
    if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == "self":
        return node.attr
    return None


class _Scopes:
    """What each name and `self.` attribute of a file is assigned, by scope, worked out when first asked."""

    def __init__(self):
        self._names: dict[int, dict[str, list[ast.AST]]] = {}
        self._attributes: dict[int, dict[str, list[tuple[ast.AST, ast.AST]]]] = {}

    def names(self, scope: ast.AST) -> dict[str, list[ast.AST]]:
        if id(scope) not in self._names:
            body = scope.body if isinstance(scope.body, list) else [ast.Expr(scope.body)]
            names: dict[str, list[ast.AST]] = {}
            for target, value in _assignments(body):
                if isinstance(target, ast.Name) and value is not None:
                    names.setdefault(target.id, []).append(value)
            self._names[id(scope)] = names
        return self._names[id(scope)]

    def attributes(self, scope: ast.ClassDef) -> dict[str, list[tuple[ast.AST, ast.AST]]]:
        if id(scope) not in self._attributes:
            attributes: dict[str, list[tuple[ast.AST, ast.AST]]] = {}
            for method in scope.body:
                if isinstance(method, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    for target, value in _assignments(method.body):
                        name = _self_attribute(target)
                        if name is not None and value is not None:
                            attributes.setdefault(name, []).append((value, method))
            self._attributes[id(scope)] = attributes
        return self._attributes[id(scope)]

    def values(self, node: ast.AST, stack: list[ast.AST]) -> list[tuple[ast.AST, list[ast.AST]]]:
        """The values `node` (a name or a `self.` attribute) is assigned, each with the scope stack it is read in."""
        if isinstance(node, ast.Name):
            for depth in range(len(stack) - 1, -1, -1):
                scope = stack[depth]
                if isinstance(scope, ast.ClassDef) and depth != len(stack) - 1:
                    continue  # A function does not see its class's names.
                found = self.names(scope).get(node.id)
                if found:
                    return [(value, stack[:depth + 1]) for value in found]
            return []
        name = _self_attribute(node)
        if name is not None:
            for depth in range(len(stack) - 1, -1, -1):
                if isinstance(stack[depth], ast.ClassDef):
                    # Each value is read in the method that assigns it.
                    return [(value, stack[:depth + 1] + [method])
                            for value, method in self.attributes(stack[depth]).get(name, [])]
        return []


def _value(node: ast.AST, stack: list[ast.AST], scopes: _Scopes, seen: frozenset = frozenset()) -> str | bytes | None:
    """The fixed string or bytes `node` always holds, or None when it is not fixed (see the module's rule)."""
    if isinstance(node, ast.Constant):
        return node.value if isinstance(node.value, (str, bytes)) else None
    if isinstance(node, ast.JoinedStr):
        if all(isinstance(part, ast.Constant) and isinstance(part.value, str) for part in node.values):
            return "".join(part.value for part in node.values)
        return None
    if isinstance(node, ast.BinOp) and isinstance(node.op, (ast.Add, ast.Mult)):
        left, right = (_value(side, stack, scopes, seen) for side in (node.left, node.right))
        if isinstance(node.op, ast.Add):
            if left is not None and right is not None and type(left) is type(right):
                return left + right
            return None
        for text, count in ((left, node.right), (right, node.left)):
            if text is not None and isinstance(count, ast.Constant) and type(count.value) is int:
                return text * max(0, min(count.value, REPEATS))
        return None
    if isinstance(node, ast.Call):
        function = node.func
        argument = _value(node.args[0], stack, scopes, seen) if node.args else None
        if isinstance(function, ast.Attribute) and function.attr == "fromhex" \
                and isinstance(function.value, ast.Name) and function.value.id == "bytes":
            try:
                return bytes.fromhex(argument) if isinstance(argument, str) else None
            except ValueError:
                return None
        if isinstance(function, ast.Attribute) and function.attr == "encode":
            text = _value(function.value, stack, scopes, seen)
            return text.encode() if isinstance(text, str) else None
        if isinstance(function, ast.Name) and function.id == "bytes":
            if isinstance(argument, bytes):
                return argument
            return argument.encode() if isinstance(argument, str) and len(node.args) > 1 else None
        return None
    if isinstance(node, ast.Name) or _self_attribute(node) is not None:
        key = (node.id if isinstance(node, ast.Name) else "self." + _self_attribute(node), id(stack[-1]))
        if key in seen:
            return None
        for value, where in scopes.values(node, stack):
            found = _value(value, where, scopes, seen | {key})
            if found is not None:
                return found
    return None


def _called(call: ast.Call) -> str | None:
    return call_name(call.func) or None


def _refused(call: ast.Call, stack: list[ast.AST], scopes: _Scopes) -> bool:
    if _called(call) in ADDRESSES and isinstance(call.func, ast.Attribute) and call.args:
        address = _value(call.args[0], stack, scopes)
        return address is not None and address[:1] in ("\0", b"\0")
    return False


def _calls(module: ast.Module) -> list[tuple[ast.Call, list[ast.AST]]]:
    """Every call of the file to a name in ADDRESSES, with the scopes it is read in, innermost last."""
    found = []
    stack: list[ast.AST] = [module]

    def visit(node: ast.AST) -> None:
        for child in ast.iter_child_nodes(node):
            scope = isinstance(child, (*_FUNCTIONS, ast.ClassDef))
            if scope:
                stack.append(child)
            if isinstance(child, ast.Call) and _called(child) in ADDRESSES:
                found.append((child, list(stack)))
            visit(child)
            if scope:
                stack.pop()

    visit(module)
    return found


#: A file can hold such a call only if its text spells a NUL character.
_CANDIDATES = ("\\0", "\\x00", "\\u0000", "\\U00000000", "\0")


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Every unmarked call of one file that binds or connects a socket by a fixed abstract name, as (line,
    the line's text)."""
    if not any(candidate in source for candidate in _CANDIDATES):
        ast.parse(source, filename=path)  # An unreadable file is a finding all the same.
        return []
    lines = source.splitlines()
    module = ast.parse(source, filename=path)
    scopes = _Scopes()
    refused = sorted({call.lineno for call, stack in _calls(module) if _refused(call, stack, scopes)})
    if not refused:
        return []
    marked, preamble = _comments(source, MARKER)
    return [(line, lines[line - 1].strip()) for line in refused if not _exempt(line, marked, preamble)]


_DRIVER = ListedCheckRule(
    scanned, sites, rule=RULE, unreadable="its machine-wide names cannot be checked",
    count_label="fixed machine-wide names", self_path="scripts/machine_name_check.py", namespace=globals(),
    parallel=True,
)
(findings, tree_findings, gone, listing,
 working_tree_contents, working_tree_findings) = _DRIVER.listed_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

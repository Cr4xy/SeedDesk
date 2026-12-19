"""A test's own sandbox shows the run's scratch again: a `make tree-check` rule.

A bwrap sandbox that mounts a fresh `/dev` (`--dev /dev`), a fresh `/tmp` or
`/run` (`--tmpfs`, or a directory bound over them) or a tmpfs over a home hides
whatever lay below it, and the run's scratch (`TMPDIR`) can lie there: the
gate's is `/tmp/sdgr-<uid>` or `~/.sdgr`, a hand run's is wherever its `TMPDIR`
points. A test whose sandbox hides its own fixtures passes or fails by where
the scratch was put, not by the commit: `PhysicalTargets`' hidden-source git
check in its test ran git under a fresh `/dev`, and
both diagnostic-target tests failed with the scratch under `/dev/shm` while
they passed under `/tmp`. `make tree-check`, which runs first in every gate,
the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py
check`); `tests/vm/test_scratch_hidden_check.py` tests it and holds the
repository to it.

What it refuses
===============

In the Python files below `tests/` and `tools/` (`scanned` says which): an
argument list, tuple or shell string that mounts one of those places, written
in a function (or at a module's top level) that starts a process on this
machine (`subprocess.run`, `Popen`, `check_call`, `check_output`, `call`,
`os.exec*`, `os.spawn*`, `os.posix_spawn*`, `asyncio.create_subprocess_*` or a
`supervise` call), unless the same list or string, after its last such mount,

- calls `sandbox_scratch.scratch_bound()` (or `scratch_bound_text()` in a
  shell string), which binds the run's scratch back at its own path; or
- binds (`--bind`, `--ro-bind`, `--dev-bind`, their `-try` forms or
  `--bind-fd`) the directory the function sets as the sandbox's `TMPDIR`
  (`--setenv TMPDIR <dir>`, a `TMPDIR=` keyword, a `"TMPDIR":` entry or an
  `[...]["TMPDIR"] =` assignment): the sandbox then keeps its temporary files
  where it can see them. A bind over the hidden place itself counts
  (`--bind <dir> /tmp` with `TMPDIR=/tmp`).

Each list is judged alone: a bind placed before a fresh mount is covered by it,
and one list that binds its `TMPDIR` does not vouch for another in the same
function. A list of mounts kept apart from the list that runs them
(`views = {"absent": ["--dev", "/dev"]}`, spliced in later) carries the helper
itself. Binding a path at its own place again (`--dev-bind /dev /dev`) hides
nothing.

Built and run, or only compared
===============================

A list that only names a sandbox's arguments, to compare a launcher a product
function made or to build an expected value, starts nothing: it is read clean
because the function holding it starts no process. A command run in a virtual
machine (`guest.run(...)`) is not a process of this machine and its scratch is
the guest's. There is no list of allowed places.

What it cannot see
==================

Arguments assembled in one function and run in another, or kept in a class
attribute; a sandbox written as program text another interpreter runs; a place
reached through a variable (`--tmpfs`, `place`) or spelled otherwise
(`Path("/tmp")`, `"/tmp/"`, `/var/tmp`, `/run/user/<uid>`); and a process
started in a form it does not name: a bare `run(...)` or `call(...)` imported
from `subprocess`, `subprocess` imported under another name, `os.system`,
`os.popen`, `subprocess.getoutput`, or a test's own wrapper (`self.execute`,
`projection.run`). It reads Python only: Rust test code is outside it. It
cannot tell whether the sandboxed program uses the scratch at all: binding it
back costs nothing, so it is asked of every one.
"""

from __future__ import annotations

import ast
from typing import Iterable, Iterator

from tree_check_rule import TreeCheckRule, call_name as _name

RULE = ("a test's own sandbox that mounts a fresh /dev, /tmp or /run or a tmpfs over a home hides the run's scratch "
        "when it lies there, and the test then passes or fails by where its scratch was put: add "
        "`*sandbox_scratch.scratch_bound()` (in a shell line `scratch_bound_text()`) to the same list after those "
        "mounts, or bind there, after them, the directory you set as its TMPDIR (scripts/scratch_hidden_check.py)")
#: This rule and its tests, whose text holds the refused sandboxes.
OWN_FILES = ("scripts/scratch_hidden_check.py", "tests/vm/test_scratch_hidden_check.py")
HELPERS = frozenset({"scratch_bound", "scratch_bound_text"})
HIDDEN_PLACES = frozenset({"/dev", "/tmp", "/run"})
BIND_OPTIONS = frozenset({"--bind", "--ro-bind", "--dev-bind", "--bind-try", "--ro-bind-try", "--dev-bind-try"})
SUBPROCESS_STARTS = frozenset({"run", "Popen", "call", "check_call", "check_output"})
SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)
SEQUENCES = (ast.List, ast.Tuple, ast.Set, ast.JoinedStr, ast.BinOp, ast.Constant)
HELPER = ("helper", "")


def scanned(paths: Iterable[str]) -> list[str]:
    """Every Python file below tests/ and tools/ but this rule's own."""
    return [path for path in paths
            if path.endswith(".py") and path.startswith(("tests/", "tools/")) and path not in OWN_FILES]


def _is_helper(node: ast.AST) -> bool:
    return isinstance(node, ast.Call) and _name(node.func) in HELPERS


def _starts_a_process(call: ast.Call) -> bool:
    """Whether `call` starts a process on this machine."""
    name, function = _name(call.func), call.func
    if name == "supervise" or name.startswith("create_subprocess_"):
        return True
    if isinstance(function, ast.Attribute):
        owner = _name(function.value)
        if owner == "subprocess":
            return name in SUBPROCESS_STARTS
        if owner == "os":
            return name.startswith(("exec", "spawn", "posix_spawn"))
        return False
    return name in {"Popen", "check_call", "check_output"}


def _plain(node: ast.AST) -> ast.AST:
    """`node` without the conversions that name the same path: str(x), os.fspath(x), Path(x)."""
    while (isinstance(node, ast.Call) and len(node.args) == 1 and not node.keywords
           and _name(node.func) in {"str", "fspath", "Path"}):
        node = node.args[0]
    return node


def _text(node: ast.AST) -> str:
    node = _plain(node)
    return node.value if isinstance(node, ast.Constant) and isinstance(node.value, str) else ast.unparse(node)


def _tokens(node: ast.AST) -> Iterator[tuple[str, str]]:
    """The arguments `node` spells, in order: ("word", text) for written text, ("value", source) for a computed one,
    and HELPER for a call of the scratch helper."""
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        for element in node.elts:
            yield from _tokens(element)
    elif isinstance(node, ast.Starred):
        yield from (HELPER,) if _is_helper(node.value) else _tokens(node.value)
    elif isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        yield from _tokens(node.left)
        yield from _tokens(node.right)
    elif isinstance(node, ast.Constant) and isinstance(node.value, str):
        for word in node.value.split():
            yield "word", word.strip("'\"")
    elif isinstance(node, ast.JoinedStr):
        for part in node.values:
            if isinstance(part, ast.FormattedValue):
                yield HELPER if _is_helper(part.value) else ("value", _text(part.value))
            else:
                yield from _tokens(part)
    elif _is_helper(node):
        yield HELPER
    else:
        yield "value", _text(node)


def _homely(token: tuple[str, str]) -> bool:
    kind, text = token
    if kind == "word":
        return text == "/root" or text.startswith(("/home/", "~"))
    return "home" in text.lower() or "expanduser" in text


def _hidden(tokens: list[tuple[str, str]]) -> list[tuple[int, str]]:
    """Where `tokens` mount a fresh /dev, /tmp or /run or a tmpfs over a home: (index, place)."""
    found = []
    for index, (kind, text) in enumerate(tokens):
        if kind != "word":
            continue
        following = tokens[index + 1:index + 3]
        if text == "--dev" and following[:1] == [("word", "/dev")]:
            found.append((index + 1, "/dev"))
        elif text == "--tmpfs" and following:
            if following[0][0] == "word" and following[0][1] in HIDDEN_PLACES:
                found.append((index + 1, following[0][1]))
            elif _homely(following[0]):
                found.append((index + 1, "the home"))
        elif text in BIND_OPTIONS and len(following) == 2 and following[1][0] == "word" \
                and following[1][1] in HIDDEN_PLACES and following[0] != following[1]:
            found.append((index + 2, following[1][1]))
    return found


def _bound(tokens: list[tuple[str, str]], *, since: int) -> set[str]:
    """The places `tokens` bind something at, where that place is named at index `since` or later: a bind over the
    hidden place itself (`--bind <dir> /tmp`) counts, a bind covered by a later fresh mount does not."""
    return {tokens[index + 2][1] for index, (kind, text) in enumerate(tokens[:-2])
            if index + 2 >= since and kind == "word" and (text in BIND_OPTIONS or text == "--bind-fd")}


def _children(node: ast.AST) -> Iterator[ast.AST]:
    """The nodes below `node` that belong to its own scope: not those of a function defined inside it."""
    for child in ast.iter_child_nodes(node):
        if not isinstance(child, SCOPES):
            yield child
            yield from _children(child)


def _units(scope: ast.AST) -> list[ast.AST]:
    """The outermost lists, tuples and strings of `scope`, docstrings left out."""
    inner: set[int] = set()
    docstrings: set[int] = set()
    nodes = list(_children(scope))
    for node in nodes:
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant):
            docstrings.add(id(node.value))
        # A list unpacked straight into a call (`exec(*[...])`) stays a sandbox of its own; inside another list it
        # is that list's.
        if isinstance(node, (ast.List, ast.Tuple, ast.Set, ast.JoinedStr, ast.BinOp)):
            inner.update(id(child) for child in ast.walk(node) if child is not node)
    return [node for node in nodes
            if isinstance(node, SEQUENCES) and id(node) not in inner and id(node) not in docstrings
            and (not isinstance(node, ast.BinOp) or isinstance(node.op, ast.Add))
            and (not isinstance(node, ast.Constant) or isinstance(node.value, str))]


def _temporary_directories(scope: ast.AST, units: list[list[tuple[str, str]]]) -> set[str]:
    """Every directory `scope` names as a TMPDIR."""
    named = set()
    for tokens in units:
        named.update(tokens[index + 2][1] for index in range(len(tokens) - 2)
                     if tokens[index] == ("word", "--setenv") and tokens[index + 1] == ("word", "TMPDIR"))
    for node in _children(scope):
        if isinstance(node, ast.keyword) and node.arg == "TMPDIR":
            named.add(_text(node.value))
        elif isinstance(node, ast.Dict):
            named.update(_text(value) for key, value in zip(node.keys, node.values)
                         if isinstance(key, ast.Constant) and key.value == "TMPDIR")
        elif isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Subscript) and isinstance(target.slice, ast.Constant) \
                        and target.slice.value == "TMPDIR":
                    named.add(_text(node.value))
    return named


def sites(source: str) -> list[tuple[int, list[str]]]:
    """The first lines of the sandboxes of `source` that hide the run's scratch without showing it again, with the
    places each hides."""
    tree = ast.parse(source)
    found = []
    for scope in [tree, *(node for node in ast.walk(tree) if isinstance(node, SCOPES))]:
        if not any(isinstance(node, ast.Call) and _starts_a_process(node) for node in _children(scope)):
            continue
        units = [(node, list(_tokens(node))) for node in _units(scope)]
        temporary = _temporary_directories(scope, [tokens for _node, tokens in units])
        for node, tokens in units:
            hidden = _hidden(tokens)
            if not hidden:
                continue
            # Each list stands alone, and only what it mounts after its last hiding mount survives that mount.
            last = max(index for index, _place in hidden)
            if any(token == HELPER for token in tokens[last + 1:]) or _bound(tokens, since=last) & temporary:
                continue
            found.append((node.lineno, list(dict.fromkeys(place for _index, place in hidden))))
    return sorted(found)


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    return [(f"{path}:{line}: a sandbox hides {', '.join(places)} without binding the run's scratch back", RULE)
            for line, places in sites(source)]


_DRIVER = TreeCheckRule(
    scanned, analyze=_python_findings, unreadable="its sandboxes cannot be checked", combined_error=True,
    precheck=lambda content: any(token in content for token in (b"--dev", b"--tmpfs", b"bind")), parallel=True,
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()
working_tree_contents = _DRIVER.working_tree_contents

"""No test keys a tree check's kept pass on the job's own checkout: a `make tree-check` rule.

A kept pass (`scripts/tree_check_memo.py`) is keyed on the checkout a check checks and on the checkout whose scripts
run it, its checker: every file either lists, and every entry below their `scripts/` and `tests/vm/` that Python could
import, with how each stood when it was read. A test job runs in the gate's copy of the sources, which the gate's
other jobs share and write while it runs. A test whose check is keyed on that checkout keeps or takes a pass by what
those jobs happen to write: py-test-jobs failed so on a server, two kept-pass tests of
`tests/vm/test_tree_check_memo.py` ("the unchanged tree takes its kept pass", "the group bits made another key"), after
their check had said "the tree changed while it was checked" while VM jobs of the same gate ran in that checkout.
Such a test checks a fixture tree with a private copy of the checker, which no other process writes: the module
fixture `tests/vm/kept_pass_fixture.py`, which also fails a test whose key reads the job's checkout after all.
`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`); `tests/vm/test_kept_pass_checker_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test (`scanned` says which files) that reaches a kept pass: one that names, in its code,
`tree_check_memo` or `KeptPasses`, a test case the kept-pass tests share (`MemoTestCase`, `FlakeGateTestCase`) or
their modules, a line a check that took a pass says ("Tree check: kept pass..."), or an option that names a store
(`"--kept"`, `"--kept=..."`, `"--take-only"`), alone or as a word of a one-line string (a command line), anywhere but
in a docstring or the expected value of an assertion (a test of the arguments a gate hands to a check it stands in
for reaches none; what the callable form of `assertRaises` or `assertWarns` runs is no expected value). A text of
several lines names such an option only where a program is started with it (a script: among what `STARTS` are
called with, as an argument, as the program's input, or through a name the module binds to the text); a source text
a test reads or compiles starts nothing:

* a module whose module fixture (`setUpModule`, `tearDownModule`) is not the shared one (`FIXTURE`): imported from
  it, or a function of the module's own that calls it;
* a path built from the job's checkout and `scripts`: the scripts that would run a check, or the import path a
  program would run one from. The checkout is any name the module binds at its top level to the root above its own
  file (`ROOT = Path(__file__).resolve().parents[2]` in `tests/vm/`); a path is built with `/`, `joinpath` or
  `os.path.join`, in an f-string, through `os.fspath`, `str` or `Path`, or through a name the module binds at its top
  level to such a path (`SCRIPTS = ROOT / "scripts"`). Such a path may stand where this process's import path is set
  (`sys.path`), where it is read as text or by its metadata (`read_text`, `read_bytes`, `exists`, `is_file`,
  `is_dir`, `stat`, `open`), as the value of such a top-level name, and in the expected value of an assertion;
  anywhere else it is refused;
* the job's checkout itself handed to anything, as a call's argument or an element of a list, a tuple or a set
  (also through `os.fspath`, `str` or `Path`): the tree a check would check. Building a path from it, or comparing
  with it in an assertion, hands nothing.

Neither of the last two is refused in a test `STANDING` names, which uses the job's checkout on purpose. Only such a
test may call the fixture's `standing`, which lets every program started inside it check the job's checkout: a call
of it anywhere else is refused, whether or not the module reaches a kept pass. The fixture module itself is not read.

What it cannot see
==================

It reads spelling. A test that reaches a kept pass without naming any of those words (the Flake Gate run in-process
with a store named in the environment) is not read, and a checkout reached under another name, or a path made at
run time, passes. The fixture holds a module that takes it whatever its spelling: a key read with the job's checkout
as its checker or as the tree it checks fails the test, and so does a program it starts that names a store and runs
the job's own scripts or checks the job's checkout; a shared test case fails in a module without the fixture.
"""

from __future__ import annotations

import ast
from pathlib import PurePosixPath
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule

#: The shared module fixture, by the name a test module imports it under, and its file.
FIXTURE = "kept_pass_fixture"
FIXTURE_FILE = "tests/vm/kept_pass_fixture.py"
FIXTURE_FUNCTIONS = ("setUpModule", "tearDownModule")
#: The tests that use the job's own checkout on purpose, by file, each with why.
STANDING: Mapping[str, Mapping[str, str]] = {
    "tests/vm/test_tree_check_memo.py": {
        "test_the_check_of_this_repository_keeps_its_pass_and_reads_only_known_variables":
            "the check of this repository's own tree, every rule over every file, which accepts exactly the "
            "refusals a change by another job makes",
        "test_a_key_of_the_jobs_own_checkout_fails_the_test":
            "the fixture's refusal of such a key, which fails before the key reads anything there",
        "test_a_check_started_on_the_jobs_own_checkout_fails_the_test":
            "the fixture's refusal of a started check of the job's checkout, which fails before anything starts",
        "test_what_a_refusal_test_provokes_is_taken_back_however_it_ends":
            "the fixture's taking back of a refusal a test provokes, which fails before anything starts",
    },
}
#: Names a module reaching a kept pass uses, the test cases the kept-pass tests share and their modules, and options
#: that name a store (also as `--kept=STORE`).
NAMES = frozenset({"tree_check_memo", "KeptPasses"})
CASES = frozenset({"MemoTestCase", "FlakeGateTestCase"})
MODULES = frozenset({"test_tree_check_memo", "test_flake_gate"})
OPTIONS = frozenset({"--kept", "--take-only"})
STORE_VALUE = "--kept="
#: Assertions whose callable form runs a callable with the arguments after it, each with how many arguments come
#: before the callable: those alone are expected values.
RUNNING_ASSERTIONS = {"assertRaises": 1, "assertWarns": 1, "assertRaisesRegex": 2, "assertWarnsRegex": 2}
#: What starts a program with what it is called with: a text of several lines among it is a script.
STARTS = frozenset({"run", "Popen", "call", "check_call", "check_output", "system", "popen", "getoutput",
                    "getstatusoutput"})
#: How a check that took a kept pass begins its line (`tree_check_memo.KEPT_WORDS`).
TAKEN_WORDS = "Tree check: kept pass"
#: What reads a path's text or metadata, and runs nothing from it.
READINGS = frozenset({"read_text", "read_bytes", "exists", "is_file", "is_dir", "stat", "lstat", "open"})
#: What only converts or resolves a path.
CONVERSIONS = frozenset({"fspath", "str", "Path", "PurePath", "PosixPath", "PurePosixPath", "realpath", "abspath",
                         "normpath"})

FIXTURE_RULE = (f"a test that reaches a kept tree check pass without the shared private checker: take the module "
                f"fixture from {FIXTURE_FILE} (`from {FIXTURE} import setUpModule, tearDownModule`), so that its "
                "keys hold a checker no other job writes, never the job's own checkout")
CHECKOUT_RULE = ("a test that reaches a kept tree check pass names a checker program, or a tree to check, built from "
                 "the job's own checkout, which the gate's other jobs write while it runs: its key would follow their "
                 f"writes; run the private checker ({FIXTURE}.private_checker) over a fixture tree, or name the test "
                 "in STANDING (scripts/kept_pass_checker_check.py) with why it checks the job's checkout")


STANDING_RULE = (f"a test lets the programs it starts check the job's own checkout ({FIXTURE}.standing) and is not "
                 "named in STANDING (scripts/kept_pass_checker_check.py): only a test named there, with why, checks "
                 "the job's checkout on purpose; run the private checker over a fixture tree instead")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python files under `tests/`, but the fixture's own."""
    return [path for path in paths if path.startswith("tests/") and path.endswith(".py") and path != FIXTURE_FILE]


def _call_name(function: ast.AST) -> str | None:
    if isinstance(function, ast.Name):
        return function.id
    if isinstance(function, ast.Attribute):
        return function.attr
    return None


class _Module:
    """One test module's names for the job's checkout and for paths built from it and `scripts`."""

    def __init__(self, path: str, tree: ast.Module):
        self.path = path
        self.tree = tree
        #: How many directories up from the file its checkout's root is: `tests/vm/x.py` has it three up.
        self.up = len(PurePosixPath(path).parts)
        self.checkouts: set[str] = set()
        self.scripts: set[str] = set()
        self.parents: dict[ast.AST, ast.AST] = {}
        #: The module's names for the fixture module and for its `standing`, and for scripts naming a store.
        self.fixtures: set[str] = set()
        self.standings: set[str] = set()
        self.texts: set[str] = set()
        for node in ast.walk(tree):
            for child in ast.iter_child_nodes(node):
                self.parents[child] = node
            if isinstance(node, ast.Import):
                self.fixtures.update(alias.asname or alias.name for alias in node.names if alias.name == FIXTURE)
            elif isinstance(node, ast.ImportFrom) and node.module == FIXTURE and not node.level:
                self.standings.update(alias.asname or alias.name for alias in node.names if alias.name == "standing")
            elif isinstance(node, ast.Assign) and _script(node.value):
                self.texts.update(target.id for target in node.targets if isinstance(target, ast.Name))
        for statement in tree.body:
            if isinstance(statement, (ast.Assign, ast.AnnAssign)) and statement.value is not None:
                targets = statement.targets if isinstance(statement, ast.Assign) else [statement.target]
                names = [target.id for target in targets if isinstance(target, ast.Name)]
                if self._from_file(statement.value) == self.up or self.checkout(statement.value):
                    self.checkouts.update(names)
                elif self.script_path(statement.value):
                    self.scripts.update(names)

    def _from_file(self, node: ast.AST) -> int | None:
        """How many directories up from this file `node` names, when it names one from `__file__`."""
        node = self.unwrapped(node)
        if isinstance(node, ast.Name) and node.id == "__file__":
            return 0
        if isinstance(node, ast.Call) and _call_name(node.func) == "dirname" and len(node.args) == 1:
            inner = self._from_file(node.args[0])
            return None if inner is None else inner + 1
        if isinstance(node, ast.Attribute) and node.attr == "parent":
            inner = self._from_file(node.value)
            return None if inner is None else inner + 1
        if (isinstance(node, ast.Subscript) and isinstance(node.value, ast.Attribute) and node.value.attr == "parents"
                and isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, int)):
            inner = self._from_file(node.value.value)
            return None if inner is None else inner + 1 + node.slice.value
        return None

    @staticmethod
    def unwrapped(node: ast.AST) -> ast.AST:
        """The path an expression only converts or resolves."""
        while True:
            if (isinstance(node, ast.Call) and len(node.args) == 1 and not node.keywords
                    and _call_name(node.func) in CONVERSIONS):
                node = node.args[0]
            elif (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                  and node.func.attr in ("resolve", "absolute") and not node.args):
                node = node.func.value
            else:
                return node

    def checkout(self, node: ast.AST) -> bool:
        node = self.unwrapped(node)
        return isinstance(node, ast.Name) and node.id in self.checkouts

    @staticmethod
    def _below_scripts(node: ast.AST) -> bool:
        if not (isinstance(node, ast.Constant) and isinstance(node.value, str)):
            return False
        parts = PurePosixPath(node.value.lstrip("/")).parts
        return parts[:1] == ("scripts",)

    def script_path(self, node: ast.AST) -> bool:
        """Whether `node` is a path built from the job's checkout and `scripts`."""
        node = self.unwrapped(node)
        if isinstance(node, ast.Name):
            return node.id in self.scripts
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            return self.script_path(node.left) or (self.checkout(node.left) and self._below_scripts(node.right))
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "joinpath":
            return self.script_path(node.func.value) or (
                self.checkout(node.func.value) and bool(node.args) and self._below_scripts(node.args[0]))
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "join"
                and isinstance(node.func.value, ast.Attribute) and node.func.value.attr == "path" and node.args):
            return self.script_path(node.args[0]) or (
                self.checkout(node.args[0]) and len(node.args) > 1 and self._below_scripts(node.args[1]))
        if isinstance(node, ast.JoinedStr):
            values = node.values
            for at, value in enumerate(values):
                if isinstance(value, ast.FormattedValue):
                    if self.script_path(value.value):
                        return True
                    if self.checkout(value.value) and at + 1 < len(values) and self._below_scripts(values[at + 1]):
                        return True
        return False

    def parent(self, node: ast.AST) -> ast.AST | None:
        """What holds `node`, an f-string's formatted value standing for its string."""
        parent = self.parents.get(node)
        while isinstance(parent, ast.FormattedValue):
            parent = self.parents.get(parent)
        return parent

    def functions(self, node: ast.AST) -> list[str]:
        """The names of the functions around `node`, innermost first."""
        names = []
        parent = self.parents.get(node)
        while parent is not None:
            if isinstance(parent, (ast.FunctionDef, ast.AsyncFunctionDef)):
                names.append(parent.name)
            parent = self.parents.get(parent)
        return names

    def top_level_binding(self, node: ast.AST) -> bool:
        parent = self.parent(node)
        return isinstance(parent, (ast.Assign, ast.AnnAssign)) and parent in self.tree.body and parent.value is node

    def import_path(self, node: ast.AST) -> bool:
        """Whether `node` stands where this process's import path is set or looked at."""
        parent = self.parent(node)
        if (isinstance(parent, ast.Call) and node in parent.args and isinstance(parent.func, ast.Attribute)
                and parent.func.attr in ("insert", "append") and self._sys_path(parent.func.value)):
            return True
        return (isinstance(parent, ast.Compare) and all(isinstance(op, (ast.In, ast.NotIn)) for op in parent.ops)
                and any(self._sys_path(comparator) for comparator in parent.comparators))

    @staticmethod
    def _sys_path(node: ast.AST) -> bool:
        return (isinstance(node, ast.Attribute) and node.attr == "path" and isinstance(node.value, ast.Name)
                and node.value.id == "sys")

    def read(self, node: ast.AST) -> bool:
        """Whether `node` is only read: its text or its metadata."""
        parent = self.parent(node)
        if (isinstance(parent, ast.Attribute) and parent.value is node and parent.attr in READINGS
                and isinstance(self.parent(parent), ast.Call) and self.parent(parent).func is parent):
            return True
        return (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name) and parent.func.id == "open"
                and parent.args[:1] == [node])

    def handed(self, node: ast.AST) -> bool:
        """Whether `node` is handed to something: a call's argument, an element of a list, a tuple or a set."""
        parent = self.parent(node)
        if isinstance(parent, ast.Starred):
            return True
        if isinstance(parent, (ast.List, ast.Tuple, ast.Set)):
            return True
        if isinstance(parent, ast.keyword):
            return True
        if isinstance(parent, ast.Call) and node in parent.args:
            # A path built from it: os.path.join's first part, judged as the path it builds.
            return not (isinstance(parent.func, ast.Attribute) and parent.func.attr == "join"
                        and isinstance(parent.func.value, ast.Attribute) and parent.func.value.attr == "path"
                        and parent.args[0] is node)
        return False

    def standing(self, node: ast.AST) -> bool:
        allowed = STANDING.get(self.path, {})
        return any(name in allowed for name in self.functions(node))

    def lets_stand(self, node: ast.AST) -> bool:
        """Whether `node` calls the fixture's `standing`, by the module's own names for it."""
        if not isinstance(node, ast.Call):
            return False
        function = node.func
        if isinstance(function, ast.Name):
            return function.id in self.standings
        return (isinstance(function, ast.Attribute) and function.attr == "standing"
                and isinstance(function.value, ast.Name) and function.value.id in self.fixtures)

    def started(self, node: ast.AST) -> bool:
        """Whether `node` stands among what a program is started with: within the arguments of a call of `STARTS`."""
        child, parent = node, self.parents.get(node)
        while parent is not None and not isinstance(parent, ast.stmt):
            if isinstance(parent, ast.Call) and child is not parent.func and _call_name(parent.func) in STARTS:
                return True
            child, parent = parent, self.parents.get(parent)
        return False


def _expected(node: ast.AST, module: _Module) -> bool:
    """Whether `node` stands in the expected value of an assertion: no call between it and an assertion's, and not
    among what the callable form of `assertRaises` or `assertWarns` runs."""
    child, parent = node, module.parents.get(node)
    while parent is not None:
        if isinstance(parent, ast.Assert):
            return True
        if isinstance(parent, ast.Call):
            name = _call_name(parent.func) or ""
            first = RUNNING_ASSERTIONS.get(name)
            if first is not None and len(parent.args) > first:
                return any(child is argument for argument in parent.args[:first])
            return name.startswith("assert")
        if isinstance(parent, ast.stmt):
            return False
        child, parent = parent, module.parents.get(parent)
    return False


def _names_store(text: str) -> bool:
    """Whether a string names a store option: as the whole string, or as a word of one line of text, as a command
    line holds it (a docstring or a source text of several lines is no command line)."""
    words = [text] if "\n" in text else text.split() or [text]
    return any(word in OPTIONS or word.startswith(STORE_VALUE) for word in words)


def _script_names_store(text: str) -> bool:
    """Whether a text of several lines names a store option as a word of one of its lines, as a script does."""
    return "\n" in text and any(_names_store(line) for line in text.splitlines())


def _script(node: ast.AST | None) -> bool:
    """Whether `node` is such a text, the constant parts of an f-string included."""
    if isinstance(node, ast.JoinedStr):
        return any(_script(value) for value in node.values)
    return isinstance(node, ast.Constant) and isinstance(node.value, str) and _script_names_store(node.value)


def _reaches(module: _Module) -> int | None:
    """The first line on which the module shows it reaches a kept pass, or None."""
    lines = []
    for node in ast.walk(module.tree):
        if isinstance(node, ast.Name) and node.id in NAMES | CASES:
            lines.append(node.lineno)
        elif (isinstance(node, ast.Name) and node.id in module.texts and isinstance(node.ctx, ast.Load)
              and module.started(node)):
            lines.append(node.lineno)
        elif isinstance(node, ast.Attribute) and node.attr in NAMES | CASES:
            lines.append(node.lineno)
        elif isinstance(node, ast.Import) and any(alias.name in NAMES | MODULES for alias in node.names):
            lines.append(node.lineno)
        elif isinstance(node, ast.ImportFrom) and (node.module in NAMES | MODULES
                                                   or any(alias.name in NAMES | CASES for alias in node.names)):
            lines.append(node.lineno)
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value.startswith(TAKEN_WORDS) or (_names_store(node.value) and not _expected(node, module)
                                                      and not isinstance(module.parent(node), ast.Expr)):
                lines.append(node.lineno)
            elif _script(node) and module.started(node) and not _expected(node, module):
                lines.append(node.lineno)
    return min(lines) if lines else None


def _fixture_taken(tree: ast.Module) -> bool:
    """Whether the module's module fixture is the shared one: imported from it, or a function of its own calling it."""
    modules, imported, bound = set(), {}, {}
    for statement in tree.body:
        if isinstance(statement, ast.Import):
            modules.update(alias.asname or alias.name for alias in statement.names if alias.name == FIXTURE)
        elif isinstance(statement, ast.ImportFrom) and statement.module == FIXTURE and not statement.level:
            for alias in statement.names:
                imported[alias.asname or alias.name] = alias.name
                if (alias.asname or alias.name) in FIXTURE_FUNCTIONS:
                    bound[alias.asname or alias.name] = ("imported", alias.name)
        elif isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef)) and statement.name in FIXTURE_FUNCTIONS:
            bound[statement.name] = ("defined", statement)
        elif isinstance(statement, ast.Assign):
            for target in statement.targets:
                if isinstance(target, ast.Name) and target.id in FIXTURE_FUNCTIONS:
                    bound[target.id] = ("assigned", statement.value)

    def names(node: ast.AST, function: str) -> bool:
        return ((isinstance(node, ast.Attribute) and node.attr == function and isinstance(node.value, ast.Name)
                 and node.value.id in modules)
                or (isinstance(node, ast.Name) and imported.get(node.id) == function))

    for function in FIXTURE_FUNCTIONS:
        how, what = bound.get(function, (None, None))
        if how == "imported" and what == function:
            continue
        if how == "assigned" and names(what, function):
            continue
        if how == "defined" and any(isinstance(node, ast.Call) and names(node.func, function)
                                    for node in ast.walk(what)):
            continue
        return False
    return True


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """What one test module that reaches a kept pass does against the rule, as (finding, rule)."""
    if not any(word in source for word in (*NAMES, *CASES, *MODULES, *OPTIONS, TAKEN_WORDS, FIXTURE)):
        return []
    lines = source.splitlines()
    module = _Module(path, ast.parse(source, filename=path))
    standing = sorted({node.lineno for node in ast.walk(module.tree)
                       if module.lets_stand(node) and not module.standing(node)})
    found = [(f"{path}:{line}: {lines[line - 1].strip()}", STANDING_RULE) for line in standing]
    reached = _reaches(module)
    if reached is None:
        return found
    if not _fixture_taken(module.tree):
        found.insert(0, (f"{path}:{reached}: {lines[reached - 1].strip()}", FIXTURE_RULE))
    refused = set()
    for node in ast.walk(module.tree):
        if (not hasattr(node, "lineno") or (isinstance(node, ast.Name) and not isinstance(node.ctx, ast.Load))
                or module.standing(node)):
            continue
        outer = module.parent(node)
        if module.script_path(node) and not (outer is not None and module.script_path(outer)):
            if not (module.import_path(node) or module.read(node) or module.top_level_binding(node)
                    or _expected(node, module)):
                refused.add(node.lineno)
        elif module.checkout(node) and not (outer is not None and module.checkout(outer)):
            if module.handed(node) and not (module.top_level_binding(node) or _expected(node, module)):
                refused.add(node.lineno)
    found.extend((f"{path}:{line}: {lines[line - 1].strip()}", CHECKOUT_RULE) for line in sorted(refused))
    return found


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its code cannot be checked",
    parse_errors=(SyntaxError, ValueError), namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

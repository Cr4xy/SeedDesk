"""No Python test builds a product object without its constructor: the check behind `make tree-check`.

A test that makes an object with `Product.__new__(Product)` or
`object.__new__(Product)` and then sets a few of its attributes by hand runs
real product code on an object the product never builds. The test holds a
copy of the constructor's attribute list, and the copy goes stale the moment
the product reads one attribute more: the test then fails with an
`AttributeError` that says nothing about the product, as a hand-built
`FleetHosts` did once it lacked `discovery_timer`, and again `worker_loop`. Built by its own constructor,
the object has whatever the product reads.

`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check (`scripts/test_jobs.py check`), so a new bypassed
constructor fails every gate whatever its change makes pending.
`tests/vm/test_bypassed_constructor_check.py` tests it and holds the
repository to it.

What it refuses
===============

In a Python test (`counted_wait_check.scanned` says which files), a call
`C.__new__(C)` or `object.__new__(C)` (any `X.__new__(C, ...)` but
`super().__new__`) where `C` is not a class of the test file itself: a class
reached through an import, a module attribute (`service.Service`), a name
bound to anything but a `class` statement of the file, or a subscript
(`namespace["Fixture"]`). A class the file defines counts as the file's own
only when every base it names is the file's own too: a local
`class Stub(service.Service)` built by `__new__` still skips the product's
constructor, and is counted. `cls.__new__(cls)` inside a class of the file is
that class's own.

The sites that stood when the rule began are listed by file in `LISTED`, with
how many each file holds. A listed file may hold fewer than listed, and then
the check asks for its count to be lowered (or the entry removed), so the
list only shrinks; it may never hold more, and a file not listed may hold
none. A listed file that is gone must leave the list too; the rule's own test
holds the repository to that, because `make tree-check` also checks the small
fixture trees tests build, which hold none of the listed files.

What to do instead
==================

Build the object with its real constructor, in the test's own temporary
home and replace only what must not run in a test (a network
call, a timer) on the built object. Where a constructor cannot run in a test
at all, give the product a constructor or factory a test can call.

What it cannot see
==================

It reads calls by their shape. It does not see `__new__` reached through
another name (`new = object.__new__`, `getattr(C, "__new__")`), an object
built by `copy`, `pickle` or `unittest.mock` (`create_autospec`,
`Mock(spec=…)`) or replaced by a `SimpleNamespace`, a local subclass whose own
`__init__` skips the product's (it is built by its constructor, so it is not
a `__new__` call at all), nor code inside a string that a test runs as a
script. Within a listed file it counts, it does not place: a site removed and
another added keeps the count, and passes.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import scanned  # noqa: E402
from tree_check_rule import ListedCheckRule  # noqa: E402

RULE = ("a product object made with __new__ has only the attributes the test set by hand, and fails with an "
        "AttributeError the moment the product reads one more: build it with its own constructor in the test's own "
        "temporary home and replace only what must not run in a test (scripts/bypassed_constructor_check.py)")

# Every bypassed constructor in a Python test when the rule began, by file. Lower a count when
# a site is converted, and remove the entry when none is left; never raise one or add a file.
LISTED: dict[str, int] = {
    "tests/vm/test_camera_evidence.py": 1,
    "tests/vm/test_network_fixture.py": 3,
    "tests/vm/test_removable_diagnostics.py": 2,
    "tests/vm/test_transfer_source.py": 2,
}


def _local_classes(tree: ast.AST) -> set[str]:
    """The classes of the file that are its own: defined by a `class` statement whose
    bases are all the file's own classes (or none). A class deriving from anything else
    inherits a constructor the file does not hold."""
    defined = {node.name: node for node in ast.walk(tree) if isinstance(node, ast.ClassDef)}
    own: set[str] = set()
    changed = True
    while changed:
        changed = False
        for name, node in defined.items():
            if name in own:
                continue
            if all(isinstance(base, ast.Name) and (base.id in own or base.id == "object") for base in node.bases):
                own.add(name)
                changed = True
    return own


def _inside_a_class(tree: ast.AST) -> set[int]:
    """The ids of the call nodes lexically inside a class body of the file."""
    inside: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef):
            inside.update(id(child) for child in ast.walk(node) if isinstance(child, ast.Call))
    return inside


def _class_of(call: ast.Call) -> ast.expr | None:
    """The class a `__new__` call makes an instance of, or None for a call that is not one."""
    func = call.func
    if not (isinstance(func, ast.Attribute) and func.attr == "__new__" and call.args):
        return None
    if isinstance(func.value, ast.Call):
        return None  # super().__new__(cls, ...): a class's own __new__ calling up its chain.
    return call.args[0]


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Every bypassed constructor of one file, as (line, the line's text)."""
    if "__new__" not in source:
        return []
    tree = ast.parse(source, filename=path)
    own = _local_classes(tree)
    in_class = _inside_a_class(tree)
    lines = source.splitlines()
    found = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        made = _class_of(node)
        if made is None:
            continue
        if isinstance(made, ast.Name) and (made.id in own or made.id == "cls" and id(node) in in_class):
            continue
        found.append((node.lineno, lines[node.lineno - 1].strip()))
    return sorted(found)


_DRIVER = ListedCheckRule(
    scanned, sites, rule=RULE, unreadable="its constructors cannot be checked",
    count_label="bypassed constructors", self_path="scripts/bypassed_constructor_check.py", namespace=globals(),
)
(findings, tree_findings, gone, listing,
 working_tree_contents, working_tree_findings) = _DRIVER.listed_entry_points()
main = _DRIVER.main

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

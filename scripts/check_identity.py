#!/usr/bin/env python3
"""What names one check, in every tier SeedDesk runs checks in.

This module is a contract, not an implementation detail. Reports name checks
by these names, and the repository's check history (`crates/seeddesk-workflow/src/check_history.rs`,
"The check history" in `docs/agents/reference/TESTING.md`) keys its permanent records off them.
Change a name here and every record written under the old one stops describing
the same thing, so the rules below are written to be read by whoever changes
them. It also reads the budgets each check states, which the Flake Gate
(`scripts/flake_gate.py`) compares across a candidate to report the ones it
widened.

What decides which checks a gate runs is not here: every file names its Test
Jobs in the `tjm.json` beside it, explicitly.

An identity is one line of text: ``<tier>:<body>``. The tiers, cheapest first,
are the four kinds of check the gate can execute:

``harness``
    A `unittest` method below `tests/vm/`. ``harness:<module>.<Class>.<method>``
    — exactly the dotted name `python3 -m unittest` takes, relative to
    `tests/vm`, which is the directory discovery starts from. Discovery is flat
    there, so the identity survives the file being moved into a subdirectory
    only if the module keeps its name; it does not survive a rename of the
    file, the class, or the method, and nothing can make it, because those
    three names are how the check is addressed.

``root``
    A Rust test of the root workspace or of a replaceable package.
    ``root:<package>::<libtest name>`` — the package Cargo selects with `-p`
    and the exact name libtest prints, which is the test's module path inside
    its target plus its function name. The identity therefore survives a move
    between files that leaves the module path alone (`src/foo.rs` to
    `src/foo/mod.rs`, or a test moved between two files of one module) and does
    not survive a move between modules. It also deliberately does not name the
    target: a test moved from a unit-test module into an integration test keeps
    its libtest name and keeps its identity.

``app``
    A Rust test of a repository application or of a crate below `crates/apps/`
    that exists only for them. ``app:<package>::<libtest name>``, by the same
    rule. The package is the identity; which application's manifest is used to
    reach a shared crate's tests is a property of the run, not of the check.

``vm``
    A declared VM case. ``vm:<mode>/<case>``. A case is the smallest VM unit
    that can be run on its own, so it is the unit an identity can name. The
    `verify_*` functions and the scenario helpers live *inside* cases and are
    not separately runnable, so they have no identity of their own.

Every identity is ASCII, has no spaces, and can be written into a JSON record
or a shell argument unquoted.

What an identity is *not*: it is not a file path. Paths appear beside checks as
evidence — they are how a reader finds the check again — but two candidates
that move a check between files must agree that it is the same check, and a
path cannot do that.
"""

from __future__ import annotations

import ast
from collections import deque
from collections.abc import Callable, Iterable
from dataclasses import dataclass
import os
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import sys
import tomllib

SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if os.fspath(SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS_DIRECTORY))

from app_location import APPS_DIRECTORY  # noqa: E402


# Cheapest first. The lane runs tiers in this order so a failure in a tier that
# costs seconds is reported before one that costs an hour is started.
TIER_HARNESS = "harness"
TIER_ROOT = "root"
TIER_APP = "app"
TIER_VM = "vm"
TIERS = (TIER_HARNESS, TIER_ROOT, TIER_APP, TIER_VM)

# Keyword arguments and constants whose value is a budget: a deadline, a poll
# interval, an attempt count. A candidate that widens one of these in the same
# revision that qualifies the check is the failure mode the margin record
# exists to expose, so the selector reads them out of both revisions.
_BUDGET_SUFFIXES = (
    "_seconds",
    "_ms",
    "_milliseconds",
    "_timeout",
    "_deadline",
    "_budget",
    "_attempts",
    "_retries",
    "_interval",
    "_tries",
)
_BUDGET_NAMES = (
    "seconds",
    "timeout",
    "deadline",
    "budget",
    "attempts",
    "retries",
    "interval",
    "tries",
    "limit",
)

# Rust's own budget vocabulary. `Duration::from_secs(5)` is the same statement
# as `deadline_seconds=5` and has to be read the same way.
_RUST_DURATION = re.compile(
    r"from_(secs_f64|secs_f32|secs|millis|micros|nanos)\s*\(\s*([0-9_]+(?:\.[0-9_]+)?)"
)
_RUST_CONSTANT = re.compile(
    r"\b(?:const|static)\s+([A-Z][A-Z0-9_]*)\s*:[^=;]*=\s*([0-9_]+(?:\.[0-9_]+)?)"
)

_IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")

# Keywords that may stand between an attribute and the item it applies to.
# `#[test] pub fn ...` is legal, and losing the attribute across `pub` would
# silently drop the check from every tier's selection.
_RUST_MODIFIERS = frozenset(
    {"pub", "async", "unsafe", "const", "extern", "default", "move"}
)


def check_identity(tier: str, body: str) -> str:
    """The one place an identity string is assembled."""

    if tier not in TIERS:
        raise ValueError(f"unknown check tier {tier!r}")
    if not body or any(character.isspace() for character in body):
        raise ValueError(f"a check identity body cannot be {body!r}")
    return f"{tier}:{body}"


@dataclass(frozen=True)
class Check:
    """One check: its identity, where it lives, and the budgets it states.

    `identity` is the contract above. `body` is the check's normalized source,
    deliberately not part of the identity: a check whose body changed is the
    same check.
    """

    identity: str
    tier: str
    #: What the tier's runner is handed to execute exactly this check.
    selector: str
    #: The Cargo package, application, or VM mode this check belongs to. The
    #: lane batches by it, because one compilation or one guest serves every
    #: check that shares it.
    container: str
    #: Where the selector found it. Evidence for a reader, never identity.
    source_path: str
    #: Comment-free, whitespace-normalized source of the check and everything
    #: attached to it — decorators and attributes included, because adding
    #: `#[ignore]` or `@skip` changes what the check does.
    body: str = ""
    #: Named budget values read out of that source, tightest reading first in
    #: declaration order. Compared against the base revision's.
    budgets: tuple[tuple[str, float], ...] = ()
    #: Why this check cannot be executed on its own, if it cannot be. A check
    #: the gate never runs cannot fail the gate, so it is not admitted or
    #: refused; it is excluded, with this reason recorded.
    excluded: str | None = None

    def dictionary(self) -> dict[str, object]:
        value: dict[str, object] = {
            "identity": self.identity,
            "tier": self.tier,
            "selector": self.selector,
            "container": self.container,
            "source_path": self.source_path,
        }
        if self.excluded is not None:
            value["excluded"] = self.excluded
        return value


def _normalize(text: str) -> str:
    return " ".join(text.split())


def _numeric(value: object) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value)
    return None


def _is_budget_name(name: str) -> bool:
    lowered = name.lower()
    return lowered in _BUDGET_NAMES or lowered.endswith(_BUDGET_SUFFIXES)


# ---------------------------------------------------------------------------
# Python: the harness tier, and the `verify_*` functions the VM tier resolves
# through. Both read the same normalized form, so a comment or a reflow is not
# a body change and a changed assertion is.
# ---------------------------------------------------------------------------


def _touches_lines(start: int, end: int, changed_lines: frozenset[float] | None) -> bool:
    # A deletion can remove the first decorator or the last statement, leaving
    # its boundary immediately outside the surviving node's line extent.
    return changed_lines is None or any(start - 0.5 <= line <= end + 0.5 for line in changed_lines)


def _python_touches_lines(node: ast.AST, changed_lines: frozenset[float] | None) -> bool:
    if changed_lines is None:
        return True
    start = min([node.lineno, *(item.lineno for item in getattr(node, "decorator_list", ()))])
    return _touches_lines(start, node.end_lineno or node.lineno, changed_lines)


def _module_budgets(tree: ast.AST) -> tuple[tuple[str, float], ...]:
    """Budget-shaped assignments anywhere in a module, by their own names."""

    found: list[tuple[str, float]] = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Assign):
            continue
        for target in node.targets:
            if isinstance(target, ast.Name) and _is_budget_name(target.id):
                value = _numeric(getattr(node.value, "value", None))
                if value is not None:
                    found.append((target.id, value))
    return tuple(found)


def _function_budgets(function: ast.AST, qualified_name: str) -> tuple[tuple[str, float], ...]:
    found: list[tuple[str, float]] = []
    for node in ast.walk(function):
        if isinstance(node, ast.keyword) and node.arg and _is_budget_name(node.arg):
            value = _numeric(getattr(node.value, "value", None))
            if value is not None:
                found.append((f"{qualified_name}({node.arg})", value))
    return tuple(found)


def python_budgets(source: str, qualified_name: str) -> tuple[tuple[str, float], ...]:
    """The budgets one function states, plus the module constants it could use.

    A deadline is written two ways here: as a keyword argument at the call
    site, and as a module constant the call site names. Both are read, because
    an author widening one has widened the check either way.
    """

    try:
        tree = ast.parse(source)
    except SyntaxError:
        return ()
    found = list(_module_budgets(tree))
    function = _python_function(tree, qualified_name)
    if function is not None:
        found += _function_budgets(function, qualified_name)
    return tuple(found)


def python_file_budgets(source: str) -> dict[str, tuple[tuple[str, float], ...]]:
    """Every budget one Python module states, by where it is stated: the
    module's constants under ``(module)``, and each function's own keyword
    budgets under its qualified name. A module that does not parse states
    none."""

    try:
        tree = ast.parse(source)
    except SyntaxError:
        return {}
    budgets: dict[str, tuple[tuple[str, float], ...]] = {"(module)": _module_budgets(tree)}

    def walk(node: ast.AST, prefix: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = f"{prefix}{child.name}"
                budgets[name] = _function_budgets(child, name)
                walk(child, f"{name}.")
            elif isinstance(child, ast.ClassDef):
                walk(child, f"{prefix}{child.name}.")

    walk(tree, "")
    return budgets


def _python_function(tree: ast.AST, qualified_name: str) -> ast.AST | None:
    node: ast.AST | None = tree
    for part in qualified_name.split("."):
        found = None
        for child in ast.iter_child_nodes(node):  # type: ignore[arg-type]
            if (
                isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
                and child.name == part
            ):
                found = child
                break
        if found is None:
            return None
        node = found
    return node


def _skip_reason(node: ast.FunctionDef | ast.AsyncFunctionDef) -> str | None:
    for decorator in node.decorator_list:
        rendered = ast.unparse(decorator)
        if ".skip" in rendered or rendered.startswith("skip"):
            return f"the check declares {rendered}, so the gate never executes it"
    return None


def _test_classes(tree: ast.Module) -> list[ast.ClassDef]:
    """Module-level classes `unittest` will collect tests from.

    A base defined in this module is resolved; a base that came from somewhere
    else is admitted, because the test base classes this repository imports do
    extend `TestCase` and excluding one would silently drop every check in it.
    """

    classes = {
        node.name: node for node in tree.body if isinstance(node, ast.ClassDef)
    }
    resolved: dict[str, bool] = {}

    def collects(name: str, seen: frozenset[str]) -> bool:
        if name in resolved:
            return resolved[name]
        node = classes.get(name)
        if node is None or name in seen:
            return False
        answer = False
        for base in node.bases:
            rendered = ast.unparse(base)
            if rendered.endswith("TestCase"):
                answer = True
            elif rendered in classes:
                answer = collects(rendered, seen | {name})
            elif _IDENTIFIER.fullmatch(rendered) or "." in rendered:
                # Imported from elsewhere. Admitted deliberately; see above.
                answer = True
            if answer:
                break
        resolved[name] = answer
        return answer

    return [node for name, node in classes.items() if collects(name, frozenset())]


def harness_checks(
    path: str, source: str, *, changed_lines: frozenset[float] | None = None
) -> tuple[Check, ...]:
    """Every `unittest` method one `tests/vm/test_*.py` module declares."""

    module = PurePosixPath(path).stem
    try:
        tree = ast.parse(source)
    except SyntaxError:
        return ()
    constants = _module_budgets(tree)
    checks: list[Check] = []
    for node in _test_classes(tree):
        for member in node.body:
            if not isinstance(member, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            if not member.name.startswith("test"):
                continue
            if not _python_touches_lines(member, changed_lines):
                continue
            qualified = f"{node.name}.{member.name}"
            selector = f"{module}.{qualified}"
            checks.append(
                Check(
                    identity=check_identity(TIER_HARNESS, selector),
                    tier=TIER_HARNESS,
                    selector=selector,
                    container=module,
                    source_path=path,
                    body=_normalize(ast.unparse(member)),
                    budgets=constants + _function_budgets(member, qualified),
                    excluded=_skip_reason(member),
                )
            )
    return tuple(checks)


# ---------------------------------------------------------------------------
# Rust: the root and app tiers.
#
# There is no Rust parser here, so the scanner below masks the text it must not
# read as code — comments, string, byte-string, raw-string and character
# literals — and then walks what is left. Masking preserves offsets, so the
# original text is still what a body is taken from.
# ---------------------------------------------------------------------------


# Where a comment or a literal can begin, in the order `mask_rust` gives them
# priority at one position. Searching for the next of these, rather than
# testing every character, is what lets a whole package be read: a walk of its
# module tree masks every file in it, not only the ones a range changed.
_RUST_LITERAL_START = re.compile(
    r"""(?P<line>//)|(?P<block>/\*)|(?P<raw>(?:b|c)?r(?P<hashes>#*)")|(?P<string>[bc]?")"""
    r"""|(?P<character>b?'(?:\\.|[^\\'])')"""
)
_RUST_BLOCK_EDGE = re.compile(r"/\*|\*/")
_RUST_STRING_REST = re.compile(r'(?:[^"\\]|\\.)*"', re.S)
_NOT_NEWLINE = re.compile(r"[^\n]")


def mask_rust(source: str) -> tuple[str, list[bool]]:
    """Blank out everything that is not Rust code, keeping every offset.

    Returns the masked text and, for each character, whether it belonged to a
    comment. A body is compared with its comments removed and its literals
    intact: rewording a comment is not a change to a check, and changing an
    asserted string is.
    """

    length = len(source)
    pieces: list[str] = []
    comment = [False] * length
    kept = 0
    index = 0
    while index < length:
        found = _RUST_LITERAL_START.search(source, index)
        if found is None:
            break
        index = found.start()
        kind = found.lastgroup if found.lastgroup != "hashes" else "raw"
        if kind == "line":
            end = source.find("\n", index)
            end = length if end == -1 else end
            blank = " " * (end - index)
            comment[index:end] = [True] * (end - index)
        elif kind == "block":
            depth = 0
            end = index
            while True:
                edge = _RUST_BLOCK_EDGE.search(source, end)
                if edge is None:
                    end = length
                    break
                end = edge.end()
                depth += 1 if edge.group() == "/*" else -1
                if depth == 0:
                    break
            blank = _NOT_NEWLINE.sub(" ", source[index:end])
            comment[index:end] = [True] * (end - index)
        elif kind == "raw":
            terminator = '"' + found.group("hashes")
            end = source.find(terminator, found.end())
            end = length if end == -1 else end + len(terminator)
            blank = _NOT_NEWLINE.sub(" ", source[index:end])
        elif kind == "string":
            rest = _RUST_STRING_REST.match(source, found.end())
            end = length if rest is None else rest.end()
            blank = _NOT_NEWLINE.sub(" ", source[index:end])
        else:
            end = found.end()
            blank = " " * (end - index)
        pieces.append(source[kept:index])
        pieces.append(blank)
        kept = index = end
    pieces.append(source[kept:])
    return "".join(pieces), comment


def _matching_brace(masked: str, opening: int) -> int:
    depth = 0
    for index in range(opening, len(masked)):
        if masked[index] == "{":
            depth += 1
        elif masked[index] == "}":
            depth -= 1
            if depth == 0:
                return index
    return -1


def _rust_body(source: str, comment: list[bool], start: int, end: int) -> str:
    return _normalize(
        "".join(source[index] for index in range(start, end) if not comment[index])
    )


def rust_module_path(path: str) -> str | None:
    """The module path a Rust file's items live at, read from its path alone.

    `None` for a non-source file. `src/lib.rs` and `src/main.rs` are the crate
    root; `src/foo.rs` and `src/foo/mod.rs` are both `foo`, which is why moving
    a module between those two shapes keeps every identity inside it.

    This is only the fallback for a file no target of its package reaches;
    `rust_module_paths` is what reads where a file is really compiled.
    """

    parts = PurePosixPath(path).parts
    if "src" in parts:
        index = len(parts) - 1 - list(reversed(parts)).index("src")
        inner = list(parts[index + 1 :])
    elif "tests" in parts:
        index = len(parts) - 1 - list(reversed(parts)).index("tests")
        inner = list(parts[index + 1 :])
    else:
        return None
    if not inner or not inner[-1].endswith(".rs"):
        return None
    leaf = inner[-1][: -len(".rs")]
    if leaf in {"lib", "main", "mod"}:
        inner = inner[:-1]
    else:
        inner[-1] = leaf
    return "::".join(inner)


# A file's path says where it is, not which module it is compiled as.
# `#[path]` puts a module in any file, `include!` pastes a whole file into the
# module that names it, and every target root -- `src/bin/<name>.rs`, a file
# directly below `tests/`, a binary a manifest points anywhere at all -- is the
# root of a crate of its own. The libtest name is the module path, so it is
# read the way rustc reads it: out of the package's targets, following each
# `mod`, `#[path]` and `include!` along the way.
#
# The desktop's tests, for example, are written in `src/tests/*.rs` and
# `include!`d into `desktop::tests`. Named from their files, as
# `tests::status_bar::...`, none of them would run under `--exact`, and each
# would be reported as having produced no result.

_PATH_ATTRIBUTE = re.compile(r'^path\s*=\s*"((?:[^"\\]|\\.)*)"$')
_STRING_ARGUMENT = re.compile(r'^\(\s*"((?:[^"\\]|\\.)*)"\s*\)$')
# Where `_rust_declarations` has something to look at: an attribute, a brace,
# a semicolon or the first character of an `_IDENTIFIER`.
_DECLARATION_STEP = re.compile(r"[#{};A-Za-z_]")

# What may stand inside `pub(...)`. `#[path = "x.rs"] pub(crate) mod x;` keeps
# its attribute across all of them, exactly as it does across `pub`.
_RUST_VISIBILITY_SCOPES = frozenset({"crate", "super", "self", "in"})

# Where Cargo discovers targets nobody declared, and the manifest switch that
# turns each discovery off.
_DISCOVERED_TARGETS = (
    ("autobins", "src/bin"),
    ("autotests", "tests"),
    ("autobenches", "benches"),
    ("autoexamples", "examples"),
)


def _joined(directory: str, relative: str) -> str:
    return posixpath.normpath(posixpath.join(directory, relative))


def rust_crate_roots(directory: str, manifest: str, files: Iterable[str]) -> tuple[str, ...]:
    """Every file one package's targets are compiled from, its library first.

    `directory` is the package's own, relative to the repository and empty at
    its root; `files` is every Rust file the revision has. The roots are the
    manifest's own target `path`s and what Cargo discovers beside them:
    `src/lib.rs`, `src/main.rs`, and each `<name>.rs` or `<name>/main.rs` below
    `src/bin/`, `tests/`, `benches/` and `examples/` -- unless the manifest
    switched that discovery off.
    """

    try:
        document = tomllib.loads(manifest)
    except tomllib.TOMLDecodeError:
        document = {}
    package = document.get("package")
    package = package if isinstance(package, dict) else {}
    present = set(files)
    roots: list[str] = []

    def add(relative: str) -> None:
        path = _joined(directory, relative)
        if path in present and path not in roots:
            roots.append(path)

    library = document.get("lib")
    if isinstance(library, dict) and isinstance(library.get("path"), str):
        add(library["path"])
    else:
        add("src/lib.rs")
    for table in ("bin", "test", "bench", "example"):
        targets = document.get(table)
        for target in targets if isinstance(targets, list) else ():
            if isinstance(target, dict) and isinstance(target.get("path"), str):
                add(target["path"])
    if package.get("autobins") is not False:
        add("src/main.rs")
    for switch, below in _DISCOVERED_TARGETS:
        if package.get(switch) is False:
            continue
        prefix = _joined(directory, below) + "/"
        for path in sorted(present):
            if not path.startswith(prefix):
                continue
            rest = path[len(prefix) :].split("/")
            if (len(rest) == 1 and rest[0].endswith(".rs")) or rest[1:] == ["main.rs"]:
                add(path[len(directory) + 1 :] if directory else path)
    return tuple(roots)


@dataclass(frozen=True)
class _RustScope:
    """Where rustc stands while it reads one module: the three things it needs.

    `directory` and `relative` are rustc's own pair. A module read from
    `foo.rs` looks for its children in `foo/`, which is `relative`; one read
    from `mod.rs`, from a crate root or through `#[path]` looks beside itself.
    """

    module: tuple[str, ...]
    directory: str
    relative: str | None = None

    def children(self) -> str:
        return _joined(self.directory, self.relative) if self.relative else self.directory

    def inline(self, name: str, path: str | None) -> _RustScope:
        if path is not None:
            return _RustScope(self.module + (name,), _joined(self.children(), path))
        return _RustScope(self.module + (name,), _joined(self.children(), name))


def _rust_declarations(
    source: str, masked: str | None = None
) -> Iterable[tuple[tuple[tuple[str, str | None], ...], str, str, str | None]]:
    """Each outline `mod` and each `include!` one file makes, where it makes it.

    Yields the inline modules it stands inside, what it is (`mod` or
    `include`), the module name or included path, and a `mod`'s `#[path]`.
    `masked` is `mask_rust(source)`'s text, when the caller has it already.
    """

    if masked is None:
        masked, _comment = mask_rust(source)
    inline: list[tuple[str, str | None, int]] = []
    depth = 0
    pending: list[str] = []
    pending_module: tuple[str, str | None] | None = None
    index = 0
    length = len(masked)
    while index < length:
        # Only these characters, and an identifier's first, decide anything.
        found = _DECLARATION_STEP.search(masked, index)
        if found is None:
            break
        index = found.start()
        character = masked[index]
        if character == "#" and masked[index + 1 : index + 2] == "[":
            end = _matching_bracket(masked, index + 1)
            if end == -1:
                break
            # The masked text blanks string literals, and a `#[path]` is one.
            pending.append(_normalize(source[index + 2 : end]))
            index = end + 1
            continue
        if character == "{":
            if pending_module is not None:
                inline.append((*pending_module, depth))
                pending_module = None
            depth += 1
            index += 1
            continue
        if character == "}":
            depth -= 1
            while inline and inline[-1][2] >= depth:
                inline.pop()
            pending = []
            index += 1
            continue
        if character == ";":
            if pending_module is not None:
                yield (
                    tuple((name, path) for name, path, _ in inline),
                    "mod",
                    pending_module[0],
                    pending_module[1],
                )
            pending_module = None
            pending = []
            index += 1
            continue
        match = _IDENTIFIER.match(masked, index)
        if match is None:
            index += 1
            continue
        word = match.group(0)
        index = match.end()
        if word in _RUST_MODIFIERS or word in _RUST_VISIBILITY_SCOPES:
            continue
        attributes = pending
        pending = []
        if word == "mod":
            name = _IDENTIFIER.match(masked, _skip_space(masked, index))
            if name is not None:
                declared = next(
                    (
                        found.group(1)
                        for attribute in attributes
                        if (found := _PATH_ATTRIBUTE.match(attribute)) is not None
                    ),
                    None,
                )
                pending_module = (name.group(0), declared)
                index = name.end()
            continue
        pending_module = None
        if word == "include":
            bang = _skip_space(masked, index)
            opening = _skip_space(masked, bang + 1)
            if masked[bang : bang + 1] != "!" or masked[opening : opening + 1] != "(":
                continue
            closing = _matching_parenthesis(masked, opening)
            if closing == -1:
                continue
            argument = _STRING_ARGUMENT.match(_normalize(source[opening : closing + 1]))
            if argument is not None:
                yield (
                    tuple((name, path) for name, path, _ in inline),
                    "include",
                    argument.group(1),
                    None,
                )
            index = closing + 1


def _matching_parenthesis(masked: str, opening: int) -> int:
    depth = 0
    for index in range(opening, len(masked)):
        if masked[index] == "(":
            depth += 1
        elif masked[index] == ")":
            depth -= 1
            if depth == 0:
                return index
    return -1


def rust_declarations(source: str, masked: str | None = None) -> list:
    """What `rust_module_paths` reads of one file: its outline `mod`s and
    `include!`s (`_rust_declarations`), to hand it in `declarations`."""

    return list(_rust_declarations(source, masked))


def rust_module_paths(
    roots: Iterable[str],
    read: Callable[[str], str | None],
    *,
    declarations: dict[str, list] | None = None,
) -> dict[str, tuple[str, ...]]:
    """Every module path each file is compiled at, walked out of `roots`.

    `read` answers one file's text, or `None` for a file the revision does not
    have. A file reached from more than one target -- a module both the
    library and a binary name -- carries each path, in the order the targets
    were given; the first is the one its checks are named by. A file no root
    reaches is absent, and its checks keep `rust_module_path`'s reading.

    `declarations`, by path, lets the walks of several targets over the same
    `read` take each file's declarations apart once; it is only ever shared
    between walks of one revision, whose files' texts do not change.
    """

    found: dict[str, list[str]] = {}
    sources: dict[str, str | None] = {}
    declarations = {} if declarations is None else declarations

    def text(path: str) -> str | None:
        if path not in sources:
            sources[path] = read(path)
        return sources[path]

    for root in roots:
        seen: set[tuple[str, tuple[str, ...]]] = set()
        queue = deque([(root, _RustScope((), posixpath.dirname(root)))])
        while queue:
            path, scope = queue.popleft()
            if (path, scope.module) in seen:
                continue
            seen.add((path, scope.module))
            source = text(path)
            if source is None:
                continue
            names = found.setdefault(path, [])
            if "::".join(scope.module) not in names:
                names.append("::".join(scope.module))
            if path not in declarations:
                declarations[path] = rust_declarations(source)
            for inline, kind, name, declared in declarations[path]:
                inner = scope
                for module, module_path in inline:
                    inner = inner.inline(module, module_path)
                if kind == "include":
                    # Pasted into the module that names it, and read from
                    # beside the file that names it. Whatever the pasted file
                    # declares in turn is looked for beside the pasted file
                    # itself, as if it were a `mod.rs`, wherever it was
                    # pasted from.
                    included = _joined(posixpath.dirname(path), name)
                    queue.append(
                        (included, _RustScope(inner.module, posixpath.dirname(included)))
                    )
                    continue
                if declared is not None:
                    # A `#[path]` outside any inline module is relative to the
                    # directory its own file is read from; inside one, to that
                    # inline module's. Either way the file it names looks for
                    # its own children beside itself.
                    base = scope.directory if not inline else inner.children()
                    target = _joined(base, declared)
                    queue.append(
                        (target, _RustScope(inner.module + (name,), posixpath.dirname(target)))
                    )
                    continue
                beside = inner.children()
                flat = _joined(beside, f"{name}.rs")
                if text(flat) is not None:
                    queue.append((flat, _RustScope(inner.module + (name,), beside, name)))
                    continue
                nested = _joined(beside, f"{name}/mod.rs")
                queue.append(
                    (nested, _RustScope(inner.module + (name,), _joined(beside, name)))
                )
    return {path: tuple(names) for path, names in found.items()}


def _rust_test_functions(
    masked: str,
) -> Iterable[tuple[tuple[str, ...], str, tuple[str, ...], int, int]]:
    """Each `#[test]` function of one masked file, in order.

    Yields the inline modules it stands inside, its name, its attributes, where
    it starts (its first attribute) and the offset of its closing brace. Both
    `rust_checks` and `rust_test_names` read a file through this one walk, so a
    test's name is the same whichever of them names it.
    """

    modules: list[tuple[str, int]] = []
    depth = 0
    pending: list[str] = []
    pending_start = -1
    pending_module: str | None = None
    index = 0
    length = len(masked)
    while index < length:
        character = masked[index]
        if character == "#" and masked[index + 1 : index + 2] == "[":
            end = _matching_bracket(masked, index + 1)
            if end == -1:
                break
            if not pending:
                pending_start = index
            pending.append(_normalize(masked[index + 2 : end]))
            index = end + 1
            continue
        if character == "{":
            if pending_module is not None:
                modules.append((pending_module, depth))
                pending_module = None
            depth += 1
            index += 1
            continue
        if character == "}":
            depth -= 1
            while modules and modules[-1][1] >= depth:
                modules.pop()
            index += 1
            continue
        match = _IDENTIFIER.match(masked, index)
        if match is None:
            if character == ";":
                pending_module = None
                pending = []
                pending_start = -1
            index += 1
            continue
        word = match.group(0)
        index = match.end()
        if word in _RUST_MODIFIERS:
            continue
        attributes = tuple(pending)
        attribute_start = pending_start
        pending = []
        pending_start = -1
        if word == "mod":
            name = _IDENTIFIER.match(masked, _skip_space(masked, index))
            if name is not None:
                pending_module = name.group(0)
                index = name.end()
            continue
        if word != "fn":
            continue
        name = _IDENTIFIER.match(masked, _skip_space(masked, index))
        if name is None:
            continue
        index = name.end()
        if not any(
            attribute == "test" or attribute.endswith("::test") for attribute in attributes
        ):
            continue
        opening = _function_body(masked, index)
        if opening == -1:
            continue
        closing = _matching_brace(masked, opening)
        if closing == -1:
            continue
        start = attribute_start if attributes else match.start()
        yield tuple(module for module, _ in modules), name.group(0), attributes, start, closing
        index = closing + 1


def _libtest_name(prefix: str, modules: tuple[str, ...], name: str) -> str:
    return "::".join([*([prefix] if prefix else []), *modules, name])


def rust_test_names(
    path: str, source: str, *, module: str | None = None, masked: str | None = None
) -> tuple[str, ...]:
    """The libtest name of every `#[test]` function one Rust file declares.

    What `rust_checks` names, without reading bodies or budgets: for a reader
    that only needs the names of a whole package's tests. `module` is where the
    file is really compiled, as `rust_module_paths` reads it, and `masked` is
    `mask_rust(source)`'s text, when the caller has it already.
    """

    prefix = rust_module_path(path) if module is None else module
    if prefix is None:
        return ()
    if masked is None:
        masked, _comment = mask_rust(source)
    return tuple(_libtest_name(prefix, modules, name)
                 for modules, name, _attributes, _start, _closing in _rust_test_functions(masked))


def rust_checks(
    path: str,
    source: str,
    *,
    package: str,
    tier: str,
    container: str,
    module: str | None = None,
    changed_lines: frozenset[float] | None = None,
) -> tuple[Check, ...]:
    """Every `#[test]` function one Rust file declares, by its libtest name.

    `module` is where the file is really compiled, as `rust_module_paths`
    reads it; without one the file's path stands in for it.
    """

    prefix = rust_module_path(path) if module is None else module
    if prefix is None:
        return ()
    masked, comment = mask_rust(source)
    checks: list[Check] = []
    for modules, name, attributes, start, closing in _rust_test_functions(masked):
        if changed_lines is not None and not _touches_lines(
            source.count("\n", 0, start) + 1,
            source.count("\n", 0, closing) + 1,
            changed_lines,
        ):
            continue
        body = _rust_body(source, comment, start, closing + 1)
        libtest = _libtest_name(prefix, modules, name)
        selector = f"{package}::{libtest}"
        checks.append(
            Check(
                identity=check_identity(tier, selector),
                tier=tier,
                selector=libtest,
                container=container,
                source_path=path,
                body=body,
                budgets=rust_budgets(source, body),
                excluded=(
                    "the check declares #[ignore], so the gate never executes it"
                    if any(
                        attribute == "ignore" or attribute.startswith("ignore =")
                        for attribute in attributes
                    )
                    else None
                ),
            )
        )
    return tuple(checks)


def _matching_bracket(masked: str, opening: int) -> int:
    depth = 0
    for index in range(opening, len(masked)):
        if masked[index] == "[":
            depth += 1
        elif masked[index] == "]":
            depth -= 1
            if depth == 0:
                return index
    return -1


def _skip_space(masked: str, index: int) -> int:
    while index < len(masked) and masked[index].isspace():
        index += 1
    return index


def _function_body(masked: str, index: int) -> int:
    """The `{` that opens a function body, skipping its parameters and bounds."""

    length = len(masked)
    while index < length:
        character = masked[index]
        if character in "([":
            closer = ")" if character == "(" else "]"
            depth = 0
            while index < length:
                if masked[index] == character:
                    depth += 1
                elif masked[index] == closer:
                    depth -= 1
                    if depth == 0:
                        index += 1
                        break
                index += 1
            continue
        if character == "{":
            return index
        if character == ";":
            # A trait or extern declaration with no body of its own.
            return -1
        index += 1
    return -1


def rust_budgets(source: str, body: str) -> tuple[tuple[str, float], ...]:
    """Durations stated inside the check, plus this file's budget constants."""

    found: list[tuple[str, float]] = []
    for name, value in _RUST_CONSTANT.findall(source):
        if _is_budget_name(name):
            try:
                found.append((name, float(value.replace("_", ""))))
            except ValueError:
                continue
    for unit, value in _RUST_DURATION.findall(body):
        try:
            found.append((f"from_{unit}", float(value.replace("_", ""))))
        except ValueError:
            continue
    return tuple(found)


# ---------------------------------------------------------------------------
# Where a Rust file of a checkout is compiled, and which package owns it
# ---------------------------------------------------------------------------

#: Crates that exist only for the repository apps; their tests are app tests.
APPS_COMMONS_PREFIX = "crates/apps/"


class RustModules:
    """Where each Rust file of a package is compiled, in one revision or the checkout.

    A libtest name is the module a test is compiled into, and that is decided
    by the package's targets and every `mod`, `#[path]` and `include!` between
    them and the file, not by the file's own path. Each package is walked once
    per revision, however many of its files are named. A revision is read
    through one `git cat-file --batch`, because a walk visits every module of
    its package and a process per file would cost more than the walk.
    """

    def __init__(self, root: Path, base: str) -> None:
        self.root = root
        self.base = base
        self._walked: dict[tuple[bool, str], dict[str, tuple[str, ...]]] = {}
        self._reader: subprocess.Popen[bytes] | None = None

    def module(self, directory: str, path: str, *, at_base: bool) -> str | None:
        """The module `path` is compiled as, or `None` if no target reaches it."""

        key = (at_base, directory)
        if key not in self._walked:
            self._walked[key] = self._walk(directory, at_base)
        names = self._walked[key].get(path)
        return names[0] if names else None

    def close(self) -> None:
        if self._reader is None:
            return
        reader, self._reader = self._reader, None
        try:
            assert reader.stdin is not None
            reader.stdin.close()
        except OSError:
            pass
        try:
            reader.wait(timeout=10)
        except subprocess.TimeoutExpired:
            reader.kill()
            reader.wait()
        if reader.stdout is not None:
            reader.stdout.close()

    def _walk(self, directory: str, at_base: bool) -> dict[str, tuple[str, ...]]:
        files = self._files(directory, at_base)
        read = self._read_base if at_base else self._read_head
        manifest = read(f"{directory}/Cargo.toml" if directory else "Cargo.toml") or ""
        roots = rust_crate_roots(directory, manifest, files)
        return rust_module_paths(roots, read)

    def _files(self, directory: str, at_base: bool) -> tuple[str, ...]:
        scope = directory or "."
        command = (
            ["ls-tree", "-r", "-z", "--name-only", self.base, "--", scope]
            if at_base
            else ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", scope]
        )
        environment = os.environ.copy()
        environment["GIT_OPTIONAL_LOCKS"] = "0"
        result = subprocess.run(
            ["git", "-C", os.fspath(self.root), *command],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
            env=environment,
        )
        if result.returncode != 0:
            return ()
        return tuple(
            entry.decode("utf-8", errors="replace")
            for entry in result.stdout.split(b"\0")
            if entry.endswith(b".rs")
        )

    def _read_head(self, path: str) -> str | None:
        try:
            return (self.root / path).read_text(encoding="utf-8", errors="replace")
        except (OSError, ValueError):
            return None

    def _read_base(self, path: str) -> str | None:
        if "\n" in path:
            return None
        if self._reader is None:
            environment = os.environ.copy()
            environment["GIT_OPTIONAL_LOCKS"] = "0"
            self._reader = subprocess.Popen(
                ["git", "-C", os.fspath(self.root), "cat-file", "--batch"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                env=environment,
            )
        reader = self._reader
        assert reader.stdin is not None and reader.stdout is not None
        try:
            reader.stdin.write(f"{self.base}:{path}\n".encode("utf-8"))
            reader.stdin.flush()
            header = reader.stdout.readline().split()
        except OSError:
            self.close()
            return None
        if header[-1:] in ([b"missing"], [b"ambiguous"]):
            return None
        if len(header) != 3 or not header[2].isdigit():
            # Not an answer this reader knows how to skip past, so nothing
            # after it could be trusted either. The next read starts afresh.
            self.close()
            return None
        content = reader.stdout.read(int(header[2]))
        reader.stdout.read(1)
        # A tree where a file was asked for is no file.
        return content.decode("utf-8", errors="replace") if header[1] == b"blob" else None


def cargo_package(root: Path, path: str) -> tuple[str, str, Path] | None:
    """The package name, tier and manifest directory owning one Rust file."""

    current = (root / path).parent
    while True:
        manifest = current / "Cargo.toml"
        if manifest.is_file():
            try:
                document = tomllib.loads(manifest.read_text(encoding="utf-8"))
            except (OSError, tomllib.TOMLDecodeError):
                return None
            name = document.get("package", {}).get("name")
            if isinstance(name, str) and name:
                relative = current.relative_to(root).as_posix()
                tier = (
                    TIER_APP
                    if relative.startswith(f"{APPS_DIRECTORY}/") or relative.startswith(APPS_COMMONS_PREFIX)
                    else TIER_ROOT
                )
                return name, tier, current
        if current == root or current.parent == current:
            return None
        current = current.parent


# ---------------------------------------------------------------------------
# The VM tier: declared cases, and which `verify_*` functions each one reaches.
# ---------------------------------------------------------------------------


#: Where every VM case is declared.
REGISTRY_PATH = "tests/vm/vm_acceptance/registry.py"
# The class a case's `resources=` names one member of.
SCENARIO_RESOURCES = "ScenarioResources"


@dataclass(frozen=True)
class VmCaseDeclaration:
    """One `VmCase(...)` as `tests/vm/vm_acceptance/registry.py` declares it."""

    mode: str
    case_id: str
    #: The scenario phase function the case runs, by its bare name.
    phase: str
    #: Comment-free, normalized text of the declaration itself. A case whose
    #: prerequisites, fixtures or applications changed is a changed case.
    declaration: str
    #: The same phase as the declaration writes it — `appearance.appearance_phase`
    #: — because only the declaring module's imports say which function of that
    #: name it means.
    phase_reference: str = ""
    #: The `ScenarioResources` member this case declares, by member name, or
    #: empty for an unmigrated case that owns its verifiers directly. It is
    #: what says which fixture backend, fixtures facade and experiment table
    #: the runner binds, and therefore which assertions the case runs.
    resources: str = ""
    #: `VmCaseKind.STRESS` cases are never acceptance cases, so they can never
    #: fail the gate and are not admitted or refused.
    stress: bool = False
    #: A case declared `VmRepetition.ENDS_THE_MACHINE` powers the guest off,
    #: requiring a fresh QEMU process for the next snapshot restore.
    ends_the_machine: bool = False
    #: The fixtures the case is handed, as written: `VmFixture.NAME`. Host
    #: deadline checks inspect only these; resource ownership also inspects
    #: every prerequisite and producer output in the selected closure.
    requires: tuple[str, ...] = ()
    #: Resource-bearing producer outputs also need snapshot ownership support.
    provides: tuple[str, ...] = ()
    #: Exact dependency names define the same prerequisite closure as the runner.
    depends_on: tuple[str, ...] = ()
    checks: tuple[str, ...] = ()


def _call_name(node: ast.AST) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def vm_case_declarations(
    registry_source: str, *, changed_lines: frozenset[float] | None = None
) -> tuple[VmCaseDeclaration, ...]:
    """Read every declared case straight out of the registry's own source.

    Reading the source rather than importing the package keeps the selector a
    pure text operation that can be pointed at either revision of a candidate.
    `tests/vm/test_check_identity.py` holds this reading against the registry
    the harness actually imports, so the two cannot drift apart.
    """

    try:
        tree = ast.parse(registry_source)
    except SyntaxError:
        return ()
    declarations: list[VmCaseDeclaration] = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call) or _call_name(node.func) != "VmScenarioGraph":
            continue
        if not node.args or not isinstance(node.args[0], ast.Constant):
            continue
        mode = node.args[0].value
        if not isinstance(mode, str):
            continue
        for case in ast.walk(node):
            if not isinstance(case, ast.Call) or _call_name(case.func) != "VmCase":
                continue
            if not _python_touches_lines(case, changed_lines):
                continue
            if len(case.args) < 2 or not isinstance(case.args[0], ast.Constant):
                continue
            case_id = case.args[0].value
            phase = _call_name(case.args[1])
            if not isinstance(case_id, str) or phase is None:
                continue
            rendered = _normalize(ast.unparse(case))
            requires: tuple[str, ...] = ()
            provides: tuple[str, ...] = ()
            depends_on: tuple[str, ...] = ()
            resources = ""
            checks = ()
            for keyword in case.keywords:
                if keyword.arg == "resources":
                    declared = keyword.value
                    if (isinstance(declared, ast.Attribute)
                            and _call_name(declared.value) == SCENARIO_RESOURCES):
                        resources = declared.attr
                    elif not isinstance(declared, ast.Constant) or declared.value is not None:
                        raise ValueError(
                            f"VM case {mode}/{case_id} declares resources as "
                            f"{ast.unparse(declared)}, which the selector cannot resolve "
                            f"to one {SCENARIO_RESOURCES} member"
                        )
                if keyword.arg == "checks":
                    if not isinstance(keyword.value, ast.Tuple):
                        raise ValueError(f"VM case {mode}/{case_id} has nonliteral checks")
                    names = []
                    for check in keyword.value.elts:
                        if (not isinstance(check, ast.Call) or _call_name(check.func) != "VmCheck"
                                or len(check.args) != 2 or check.keywords
                                or not isinstance(check.args[0], ast.Constant)
                                or not isinstance(check.args[0].value, str)
                                or not isinstance(check.args[1], (ast.Name, ast.Attribute))):
                            raise ValueError(f"VM case {mode}/{case_id} has invalid named check")
                        names.append(check.args[0].value)
                    if len(names) != len(set(names)):
                        raise ValueError(f"VM case {mode}/{case_id} repeats a named check")
                    checks = tuple(names)
                if keyword.arg in {"requires", "provides", "depends_on"}:
                    if not isinstance(keyword.value, (ast.Tuple, ast.List)):
                        raise ValueError(f"VM case {mode}/{case_id} has nonliteral {keyword.arg}")
                    elements = keyword.value.elts
                    if keyword.arg == "depends_on":
                        if any(not isinstance(element, ast.Constant)
                               or not isinstance(element.value, str) for element in elements):
                            raise ValueError(f"VM case {mode}/{case_id} has nonliteral dependencies")
                        depends_on = tuple(element.value for element in elements)
                    elif keyword.arg == "requires":
                        requires = tuple(ast.unparse(element) for element in elements)
                    else:
                        provides = tuple(ast.unparse(element) for element in elements)
            declarations.append(
                VmCaseDeclaration(
                    mode=mode,
                    case_id=case_id,
                    phase=phase,
                    phase_reference=ast.unparse(case.args[1]),
                    resources=resources,
                    declaration=rendered,
                    stress="VmCaseKind.STRESS" in rendered,
                    ends_the_machine="VmRepetition.ENDS_THE_MACHINE" in rendered,
                    requires=requires,
                    provides=provides,
                    depends_on=depends_on,
                    checks=checks,
                )
            )
    return tuple(declarations)


def vm_check(declaration: VmCaseDeclaration, *, source_path: str) -> Check:
    selector = f"{declaration.mode}/{declaration.case_id}"
    return Check(
        identity=check_identity(TIER_VM, selector),
        tier=TIER_VM,
        selector=declaration.case_id,
        container=declaration.mode,
        source_path=source_path,
        body=declaration.declaration,
        excluded=(
            "the case is declared VmCaseKind.STRESS, so no acceptance route runs it"
            if declaration.stress
            else None
        ),
    )


@dataclass
class BudgetChange:
    """A budget this candidate widened, named beside what it was."""

    name: str
    before: float
    after: float

    def dictionary(self) -> dict[str, object]:
        return {"name": self.name, "before": self.before, "after": self.after}


def widened_budgets(
    before: tuple[tuple[str, float], ...], after: tuple[tuple[str, float], ...]
) -> tuple[BudgetChange, ...]:
    """Which of a check's budgets this candidate made larger.

    Values are compared by name in declaration order, so two deadlines written
    with the same keyword stay distinguishable. A budget that only appears in
    the candidate is not a widening: it is new, and the repetitions are what
    say whether it is enough.
    """

    grouped: dict[str, list[float]] = {}
    for name, value in before:
        grouped.setdefault(name, []).append(value)
    counts: dict[str, int] = {}
    changes: list[BudgetChange] = []
    for name, value in after:
        position = counts.get(name, 0)
        counts[name] = position + 1
        previous = grouped.get(name, [])
        if position < len(previous) and value > previous[position]:
            changes.append(BudgetChange(name, previous[position], value))
    return tuple(changes)

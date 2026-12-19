"""Rust source stays inside its own Cargo package: a `make tree-check` rule.

A `#[path = "..."]` module or an `include!` of another package's file compiles
that file a second time, as part of a package that never declared it: Cargo
does not know the edge, so neither do the dependency graph, the package
boundary tests (`tests/vm/test_desktop_package.py`,
`tests/vm/test_mutator_package.py`), feature selection, the lockfile or the
privilege and replaceability boundaries built on them. Shared code is a
package another package depends on in its `Cargo.toml`. `make tree-check`,
which runs first in every gate, the Flake Gate and the flake hunt, runs this
check (`scripts/test_jobs.py check`); `tests/vm/test_cross_package_path_check.py`
tests it and holds the repository to it.

What it refuses
===============

In SeedDesk's own Rust sources (`scanned` says which files), a module path
attribute (`#[path = "..."]`, also inside `#[cfg_attr(..., path = "...")]`) on
a `mod` declaration, or an `include!` of a literal path or of one below
`env!("CARGO_MANIFEST_DIR")`, whose file lies outside the package of the file
that names it. A file's package is the one whose `Cargo.toml` is nearest above
it. A path that leaves the checkout or is absolute is refused too: it names no
package of this tree. There are no exceptions.

The same package's files stay free to name each other: an outlined test
module (`#[path = "foo_tests.rs"]`), a build script compiling a module of its
own `src/`, or a test target's shared `../tests/mod.rs`.

How a path is read
==================

As rustc reads it. Outside an inline module, a module path is relative to the
directory of the file holding it. Inside inline modules (`mod a { mod b {
#[path = ...] mod c; } }`) it is relative to that directory joined with the
inline modules' names, and in a file that is not a module root (`lib.rs`,
`main.rs`, `mod.rs`) also with the file's own name first; since a crate root
or a file loaded by a path attribute can carry any name, such a file is read
both ways and refused if either reading leaves the package. An `include!` is
relative to the directory of the file holding it.

What it cannot see
==================

It reads attributes and includes as written: a path built by a macro, an
include of a file another environment variable names (which
`scripts/compiled_input_check.py` governs) and an include of a build script's
output (`OUT_DIR`, below the package's own build) pass. Data compiled in with
`include_str!` or `include_bytes!` is no Rust source and is not read here.
"""

from __future__ import annotations

from pathlib import PurePosixPath
import posixpath
from typing import Iterable, Mapping

from clippy_early import Tokens, Unreadable, tokenize
from root_boundary import rust_string
from tree_check_rule import TreeCheckRule

RULE = ("Rust source compiled into another package than its own, which Cargo, the dependency graph and every "
        "package boundary built on it cannot see: move the shared file into a package both depend on in their "
        "Cargo.toml (a small library crate, or a dev-dependency for test support) instead of naming it by path")
#: Sources that are not SeedDesk's own: vendored crates and the apps of the
#: asset repositories a host names, which SeedDesk records nothing about.
FOREIGN = ("third-party/", "app-repositories/")
MANIFEST = "Cargo.toml"
#: The files rustc reads nested module paths from their own directory, rather
#: than from a directory named after them.
MODULE_ROOTS = frozenset({"lib.rs", "main.rs", "mod.rs"})


def _own(path: str) -> bool:
    return not path.startswith(FOREIGN) and "/third-party/" not in path


def scanned(paths: Iterable[str]) -> list[str]:
    """SeedDesk's own Rust sources, and the manifests that say which package
    each lies in: every `.rs` file and `Cargo.toml` outside `FOREIGN`."""
    return [path for path in paths if _own(path)
            and (path.endswith(".rs") or PurePosixPath(path).name == MANIFEST)]


def settle(contents: Mapping[str, bytes]) -> dict[str, tuple[str, ...]]:
    """The directory of every package in the scanned files, the checkout's own
    as "": what `findings` reads each file's package from."""
    directories = {posixpath.dirname(path) for path in contents if PurePosixPath(path).name == MANIFEST}
    return {"packages": tuple(sorted(directories))}


def package_of(path: str, packages: Iterable[str]) -> str | None:
    """The directory of the package `path` lies in, or None outside every one."""
    found = None
    for directory in packages:
        if (directory == "" or path.startswith(directory + "/")) and (found is None or len(directory) > len(found)):
            found = directory
    return found


def _resolved(directory: str, value: str) -> str | None:
    """`value` read relative to `directory`, or None when it is absolute or
    leaves the checkout."""
    if value.startswith("/") or "\\" in value:
        return None
    result = posixpath.normpath(posixpath.join(directory, value))
    if result == ".." or result.startswith("../") or result.startswith("/"):
        return None
    return result


def _inline_modules(tokens: Tokens) -> list[tuple[int, int, str]]:
    """Every inline module `mod name { ... }`, as (open, close, name)."""
    found = []
    for index, word in enumerate(tokens.text):
        if (word == "mod" and tokens.kind[index] == "i" and tokens.ident(index + 1)
                and tokens.at(index + 2) == "{" and index + 2 in tokens.partner):
            found.append((index + 2, tokens.partner[index + 2], tokens.at(index + 1)))
    return found


def _declares_module(tokens: Tokens, after: int) -> bool:
    """Whether the item following an attribute that ends before `after` is a
    `mod` declaration, past further outer attributes and a visibility."""
    cursor = after
    while tokens.at(cursor) == "#" and tokens.at(cursor + 1) == "[" and cursor + 1 in tokens.partner:
        cursor = tokens.partner[cursor + 1] + 1
    if tokens.at(cursor) == "pub":
        cursor += 1
        if tokens.at(cursor) == "(" and cursor in tokens.partner:
            cursor = tokens.partner[cursor] + 1
    return tokens.at(cursor) == "mod"


def _module_paths(tokens: Tokens) -> list[tuple[int, str]]:
    """Every module path attribute, as (the index of its string, the path)."""
    found = []
    for index, word in enumerate(tokens.text):
        if word != "#" or tokens.at(index + 1) != "[" or index + 1 not in tokens.partner:
            continue
        open_, close = index + 1, tokens.partner[index + 1]
        # `#[path = "..."]` itself, or one `cfg_attr` argument that is it.
        candidates = []
        if tokens.at(open_ + 1) == "path":
            candidates.append(open_ + 1)
        elif tokens.at(open_ + 1) == "cfg_attr" and tokens.at(open_ + 2) == "(" and open_ + 2 in tokens.partner:
            depth_open = open_ + 2
            cursor = depth_open + 1
            while cursor < tokens.partner[depth_open]:
                if tokens.at(cursor) in ("(", "[", "{") and cursor in tokens.partner:
                    cursor = tokens.partner[cursor] + 1
                    continue
                if tokens.at(cursor) == "," and tokens.at(cursor + 1) == "path":
                    candidates.append(cursor + 1)
                cursor += 1
        for name in candidates:
            if (tokens.at(name + 1) == "=" and tokens.kind[name + 2:name + 3] == ["s"]
                    and name + 2 < close and _declares_module(tokens, close + 1)):
                found.append((name + 2, rust_string(tokens.at(name + 2))))
    return found


def _includes(tokens: Tokens) -> list[tuple[int, str, bool]]:
    """Every `include!` this check reads, as (the index of its path string,
    the path, whether it is below the package directory rather than the file's)."""
    found = []
    for index, word in enumerate(tokens.text):
        if word != "include" or tokens.at(index + 1) != "!" or tokens.at(index + 2) != "(":
            continue
        open_ = index + 2
        close = tokens.partner.get(open_)
        if close is None:
            continue
        if close == open_ + 2 and tokens.kind[open_ + 1] == "s":
            found.append((open_ + 1, rust_string(tokens.at(open_ + 1)), False))
            continue
        # concat!(env!("CARGO_MANIFEST_DIR"), "...", ...): literals after the package directory.
        if (tokens.at(open_ + 1) == "concat" and tokens.at(open_ + 2) == "!" and tokens.at(open_ + 3) == "("
                and tokens.at(open_ + 4) == "env" and tokens.at(open_ + 5) == "!"
                and tokens.at(open_ + 6) == "(" and tokens.kind[open_ + 7:open_ + 8] == ["s"]
                and rust_string(tokens.at(open_ + 7)) == "CARGO_MANIFEST_DIR"
                and tokens.at(open_ + 8) == ")"):
            end = tokens.partner.get(open_ + 3)
            parts, cursor, literal = [], open_ + 9, True
            while end is not None and cursor < end:
                if tokens.at(cursor) == ",":
                    cursor += 1
                    continue
                if tokens.kind[cursor] != "s":
                    literal = False
                    break
                parts.append(rust_string(tokens.at(cursor)))
                cursor += 1
            if literal and end is not None:
                found.append((open_ + 7, "".join(parts).lstrip("/"), True))
    return found


def _bases(path: str, tokens: Tokens, index: int, inline: list[tuple[int, int, str]]) -> list[str]:
    """The directories a module path attribute at token `index` can be relative to."""
    directory = posixpath.dirname(path)
    names = [name for open_, close, name in sorted(inline) if open_ < index < close]
    if not names:
        return [directory]
    nested = posixpath.join(directory, *names)
    if PurePosixPath(path).name in MODULE_ROOTS:
        return [nested]
    return [nested, posixpath.join(directory, PurePosixPath(path).stem, *names)]


def _described(package: str | None) -> str:
    if package is None:
        return "no package"
    return "the checkout's own package (Cargo.toml)" if package == "" else f"package {package}/"


def rust_findings(path: str, source: str, packages: Iterable[str]) -> list[tuple[str, str]]:
    """Every module path and include leaving `path`'s package, as (finding, rule)."""
    packages = tuple(packages)
    own = package_of(path, packages)
    tokens = tokenize(source)
    inline = _inline_modules(tokens)
    found = []

    def judge(index: int, kind: str, value: str, bases: list[str]) -> None:
        line = tokens.line[index]
        for base in bases:
            target = _resolved(base, value)
            if target is None:
                found.append((f"{path}:{line}: {kind} {value!r} names a file outside the checkout", RULE))
                return
            other = package_of(target, packages)
            if other != own:
                found.append((f"{path}:{line}: {kind} {value!r} names {target}, which lies in "
                               f"{_described(other)}, not in this file's {_described(own)}", RULE))
                return

    for index, value in _module_paths(tokens):
        judge(index, "#[path]", value, _bases(path, tokens, index, inline))
    for index, value, below_package in _includes(tokens):
        base = (own or "") if below_package else posixpath.dirname(path)
        judge(index, "include!", value, [base])
    return found


def findings(path: str, content: bytes, *, packages: Iterable[str] = ()) -> list[tuple[str, str]]:
    """Every refused module path or include in one file, as (finding, rule)."""
    if PurePosixPath(path).name == MANIFEST:
        return []
    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", "its module paths cannot be checked")]
    try:
        return rust_findings(path, source, packages)
    except (Unreadable, ValueError) as error:
        return [(f"{path}: {error}", "its module paths cannot be checked")]


_DRIVER = TreeCheckRule(scanned, findings=findings, settle=settle, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

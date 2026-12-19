"""
Pre-compile check in make tree-check catching common Clippy 1.99 (rust-toolchain.toml) and rustc
refusals on changed files before slow Clippy jobs run.
Fires only where source text proves type/mutability requirements and respects cfg,
#[allow]/#[expect], and target scope; Clippy remains authoritative (tests/vm/test_clippy_early.py
covers the whole tree).
"""

from __future__ import annotations

from array import array
import bisect
from dataclasses import dataclass, field
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
from sys import intern
import tomllib
from typing import Callable, Iterable, Mapping

# The clippy.toml the root package and the crates below crates/ read, and the
# one Clippy reads for every repository app (`CLIPPY_CONF_DIR` in scripts/cargo.sh).
ROOT_CONFIGURATION = "root"
APPS_CONFIGURATION = "apps"

# Clippy's groups, so an `#[allow(clippy::<group>)]` covers its members too.
GROUPS = {
    "disallowed_methods": "style",
    "type_complexity": "complexity",
    "items_after_test_module": "style",
    "cloned_ref_to_slice_refs": "perf",
    "chunks_exact_to_as_chunks": "style",
    "manual_is_multiple_of": "complexity",
    "collapsible_if": "style",
}

# rustc's lints the Clippy jobs refuse as warnings, with the group an
# `#[allow(unused)]` covers them by.
RUSTC_LINTS = {
    "unused_imports": "unused",
    "dead_code": "unused",
}

# What each configuration refuses, by the full path Clippy resolves a path to.
# Pauses are scripts/sleep_check.py's; method calls (`instant.elapsed()`,
# `file.lock()`) need the receiver's type and are left to Clippy.
_WRITES = {
    "std::fs::write": "use seeddesk_atomic_file::write; a write that must happen in place carries "
                      "#[allow(clippy::disallowed_methods)] // atomic-write: exempt <reason>",
    "std::fs::File::create": "use seeddesk_atomic_file::Replacing; a file that must be filled in place carries "
                             "#[allow(clippy::disallowed_methods)] // atomic-write: exempt <reason>",
}
_CLOCK = "read time through seeddesk_core::clock and name its kind (clippy.toml)"
_FLOCK = "hold the lock through HeldFlock, which ends it for every copy of its descriptor (clippy.toml)"
DISALLOWED = {
    ROOT_CONFIGURATION: {
        **_WRITES,
        "std::time::Instant::now": _CLOCK,
        "std::time::SystemTime::now": _CLOCK,
        "libc::clock_gettime": _CLOCK,
        "libc::gettimeofday": _CLOCK,
        "libc::time": _CLOCK,
        "libc::localtime": _CLOCK,
        "libc::localtime_r": _CLOCK,
        "libc::mktime": _CLOCK,
        "libc::flock": _FLOCK,
    },
    APPS_CONFIGURATION: {
        **_WRITES,
        "libc::flock": "hold the lock through seeddesk_app_commons::lock::HeldLock (apps/clippy.toml)",
        "rustix::fs::flock": "hold the lock through seeddesk_app_commons::lock::HeldLock (apps/clippy.toml)",
    },
}
# Fast-path regex of refused call names; files matching none (directly or via import) are skipped.
_REFUSED_NAMES = r"(?:clock_gettime|gettimeofday|time|localtime|localtime_r|mktime|flock)\b"
_DISALLOWED_HINT = re.compile(r"fs::write|File::create|Instant::now|SystemTime::now|"
                              rf"libc::{_REFUSED_NAMES}|rustix::fs::flock|fs::\{{[^}}]*\bwrite\b|"
                              rf"libc::\{{[^}}]*\b{_REFUSED_NAMES}|rustix::fs::\{{[^}}]*\bflock\b|"
                              r"std::(?:fs|time)::\*|\b(?:fs|time|File|Instant|SystemTime|libc|rustix)\s+as\s+\w")

TYPE_COMPLEXITY_THRESHOLD = 250
# The most modules below a file `unused_imports` reads for uses of its imports.
DESCENDANTS_READ = 32
# The releases the suggested replacements need: below them Clippy says nothing.
AS_CHUNKS = (1, 88)
IS_MULTIPLE_OF = (1, 87)
LET_CHAINS = (1, 88)

RULES = {
    "disallowed_methods": "Clippy refuses this call (clippy.toml)",
    "type_complexity": ("Clippy refuses a type this complex: name its parts with `type` definitions or a struct "
                        "(clippy::type_complexity)"),
    "items_after_test_module": ("Clippy refuses items after the test module: move them above it "
                                "(clippy::items_after_test_module)"),
    "cloned_ref_to_slice_refs": ("Clippy refuses a one-element slice of a clone: use std::slice::from_ref(&x) "
                                 "(clippy::cloned_ref_to_slice_refs)"),
    "chunks_exact_to_as_chunks": ("Clippy refuses chunks_exact with a constant size: use as_chunks::<N>() "
                                  "(clippy::chunks_exact_to_as_chunks)"),
    "manual_is_multiple_of": ("Clippy refuses `% n == 0` on unsigned integers: use .is_multiple_of(n) "
                              "(clippy::manual_is_multiple_of)"),
    "collapsible_if": ("Clippy refuses an `if` whose block is only another `if`: join the conditions with && "
                       "(clippy::collapsible_if)"),
    "unused_imports": ("the Clippy jobs refuse an import nothing uses: remove it, or move it into the code that "
                       "needs it, such as the test module (unused_imports)"),
    "dead_code": ("the Clippy jobs refuse a function the build without tests never calls: move it into the test "
                  "module or mark it #[cfg(test)] (dead_code)"),
}



_TOKEN = re.compile(r"""\s*(?:
  (?P<lc>//[^\n]*)
| (?P<bc>/\*)
| (?P<rs>(?:br|cr|r)\#*")
| (?P<s>(?:b|c)?"(?:[^"\\]|\\.)*")
| (?P<c>b?'(?:[^'\\\n]|\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|.))')
| (?P<l>'(?:r\#)?[^\W\d]\w*)
| (?P<n>[0-9][0-9a-zA-Z_]*(?:\.[0-9][0-9a-zA-Z_]*)?)
| (?P<i>(?:r\#)?[^\W\d]\w*)
| (?P<p>::|->|=>|==|!=|<=|>=|&&|\|\||\.\.=|\.\.\.|\.\.|\S)
)""", re.S | re.X)
_OPEN = {"(": ")", "[": "]", "{": "}"}
_CLOSE = {")": "(", "]": "[", "}": "{"}


class Unreadable(ValueError):
    """Text this reader cannot take apart; Clippy will say what it is."""


class Tokens:
    """A Rust file as tokens, comments dropped, with matching brackets."""

    __slots__ = ("source", "kind", "text", "start", "end", "partner", "_newlines")

    def __init__(self, source: str):
        self.source = source
        # Offsets in arrays and texts interned: a whole tree's tokens fit in a few hundred megabytes.
        self.kind: list[str] = []
        self.text: list[str] = []
        self.start = array("l")
        self.end = array("l")
        self.partner: dict[int, int] = {}
        self._newlines: list[int] | None = None

    def __len__(self) -> int:
        return len(self.text)

    def at(self, index: int) -> str:
        return self.text[index] if 0 <= index < len(self.text) else ""

    def ident(self, index: int) -> bool:
        return 0 <= index < len(self.text) and self.kind[index] == "i"

    @property
    def line(self) -> "_Lines":
        return _Lines(self)


class _Lines:
    """`tokens.line[index]`: the line a token starts on, counted only when asked."""

    __slots__ = ("tokens",)

    def __init__(self, tokens: Tokens):
        self.tokens = tokens

    def __getitem__(self, index: int) -> int:
        tokens = self.tokens
        if tokens._newlines is None:
            tokens._newlines = [found.start() for found in re.finditer("\n", tokens.source)]
        return bisect.bisect_left(tokens._newlines, tokens.start[index]) + 1


_KINDS = {"s": "s", "c": "c", "l": "l", "n": "n", "i": "i", "p": "p"}


def tokenize(source: str) -> Tokens:
    tokens = Tokens(source)
    kind, text, starts, ends, partner = tokens.kind, tokens.text, tokens.start, tokens.end, tokens.partner
    position, length = 0, len(source)
    stack: list[int] = []
    match = _TOKEN.match
    while position < length:
        found = match(source, position)
        if found is None:
            break
        group = found.lastgroup
        start, end = found.span(group)
        if group == "lc":
            position = end
            continue
        if group == "bc":
            depth, cursor = 1, end
            while depth:
                close = source.find("*/", cursor)
                if close < 0:
                    raise Unreadable("an unterminated block comment")
                opening = source.find("/*", cursor, close)
                if opening >= 0:
                    depth, cursor = depth + 1, opening + 2
                else:
                    depth, cursor = depth - 1, close + 2
            position = cursor
            continue
        if group == "rs":
            hashes = source.count("#", start, end)
            close = source.find('"' + "#" * hashes, end)
            if close < 0:
                raise Unreadable("an unterminated raw string")
            end, token_kind = close + 1 + hashes, "s"
        else:
            token_kind = _KINDS[group]
        value = intern(source[start:end])
        index = len(text)
        kind.append(token_kind)
        text.append(value)
        starts.append(start)
        ends.append(end)
        if token_kind == "p":
            if value in _OPEN:
                stack.append(index)
            elif value in _CLOSE:
                if not stack or text[stack[-1]] != _CLOSE[value]:
                    raise Unreadable(f"an unmatched {value!r}")
                opened = stack.pop()
                partner[opened] = index
                partner[index] = opened
        position = end
    if stack:
        raise Unreadable(f"an unclosed {text[stack[-1]]!r}")
    return tokens



_ITEM_KEYWORDS = {"fn", "struct", "enum", "union", "trait", "impl", "mod", "use", "const", "static", "type",
                  "extern", "macro_rules"}
_ITEM_QUALIFIERS = {"pub", "unsafe", "async", "default", "auto", "safe"}


def attribute_end(tokens: Tokens, index: int) -> int | None:
    if tokens.at(index) != "#":
        return None
    bracket = index + 2 if tokens.at(index + 1) == "!" else index + 1
    if tokens.at(bracket) != "[":
        return None
    return tokens.partner[bracket] + 1


def skip_attributes(tokens: Tokens, index: int) -> int:
    while (after := attribute_end(tokens, index)) is not None and tokens.at(index + 1) != "!":
        index = after
    return index


def item_start(tokens: Tokens, index: int) -> int | None:
    cursor = index
    while True:
        word = tokens.at(cursor)
        if word == "pub":
            cursor += 1
            if tokens.at(cursor) == "(":
                cursor = tokens.partner[cursor] + 1
        elif word in _ITEM_QUALIFIERS or (word == "const" and tokens.at(cursor + 1) in ("fn", "unsafe", "async")):
            cursor += 1
        elif word == "extern" and tokens.kind[cursor + 1:cursor + 2] == ["s"]:
            cursor += 2
        else:
            break
    if tokens.at(cursor) in _ITEM_KEYWORDS and tokens.ident(cursor):
        return cursor
    return None


def unit_end(tokens: Tokens, index: int, limit: int) -> int:
    """The index after the item, statement, field or arm starting at `index`
    (after its outer attributes), stopping at `limit`: what an outer attribute
    there covers. Where it cannot tell it reaches further, never shorter."""
    keyword = item_start(tokens, index)
    braced = keyword is not None and tokens.at(keyword) in ("fn", "struct", "enum", "union", "trait", "impl",
                                                             "mod", "macro_rules", "extern")
    cursor = index
    while cursor < limit:
        token = tokens.text[cursor]
        if token in _OPEN:
            close = tokens.partner[cursor]
            if braced and token == "{":
                return close + 1
            cursor = close + 1
            continue
        if token == ";":
            return cursor + 1
        if token == "," and keyword is None:
            return cursor + 1
        cursor += 1
    return limit


def enclosing(tokens: Tokens, index: int, opens: list[int]) -> tuple[int, int]:
    for open_ in reversed(opens):
        if open_ < index <= tokens.partner[open_]:
            return open_ + 1, tokens.partner[open_]
    return 0, len(tokens)


@dataclass
class Scope:

    start: int
    end: int
    # Lints an #[allow] or #[expect] covers here: `clippy::<lint>`, `clippy::<group>`, `clippy::all`, `warnings`.
    allowed: frozenset[str] = frozenset()
    cfg: tuple[Tokens, int, int] | None = None


def _attribute_parts(tokens: Tokens, open_: int) -> tuple[str, int, int]:
    close = tokens.partner[open_]
    cursor, name = open_ + 1, []
    while cursor < close and (tokens.kind[cursor] == "i" or tokens.text[cursor] == "::"):
        name.append(tokens.text[cursor])
        cursor += 1
    if cursor < close and tokens.text[cursor] == "(":
        return "".join(name), cursor + 1, tokens.partner[cursor]
    return "".join(name), cursor, cursor


def _lint_names(tokens: Tokens, start: int, end: int) -> set[str]:
    names, current = set(), []
    for index in range(start, end):
        token = tokens.text[index]
        if token == ",":
            names.add("".join(current))
            current = []
        elif tokens.kind[index] == "i" or token == "::":
            current.append(token)
        elif token in ("(", ")", "="):
            current = [] if token != ")" else current
    names.add("".join(current))
    return {name for name in names if name}


def allowed_by(tokens: Tokens, open_: int) -> set[str]:
    name, start, end = _attribute_parts(tokens, open_)
    if name in ("allow", "expect"):
        return _lint_names(tokens, start, end)
    if name == "cfg_attr":
        # `cfg_attr(predicate, allow(...))`: allowed in some build, which is
        # enough to stay silent.
        found = set()
        for index in range(start, end):
            if tokens.text[index] in ("allow", "expect") and tokens.at(index + 1) == "(":
                found |= _lint_names(tokens, index + 2, tokens.partner[index + 1])
        return found
    return set()


def covers(allowed: Iterable[str], lint: str) -> bool:
    names = set(allowed)
    if lint in RUSTC_LINTS:
        return bool(names & {lint, RUSTC_LINTS[lint], "warnings"})
    return bool(names & {f"clippy::{lint}", f"clippy::{GROUPS[lint]}", "clippy::all", "warnings"})


def scopes(tokens: Tokens) -> list[Scope]:
    found: list[Scope] = []
    opens: list[int] = [index for index, text in enumerate(tokens.text) if text in _OPEN]
    for index, token in enumerate(tokens.text):
        if token != "#":
            continue
        inner = tokens.at(index + 1) == "!"
        bracket = index + 2 if inner else index + 1
        if tokens.at(bracket) != "[":
            continue
        name, start, end = _attribute_parts(tokens, bracket)
        allowed = frozenset(allowed_by(tokens, bracket))
        cfg = (tokens, start, end) if name == "cfg" else (
            (tokens, bracket + 1, bracket + 2) if not inner and name == "test" and start == end else None)
        if not allowed and cfg is None:
            continue
        if inner:
            reach = enclosing(tokens, index, opens)
        else:
            after = tokens.partner[bracket] + 1
            target = skip_attributes(tokens, after)
            limit = enclosing(tokens, index, opens)[1]
            reach = (after, unit_end(tokens, target, limit))
        found.append(Scope(reach[0], reach[1], allowed, cfg))
    return found



@dataclass(frozen=True)
class Build:
    """One build a Clippy job makes of a file: with or without `cfg(test)`,
    and whether every feature is on (`True`) or which are on is unknown (`None`)."""

    test: bool
    features: bool | None = True


def evaluate(tokens: Tokens, start: int, end: int, build: Build) -> bool | None:
    """A `cfg` predicate under a build: True, False, or None where it depends
    on what this reader cannot know (an architecture, a feature set)."""
    value, cursor = _predicate(tokens, start, end, build)
    return value if cursor == end else None


def _predicate(tokens: Tokens, cursor: int, end: int, build: Build) -> tuple[bool | None, int]:
    word = tokens.at(cursor)
    if word in ("all", "any", "not") and tokens.at(cursor + 1) == "(":
        close = tokens.partner[cursor + 1]
        values, inner = [], cursor + 2
        while inner < close:
            value, inner = _predicate(tokens, inner, close, build)
            values.append(value)
            if tokens.at(inner) == ",":
                inner += 1
            elif inner != close:
                return None, end
        after = close + 1
        if word == "not":
            return (None if len(values) != 1 or values[0] is None else not values[0]), after
        if word == "all":
            return (False if False in values else None if None in values else True), after
        return (True if True in values else None if None in values else False), after
    if tokens.kind[cursor:cursor + 1] != ["i"]:
        return None, end
    cursor += 1
    if tokens.at(cursor) == "=" and tokens.kind[cursor + 1:cursor + 2] == ["s"]:
        key, value, cursor = word, tokens.text[cursor + 1].strip('"'), cursor + 2
        if key == "feature":
            return build.features, cursor
        if key == "target_os":
            return value == "linux", cursor
        if key == "target_family":
            return value == "unix", cursor
        return None, cursor
    known = {"test": build.test, "unix": True, "windows": False, "doc": False, "doctest": False, "miri": False,
             "clippy": True}
    return known.get(word), cursor



@dataclass(frozen=True)
class Package:

    directory: str
    configuration: str
    # Clippy runs over every target (`--all-targets`), or over the library and binaries only.
    all_targets: bool
    # Every feature on (`--all-features`), or which are on is unknown.
    all_features: bool
    edition: int = 2021
    rust_version: tuple[int, int] | None = None
    document: Mapping = field(default_factory=dict, compare=False, hash=False)

    def builds(self, target: str) -> tuple[Build, ...]:
        """Builds Clippy makes per target: lib/bin without cfg(test) (plus with cfg(test) when
        --all-targets is set), integration test/bench only as test, and build script on its own.
        """
        features = True if self.all_features else None
        if target == "build":
            return (Build(False, features),)
        if not self.all_targets:
            return (Build(False, features),) if target in ("lib", "bin") else ()
        if target in ("test", "bench"):
            return (Build(True, features),)
        return Build(False, features), Build(True, features)

    def meets(self, release: tuple[int, int]) -> bool:
        return self.rust_version is None or self.rust_version >= release


def _version(text: object) -> tuple[int, int] | None:
    if not isinstance(text, str):
        return None
    parts = re.match(r"(\d+)\.(\d+)", text)
    return (int(parts.group(1)), int(parts.group(2))) if parts else None


def package_of(directory: str, document: Mapping, configuration: str, all_targets: bool, all_features: bool,
               workspace: Mapping | None = None) -> Package:
    table = document.get("package", {}) if isinstance(document.get("package"), dict) else {}
    inherited = ((workspace or {}).get("workspace", {}) or {}).get("package", {}) or {}

    def value(key: str) -> object:
        entry = table.get(key)
        if isinstance(entry, dict) and entry.get("workspace"):
            return inherited.get(key)
        return entry

    edition = value("edition")
    return Package(directory, configuration, all_targets, all_features,
                   int(edition) if isinstance(edition, str) and edition.isdigit() else 2015,
                   _version(value("rust-version")), document)


def targets(package: Package, files: Iterable[str]) -> list[tuple[str, str]]:
    """Every crate root of a package as (path, kind): Cargo's own discovery
    plus the targets its manifest names."""
    prefix = "" if package.directory in ("", ".") else package.directory.rstrip("/") + "/"
    present = set(files)
    document = package.document
    roots: dict[str, str] = {}

    def add(path: str, kind: str) -> None:
        normalized = os.path.normpath(prefix + path).replace(os.sep, "/")
        if normalized in present:
            roots.setdefault(normalized, kind)

    library = document.get("lib", {}) if isinstance(document.get("lib"), dict) else {}
    add(library.get("path", "src/lib.rs"), "lib")
    for kind, table, automatic in (("bin", "bin", "src/bin"), ("test", "test", "tests"),
                                   ("example", "example", "examples"), ("bench", "bench", "benches")):
        for entry in document.get(table, []) or []:
            if isinstance(entry, dict) and isinstance(entry.get("path"), str):
                add(entry["path"], kind)
        if document.get("package", {}).get(f"auto{table}s", True) is not False:
            if kind == "bin":
                add("src/main.rs", "bin")
            base = prefix + automatic + "/"
            for path in present:
                if path.startswith(base):
                    rest = path[len(base):]
                    if rest.count("/") == 0 and rest.endswith(".rs"):
                        roots.setdefault(path, kind)
                    elif rest.count("/") == 1 and rest.endswith("/main.rs"):
                        roots.setdefault(path, kind)
    build = document.get("package", {}).get("build", "build.rs")
    if isinstance(build, str):
        add(build, "build")
    return list(roots.items())


@dataclass
class Placement:
    """How the Clippy jobs see one file: the builds that compile it, and the
    lints allowed over all of it from the modules above it."""

    package: Package
    builds: set[Build] = field(default_factory=set)
    allowed: set[str] = field(default_factory=set)
    # The file of the module above, whose imports `use super::*` reaches.
    parents: set[str] = field(default_factory=set)


_MOD = re.compile(r"\bmod\b")


def module_children(path: str, tokens: Tokens, crate_root: bool) -> list[tuple[str, list[int]]]:
    """Every `mod name;` a file declares, as (each file it may name, the
    attribute brackets on it and on the inline modules around it)."""
    children: list[tuple[str, list[int]]] = []
    file = PurePosixPath(path)
    mod_rs = crate_root or file.name == "mod.rs"
    directory = str(file.parent)
    # Where an undecorated `mod name;` looks, and where a `#[path]` inside an inline module starts.
    own = directory if mod_rs else f"{directory}/{file.stem}"

    def walk(start: int, end: int, nesting: list[str], attributes: list[int]) -> None:
        cursor = start
        while cursor < end:
            item_attributes, after = [], cursor
            while (next_ := attribute_end(tokens, after)) is not None:
                if tokens.at(after + 1) != "!":
                    item_attributes.append(after + 1)
                after = next_
            keyword = item_start(tokens, after)
            if keyword is not None and tokens.at(keyword) == "mod" and tokens.ident(keyword + 1):
                name = tokens.text[keyword + 1].removeprefix("r#")
                following = tokens.at(keyword + 2)
                if following == ";":
                    explicit = _path_attribute(tokens, item_attributes)
                    if explicit is not None:
                        base = "/".join([own, *nesting]) if nesting else directory
                        candidates = [f"{base}/{explicit}"]
                    else:
                        base = "/".join([own, *nesting])
                        candidates = [f"{base}/{name}.rs", f"{base}/{name}/mod.rs"]
                    for candidate in candidates:
                        normalized = os.path.normpath(candidate).replace(os.sep, "/")
                        children.append((normalized.removeprefix("./"), attributes + item_attributes))
                    cursor = keyword + 3
                    continue
                if following == "{":
                    close = tokens.partner[keyword + 2]
                    walk(keyword + 3, close, [*nesting, name], attributes + item_attributes)
                    cursor = close + 1
                    continue
            if keyword is None:
                cursor = after + 1
                continue
            cursor = max(unit_end(tokens, after, end), after + 1)

    if _MOD.search(tokens.source):
        walk(0, len(tokens), [], [])
    return children


def _path_attribute(tokens: Tokens, brackets: list[int]) -> str | None:
    for open_ in brackets:
        if tokens.at(open_ + 1) == "path" and tokens.at(open_ + 2) == "=" and tokens.kind[open_ + 3] == "s":
            return tokens.text[open_ + 3].strip('"')
    return None


def file_allows(tokens: Tokens) -> set[str]:
    found: set[str] = set()
    cursor = 0
    while tokens.at(cursor) == "#" and tokens.at(cursor + 1) == "!" and tokens.at(cursor + 2) == "[":
        found |= allowed_by(tokens, cursor + 2)
        cursor = tokens.partner[cursor + 2] + 1
    return found


class Layout:
    """Which builds of which packages compile each file, found upward: from
    the file to the modules that declare it, up to a crate root a Clippy job
    compiles. Only the files on that way are read as Rust."""

    def __init__(self, packages: Iterable[Package], files: Iterable[str], read: Callable[[str], str | None]):
        self.packages = sorted(packages, key=lambda package: -len(package.directory))
        self.files = set(files)
        self.read = read
        self._text: dict[str, str | None] = {}
        self._tokens: dict[str, Tokens | None] = {}
        self._roots: dict[str, dict[str, str]] = {}
        self._package_files: dict[str, list[str]] = {}
        self._placements: dict[str, Placement | None] = {}
        self._children: dict[str, list[tuple[str, list[int]]]] = {}
        self._index: dict[str, dict[str, set[str]]] = {}
        self._owners: dict[str, Package | None] = {}
        self._by_directory = {package.directory: package for package in self.packages}

    def text(self, path: str) -> str | None:
        if path not in self._text:
            self._text[path] = self.read(path)
        return self._text[path]

    def tokens(self, path: str) -> Tokens | None:
        if path not in self._tokens:
            text = self.text(path)
            try:
                self._tokens[path] = None if text is None else tokenize(text)
            except Unreadable:
                self._tokens[path] = None
        return self._tokens[path]

    def package(self, path: str) -> Package | None:
        if path not in self._owners:
            directory = PurePosixPath(path).parent
            owner = None
            while True:
                key = "" if str(directory) == "." else str(directory)
                if (f"{key}/Cargo.toml" if key else "Cargo.toml") in self.files:
                    owner = self._by_directory.get(key)
                    break
                if key == "":
                    break
                directory = directory.parent
            self._owners[path] = owner
        return self._owners[path]

    def roots(self, package: Package) -> dict[str, str]:
        if package.directory not in self._roots:
            self._roots[package.directory] = dict(targets(package, self.files))
        return self._roots[package.directory]

    def package_files(self, package: Package) -> list[str]:
        if package.directory not in self._package_files:
            self._package_files[package.directory] = [
                path for path in self.files if path.endswith(".rs") and self.package(path) is package]
        return self._package_files[package.directory]

    def release(self, path: str) -> None:
        """Forget a file's tokens once its own findings are made, unless a
        module it declares may still need them for its own placement."""
        if not self._children.get(path):
            self._tokens.pop(path, None)

    def children(self, path: str) -> list[tuple[str, list[int]]]:
        if path not in self._children:
            tokens = self.tokens(path)
            package = self.package(path)
            crate_root = package is not None and path in self.roots(package)
            self._children[path] = [] if tokens is None else module_children(path, tokens, crate_root)
        return self._children[path]

    def placement(self, path: str) -> Placement | None:
        if path in self._placements:
            return self._placements[path]
        self._placements[path] = None  # Until found: a module cycle names no build.
        package = self.package(path)
        tokens = self.tokens(path)
        if package is None or tokens is None:
            return None
        placement = Placement(package)
        own = file_allows(tokens)
        kind = self.roots(package).get(path)
        if kind is not None:
            placement.builds.update(package.builds(kind))
        for parent in self._declaring(path, package):
            declarations = [brackets for child, brackets in self.children(parent) if child == path]
            if not declarations:
                continue
            above = self.placement(parent)
            if above is None or not above.builds:
                continue
            parent_tokens = self.tokens(parent)
            for brackets in declarations:
                allowed = set(above.allowed)
                for open_ in brackets:
                    allowed |= allowed_by(parent_tokens, open_)
                for build in above.builds:
                    if all(evaluate(parent_tokens, start, end, build) is True
                           for name, start, end in (_attribute_parts(parent_tokens, open_) for open_ in brackets)
                           if name == "cfg"):
                        placement.builds.add(build)
                placement.allowed |= allowed
                placement.parents.add(parent)
        placement.allowed |= own
        self._placements[path] = placement
        return placement

    def _declaring(self, path: str, package: Package) -> list[str]:
        """The files of the package that may declare `path` as a module: those
        naming its file in a `#[path]`, and those naming its module in a `mod`
        whose own module directory holds it."""
        if package.directory not in self._index:
            by_name: dict[tuple[str, str], set[str]] = {}
            for candidate in self.package_files(package):
                text = self.text(candidate)
                if text is None:
                    continue
                for found in _DECLARED.finditer(text):
                    key = ("mod", found.group(1)) if found.group(1) else ("path", PurePosixPath(found.group(2)).name)
                    by_name.setdefault(key, set()).add(candidate)
            self._index[package.directory] = by_name
        index = self._index[package.directory]
        file = PurePosixPath(path)
        name = file.parent.name if file.name == "mod.rs" else file.stem
        module_directory = file.parent.parent if file.name == "mod.rs" else file.parent
        roots = self.roots(package)
        found = set(index.get(("path", file.name), set()))
        for candidate in index.get(("mod", name), set()):
            parent = PurePosixPath(candidate)
            own = parent.parent if parent.name == "mod.rs" or candidate in roots else parent.parent / parent.stem
            if module_directory == own or own in module_directory.parents:
                found.add(candidate)
        return sorted(found - {path})


# `mod name` and `#[path = "..."]` wherever they stand, comments and strings
# included: a superset of the declarations, each checked as Rust after.
_DECLARED = re.compile(r'\bmod\s+(?:r#)?(\w+)|#\[\s*path\s*=\s*"([^"]*)"')



@dataclass
class Finding:
    line: int
    lint: str
    detail: str


@dataclass
class Context:

    package: Package
    builds: frozenset[Build]
    allowed: frozenset[str] = frozenset()
    # Imports of the module above, for a `use super::*`.
    parent_imports: Callable[[], Mapping[str, str | None]] = field(default=lambda: {})
    # Every word the module files below this one hold, which may name its
    # imports, with `name!` for each macro they invoke; None where the tree is not known.
    descendants: Callable[[], set[str]] | None = None
    package_index: Callable[[], "PackageIndex"] | None = None
    # Whether the word at an offset of a file (None: this one) may name an
    # import outside test code; None where the tree is not known.
    occurrence: Callable[[str | None, int, str], bool] | None = None
    # Of these names, those the modules below this one may use outside test code.
    descendant_uses: Callable[[set[str]], set[str]] | None = None


def default_context(configuration: str = ROOT_CONFIGURATION, rust_version: tuple[int, int] | None = None,
                    edition: int = 2021, all_targets: bool = True) -> Context:
    package = Package("", configuration, all_targets, True, edition, rust_version)
    builds = {Build(False), Build(True)} if all_targets else {Build(False)}
    return Context(package, frozenset(builds))


class FileReader:

    def __init__(self, tokens: Tokens, context: Context):
        self.tokens = tokens
        self.context = context
        self.scopes = scopes(tokens)
        self._macros: list[tuple[int, int, str]] | None = None
        self._imports: dict[str, str | None] | None = None
        self._globs: list[str] | None = None
        self._attributes: list[tuple[int, int]] | None = None

    def compiled(self, index: int) -> bool:
        for build in self.context.builds:
            if all(evaluate(*scope.cfg, build) is True
                   for scope in self.scopes if scope.cfg is not None and scope.start <= index < scope.end):
                return True
        return False

    def allowed(self, index: int, lint: str) -> bool:
        if covers(self.context.allowed, lint):
            return True
        return any(covers(scope.allowed, lint) for scope in self.scopes if scope.start <= index < scope.end)

    def reportable(self, index: int, lint: str) -> bool:
        return self.compiled(index) and not self.allowed(index, lint)

    # Macro invocations: their bodies are the macro's to read.
    def macros(self) -> list[tuple[int, int, str]]:
        if self._macros is None:
            self._macros = []
            tokens = self.tokens
            for index in range(len(tokens) - 2):
                if tokens.text[index + 1] == "!" and tokens.kind[index] == "i" and tokens.text[index + 2] in _OPEN:
                    name = tokens.text[index]
                    open_ = index + 2
                    if name == "macro_rules":
                        continue
                    self._macros.append((open_, tokens.partner[open_], name))
                elif (tokens.text[index] == "macro_rules" and tokens.at(index + 1) == "!"
                      and tokens.ident(index + 2) and tokens.at(index + 3) in _OPEN):
                    self._macros.append((index + 3, tokens.partner[index + 3], "macro_rules"))
        return self._macros

    def innermost_macro(self, index: int) -> tuple[int, int, str] | None:
        inside = [macro for macro in self.macros() if macro[0] < index < macro[1]]
        return max(inside, default=None)

    def in_macro(self, index: int, *, only: Iterable[str] | None = None) -> bool:
        names = None if only is None else set(only)
        return any(open_ < index < close and (names is None or name in names) for open_, close, name in self.macros())

    def in_attribute(self, index: int) -> bool:
        if self._attributes is None:
            tokens = self.tokens
            self._attributes = [(open_, tokens.partner[open_]) for open_, token in enumerate(tokens.text)
                                if token == "[" and (tokens.at(open_ - 1) == "#" or (
                                    tokens.at(open_ - 1) == "!" and tokens.at(open_ - 2) == "#"))]
        position = bisect.bisect_right(self._attributes, (index, len(self.tokens))) - 1
        return position >= 0 and self._attributes[position][0] < index <= self._attributes[position][1]

    def imports(self) -> dict[str, str | None]:
        """Every name a `use` in this file binds, to the path it names, or
        None where two of them differ. A name the file defines itself is None."""
        if self._imports is None:
            self._imports, self._globs = {}, []
            tokens = self.tokens
            for index, token in enumerate(tokens.text):
                if token == "use" and tokens.kind[index] == "i" and tokens.at(index + 1) != "<":
                    end = index + 1
                    while end < len(tokens) and tokens.text[end] != ";":
                        end = tokens.partner[end] + 1 if tokens.text[end] in _OPEN else end + 1
                    self._use_tree(index + 1, end, [])
            for index, token in enumerate(tokens.text):
                if token in ("mod", "fn", "struct", "enum", "trait", "type", "union", "const", "static") \
                        and tokens.ident(index + 1) and tokens.kind[index] == "i":
                    self._bind(tokens.text[index + 1], None)
        return self._imports

    def _bind(self, name: str, target: str | None) -> None:
        if name in self._imports and self._imports[name] != target:
            self._imports[name] = None
        else:
            self._imports[name] = target

    def _use_tree(self, start: int, end: int, prefix: list[str]) -> None:
        tokens = self.tokens
        segments = list(prefix)
        cursor = start
        if tokens.at(cursor) == "::":
            cursor += 1
        while cursor < end:
            token = tokens.text[cursor]
            if token == "{":
                close = tokens.partner[cursor]
                inner = cursor + 1
                while inner < close:
                    part_end = inner
                    while part_end < close and tokens.text[part_end] != ",":
                        part_end = tokens.partner[part_end] + 1 if tokens.text[part_end] in _OPEN else part_end + 1
                    if part_end > inner:
                        self._use_tree(inner, part_end, segments)
                    inner = part_end + 1
                return
            if token == "*":
                self._globs.append("::".join(segments))
                return
            if tokens.kind[cursor] == "i":
                segments.append(token.removeprefix("r#"))
                if tokens.at(cursor + 1) == "as" and tokens.ident(cursor + 2):
                    alias = tokens.text[cursor + 2]
                    if alias != "_":
                        self._bind(alias, "::".join(segments))
                    return
                if tokens.at(cursor + 1) != "::":
                    name = segments[-1]
                    if name == "self":
                        segments.pop()
                        name = segments[-1] if segments else ""
                    if name:
                        self._bind(name, "::".join(segments))
                    return
                cursor += 2
                continue
            return

    def globs(self) -> list[str]:
        self.imports()
        return list(self._globs or [])

    def resolve(self, segments: list[str]) -> str | None:
        first = segments[0]
        if first in ("std", "core", "alloc", "libc", "rustix"):
            if first in ("core", "alloc"):
                segments = ["std", *segments[1:]]
            return "::".join(segments)
        if first in ("crate", "self", "super", "Self"):
            return None
        imports = self.imports()
        if first in imports:
            target = imports[first]
            return None if target is None else self.resolve([*target.split("::"), *segments[1:]])
        if "super" in self.globs():
            parent = self.context.parent_imports()
            if first in parent and parent[first] is not None:
                return self.resolve([*parent[first].split("::"), *segments[1:]])
        for glob in self.globs():
            if glob in ("std::fs", "std::time"):
                return f"{glob}::{'::'.join(segments)}"
        return None


def _path_at(tokens: Tokens, index: int) -> tuple[list[str], int] | None:
    """The path expression starting at `index` (not continuing one), as its
    segments without generic arguments, and the index after it."""
    if tokens.kind[index] != "i" or tokens.at(index - 1) in ("::", ".") or tokens.at(index - 1) == "'":
        return None
    segments, cursor = [tokens.text[index]], index + 1
    while tokens.at(cursor) == "::":
        if tokens.at(cursor + 1) == "<":
            depth, cursor = 1, cursor + 2
            while cursor < len(tokens) and depth:
                depth += {"<": 1, ">": -1}.get(tokens.text[cursor], 0)
                cursor += 1
            continue
        if not tokens.ident(cursor + 1):
            break
        segments.append(tokens.text[cursor + 1])
        cursor += 2
    return segments, cursor


def disallowed_methods(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    refused = DISALLOWED[reader.context.package.configuration]
    names = {path.rsplit("::", 1)[1] for path in refused}
    found = []
    use_ranges = []
    for index, token in enumerate(tokens.text):
        if token == "use" and tokens.kind[index] == "i":
            end = index
            while end < len(tokens) and tokens.text[end] != ";":
                end += 1
            use_ranges.append((index, end))
    for index, token in enumerate(tokens.text):
        if token not in names or tokens.kind[index] != "i":
            continue
        start = index
        while tokens.at(start - 1) == "::" and tokens.ident(start - 2):
            start -= 2
        path = _path_at(tokens, start)
        if path is None or path[0][-1] != token or tokens.at(path[1]) == "!":
            continue
        if any(begin <= start <= finish for begin, finish in use_ranges):
            continue
        # A call, or the function handed on as a value: not a type, a struct
        # literal (`libc::flock { .. }` is the struct of that name), a field or a definition.
        following, before = tokens.at(path[1]), tokens.at(start - 1)
        if not (following == "(" or (following in (",", ")", ";", "]") and before in ("(", ",", "=", "["))):
            continue
        resolved = reader.resolve(path[0])
        if resolved not in refused:
            continue
        if reader.in_attribute(start) or reader.in_macro(start, only=("macro_rules", "quote", "quote_spanned")):
            continue
        if reader.reportable(start, "disallowed_methods"):
            found.append(Finding(tokens.line[start], "disallowed_methods",
                                 f"`{'::'.join(path[0])}` is `{resolved}`: {refused[resolved]}"))
    return found



class _Bail(Exception):
    """A type this reader does not follow: Clippy decides."""


class _TypeReader:
    """
    Mirrors Clippy's TypeComplexityVisitor weights per nesting level: path/tuple/slice/array +10
    (nests inner +1), fn pointer +50, trait object +20 (+50 one level deeper with lifetime binder),
    ref/raw-ptr/_ +1.
    Takes the lower score on ambiguity so flagged types always exceed Clippy's threshold.
    """

    def __init__(self, tokens: Tokens, generics: set[str], constants: set[str], *, argument: bool = False):
        self.tokens = tokens
        self.generics = generics
        self.constants = constants
        # A parameter's type, where `impl Trait` stands for a generic parameter of its own.
        self.argument = argument

    def score(self, start: int, end: int) -> int | None:
        try:
            value, cursor = self._type(start, end, 1)
        except _Bail:
            return None
        return value if cursor == end else None

    def _type(self, cursor: int, end: int, nest: int) -> tuple[int, int]:
        tokens = self.tokens
        if cursor >= end:
            raise _Bail
        token = tokens.text[cursor]
        if token in ("&", "&&"):
            refs = 2 if token == "&&" else 1
            cursor += 1
            if tokens.kind[cursor:cursor + 1] == ["l"]:
                cursor += 1
            if tokens.at(cursor) == "mut":
                cursor += 1
            inner, cursor = self._type(cursor, end, nest)
            return refs + inner, cursor
        if token == "*":
            if tokens.at(cursor + 1) not in ("const", "mut"):
                raise _Bail
            inner, cursor = self._type(cursor + 2, end, nest)
            return 1 + inner, cursor
        if token == "(":
            close = tokens.partner[cursor]
            parts = split(tokens, cursor + 1, close)
            if len(parts) == 1 and tokens.at(close - 1) != ",":
                return self._whole(parts[0], nest), close + 1
            return 10 * nest + sum(self._whole(part, nest + 1) for part in parts), close + 1
        if token == "[":
            close = tokens.partner[cursor]
            semicolon = _first_at_depth(tokens, cursor + 1, close, ";")
            stop = close if semicolon is None else semicolon
            total = 10 * nest + self._whole((cursor + 1, stop), nest + 1)
            if semicolon is not None and tokens.text[semicolon + 1:close] == ["_"]:
                total += 1
            return total, close + 1
        if token == "!":
            return 0, cursor + 1
        if token == "_":
            return 1, cursor + 1
        if token == "dyn":
            return self._bounds(cursor + 1, end, nest, trait_object=True)
        if token == "impl":
            if self.argument:
                # A generic parameter of the function's own: a path with no arguments.
                stop = _type_end(tokens, cursor + 1, end, (",",))
                return 10 * nest, stop
            return self._bounds(cursor + 1, end, nest, trait_object=False)
        if token in ("fn", "unsafe", "extern", "for"):
            return self._function(cursor, end, nest)
        if token in ("<", "::") or tokens.kind[cursor] == "i":
            return self._path(cursor, end, nest, as_type=True)
        raise _Bail

    def _whole(self, part: tuple[int, int], nest: int) -> int:
        value, after = self._type(part[0], part[1], nest)
        if after != part[1]:
            raise _Bail
        return value

    def _segments(self, cursor: int, end: int) -> tuple[list[tuple[str, tuple[int, int] | None, bool]], int]:
        """A path's segments: (name, its `<...>` or `(...)` arguments, whether those are `Fn(..)` sugar)."""
        tokens = self.tokens
        segments = []
        while True:
            if not tokens.ident(cursor) or tokens.at(cursor + 1) == "!":
                raise _Bail
            name = tokens.text[cursor]
            cursor += 1
            if tokens.at(cursor) == "::" and tokens.at(cursor + 1) == "<":
                cursor += 1
            arguments, sugar = None, False
            if tokens.at(cursor) == "<":
                close = _angle_close(tokens, cursor, end)
                arguments, cursor = (cursor, close), close + 1
            elif tokens.at(cursor) == "(" and name in ("Fn", "FnMut", "FnOnce", "AsyncFn", "AsyncFnMut",
                                                       "AsyncFnOnce"):
                close = tokens.partner[cursor]
                stop = close + 1
                if tokens.at(stop) == "->":
                    stop = _type_end(tokens, stop + 1, end, (",", "+", ">", "where", "{", ";", "="))
                arguments, sugar, cursor = (cursor, stop), True, stop
            segments.append((name, arguments, sugar))
            if tokens.at(cursor) == "::" and tokens.ident(cursor + 1):
                cursor += 1
                continue
            return segments, cursor

    def _arguments(self, segment: tuple[str, tuple[int, int] | None, bool], nest: int) -> int:
        name, arguments, sugar = segment
        if arguments is None:
            return 0
        if sugar:
            return self._parenthesized(arguments[0], arguments[1], nest)
        return self._generic_arguments(arguments[0], arguments[1], nest)

    def _path(self, cursor: int, end: int, nest: int, *, as_type: bool) -> tuple[int, int]:
        """
        Scores a path: as a type it counts as a node and nests arguments one level deeper; as a
        trait bound it adds no node and keeps arguments at nest.
        Paths via Self or a generic parameter (T::Item) count one node per segment.
        """
        tokens = self.tokens
        if tokens.text[cursor] == "<":
            if not as_type:
                raise _Bail
            close = _angle_close(tokens, cursor, end)
            as_at = _first_at_depth(tokens, cursor + 1, close, "as")
            total = 10 * nest + self._whole((cursor + 1, as_at if as_at is not None else close), nest + 1)
            if as_at is not None:
                value, after = self._path(as_at + 1, close, nest + 1, as_type=False)
                if after != close:
                    raise _Bail
                total += value
            if tokens.at(close + 1) != "::":
                raise _Bail
            segments, cursor = self._segments(close + 2, end)
            if len(segments) != 1:
                raise _Bail
            return total + self._arguments(segments[0], nest + 1), cursor
        if tokens.text[cursor] == "::":
            cursor += 1
        segments, cursor = self._segments(cursor, end)
        if not as_type:
            return sum(self._arguments(segment, nest) for segment in segments), cursor
        if len(segments) > 1 and (segments[0][0] == "Self" or segments[0][0] in self.generics):
            # `T::A::B` is `<<T>::A>::B`: the last segment is the outermost node.
            levels = len(segments) - 1
            total = 0
            for position, segment in enumerate(segments):
                level = levels - position
                total += 10 * (nest + level) + self._arguments(segment, nest + level + 1)
            return total, cursor
        return 10 * nest + sum(self._arguments(segment, nest + 1) for segment in segments), cursor

    def _parenthesized(self, open_: int, stop: int, nest: int) -> int:
        """`Fn(A, B) -> C`: its inputs are one tuple type and its output a
        type of its own, `()` when it names none."""
        tokens = self.tokens
        close = tokens.partner[open_]
        total = 10 * nest + sum(self._whole(part, nest + 1) for part in split(tokens, open_ + 1, close))
        if close + 1 < stop and tokens.at(close + 1) == "->":
            total += self._whole((close + 2, stop), nest)
        else:
            total += 10 * nest
        return total

    def _generic_arguments(self, open_: int, close: int, nest: int) -> int:
        """`<...>`: types, `Name = Type` and `Name: Bounds` count; lifetimes and constants do not."""
        tokens = self.tokens
        total = 0
        for start, stop in split(tokens, open_ + 1, close):
            if start == stop:
                continue
            first = tokens.text[start]
            if tokens.kind[start] == "l":
                continue
            if tokens.kind[start] in ("n", "s", "c") or first in ("{", "-", "true", "false"):
                continue
            if stop == start + 1 and tokens.kind[start] == "i" and (
                    first in self.constants or (len(first) > 1 and first.isupper())):
                # A constant argument, where the text cannot tell it from a type: the lower score.
                continue
            if tokens.ident(start) and tokens.at(start + 1) == "=":
                total += self._whole((start + 2, stop), nest)
                continue
            if tokens.ident(start) and tokens.at(start + 1) == ":":
                value, after = self._bounds(start + 2, stop, nest, trait_object=False)
                if after != stop:
                    raise _Bail
                total += value
                continue
            total += self._whole((start, stop), nest)
        return total

    def _bounds(self, cursor: int, end: int, nest: int, *, trait_object: bool) -> tuple[int, int]:
        """`Trait + Trait + 'a`: a trait object adds its own score; an `impl
        Trait` in a return type adds none. Either way the traits' arguments count."""
        tokens = self.tokens
        bounds: list[tuple[int, int]] = []
        binder = False
        start = cursor
        while cursor < end:
            if tokens.kind[cursor] == "l":
                cursor += 1
            else:
                if tokens.at(cursor) == "?":
                    cursor += 1
                if tokens.at(cursor) == "for" and tokens.at(cursor + 1) == "<":
                    close = _angle_close(tokens, cursor + 1, end)
                    binder = binder or any(tokens.kind[i] == "l" for i in range(cursor + 2, close))
                    cursor = close + 1
                if tokens.at(cursor) == "(":
                    raise _Bail
                if tokens.at(cursor) == "use" and tokens.at(cursor + 1) == "<":
                    cursor = _angle_close(tokens, cursor + 1, end) + 1
                else:
                    _value, after = self._path(cursor, end, nest, as_type=False)
                    bounds.append((cursor, after))
                    cursor = after
            if tokens.at(cursor) == "+":
                cursor += 1
                continue
            break
        if cursor == start:
            raise _Bail
        inner = nest + 1 if trait_object and binder else nest
        total = sum(self._path(first, after, inner, as_type=False)[0] for first, after in bounds)
        if trait_object:
            total += 50 * nest if binder else 20 * nest
        return total, cursor

    def _function(self, cursor: int, end: int, nest: int) -> tuple[int, int]:
        tokens = self.tokens
        rust_abi = True
        if tokens.at(cursor) == "for" and tokens.at(cursor + 1) == "<":
            cursor = _angle_close(tokens, cursor + 1, end) + 1
        if tokens.at(cursor) == "unsafe":
            cursor += 1
        if tokens.at(cursor) == "extern":
            cursor += 1
            rust_abi = False
            if tokens.kind[cursor:cursor + 1] == ["s"]:
                rust_abi = tokens.text[cursor].strip('"') == "Rust"
                cursor += 1
        if tokens.at(cursor) != "fn" or tokens.at(cursor + 1) != "(":
            raise _Bail
        open_ = cursor + 1
        close = tokens.partner[open_]
        inner = nest + 1 if rust_abi else nest
        total = 50 * nest if rust_abi else 0
        for start, stop in split(tokens, open_ + 1, close):
            if tokens.text[start:stop] == ["..."]:
                continue
            if tokens.ident(start) and tokens.at(start + 1) == ":":
                start += 2
            total += self._whole((start, stop), inner)
        cursor = close + 1
        if tokens.at(cursor) == "->":
            stop = _type_end(tokens, cursor + 1, end, (",", ">", "=", ";", "{", "where", "+"))
            total += self._whole((cursor + 1, stop), inner)
            cursor = stop
        return total, cursor


def split(tokens: Tokens, start: int, end: int, separator: str = ",") -> list[tuple[int, int]]:
    parts, depth, part_start, cursor = [], 0, start, start
    while cursor < end:
        token = tokens.text[cursor]
        if token in _OPEN:
            cursor = tokens.partner[cursor] + 1
            continue
        if token == "<":
            depth += 1
        elif token == ">" and depth:
            depth -= 1
        elif token == separator and depth == 0:
            parts.append((part_start, cursor))
            part_start = cursor + 1
        cursor += 1
    if part_start < end:
        parts.append((part_start, end))
    return parts


def _first_at_depth(tokens: Tokens, start: int, end: int, wanted: str) -> int | None:
    depth, cursor = 0, start
    while cursor < end:
        token = tokens.text[cursor]
        if token in _OPEN:
            cursor = tokens.partner[cursor] + 1
            continue
        if token == "<":
            depth += 1
        elif token == ">" and depth:
            depth -= 1
        elif token == wanted and depth == 0:
            return cursor
        cursor += 1
    return None


def _angle_close(tokens: Tokens, open_: int, end: int) -> int:
    depth, cursor = 0, open_
    while cursor < end:
        token = tokens.text[cursor]
        if token in _OPEN:
            cursor = tokens.partner[cursor] + 1
            continue
        if token == "<":
            depth += 1
        elif token == ">":
            depth -= 1
            if depth == 0:
                return cursor
        cursor += 1
    raise _Bail


def _type_end(tokens: Tokens, start: int, limit: int, stops: tuple[str, ...]) -> int:
    depth, cursor = 0, start
    while cursor < limit:
        token = tokens.text[cursor]
        if token in _OPEN:
            if depth == 0 and token in stops:
                return cursor
            cursor = tokens.partner[cursor] + 1
            continue
        if token == "<":
            depth += 1
        elif token == ">" and depth:
            depth -= 1
        elif depth == 0 and token in stops:
            return cursor
        cursor += 1
    return limit


def _generics(tokens: Tokens, open_: int) -> tuple[set[str], set[str], int]:
    close = _angle_close(tokens, open_, len(tokens))
    types, constants = set(), set()
    for start, _stop in split(tokens, open_ + 1, close):
        start = skip_attributes(tokens, start)
        if tokens.at(start) == "const" and tokens.ident(start + 1):
            constants.add(tokens.text[start + 1])
        elif tokens.kind[start:start + 1] == ["i"]:
            types.add(tokens.text[start])
    return types, constants, close + 1


def type_complexity(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    found: list[Finding] = []

    def check(start: int, end: int, generics: tuple[set[str], set[str]], *, argument: bool = False) -> None:
        if start >= end:
            return
        score = _TypeReader(tokens, generics[0], generics[1], argument=argument).score(start, end)
        if score is not None and score > TYPE_COMPLEXITY_THRESHOLD and reader.reportable(start, "type_complexity"):
            found.append(Finding(tokens.line[start], "type_complexity",
                                 f"a type scoring {score}, more than Clippy's {TYPE_COMPLEXITY_THRESHOLD}"))

    def joined(generics: tuple[set[str], set[str]], open_: int) -> tuple[tuple[set[str], set[str]], int]:
        if tokens.at(open_) != "<":
            return generics, open_
        types, constants, after = _generics(tokens, open_)
        return (generics[0] | types, generics[1] | constants), after

    def walk(start: int, end: int, generics: tuple[set[str], set[str]], *, trait_impl: bool = False,
             in_trait: bool = False) -> None:
        cursor = start
        while cursor < end:
            token = tokens.text[cursor]
            if tokens.kind[cursor] == "i" and tokens.at(cursor + 1) == "!" and tokens.at(cursor + 2) in _OPEN:
                cursor = tokens.partner[cursor + 2] + 1
            elif tokens.kind[cursor] == "i" and tokens.at(cursor + 1) == "!" and tokens.ident(cursor + 2) \
                    and tokens.at(cursor + 3) in _OPEN:
                cursor = tokens.partner[cursor + 3] + 1
            elif token == "#" and (after := attribute_end(tokens, cursor)) is not None:
                cursor = after
            elif token == "extern" and tokens.kind[cursor + 1:cursor + 2] == ["s"] and tokens.at(cursor + 2) == "{":
                # A foreign block's functions have no body Clippy checks.
                cursor = tokens.partner[cursor + 2] + 1
            elif token == "impl" and tokens.at(cursor - 1) not in ("&", "&&", "dyn", "(", ",", "<", "->", ":", "=",
                                                                   "+", "mut"):
                inner, after = joined(generics, cursor + 1)
                body = _type_end(tokens, after, end, ("{", ";"))
                if tokens.at(body) != "{":
                    cursor = body + 1
                    continue
                walk(body + 1, tokens.partner[body], inner, trait_impl=_has_for(tokens, after, body))
                cursor = tokens.partner[body] + 1
            elif token == "trait" and tokens.ident(cursor + 1) and tokens.kind[cursor] == "i":
                inner, after = joined(generics, cursor + 2)
                body = _type_end(tokens, after, end, ("{", ";"))
                if tokens.at(body) == "{":
                    walk(body + 1, tokens.partner[body], inner, in_trait=True)
                    cursor = tokens.partner[body] + 1
                else:
                    cursor = body + 1
            elif token == "fn" and tokens.ident(cursor + 1) and tokens.kind[cursor] == "i":
                cursor = function(cursor, end, generics, trait_impl)
            elif token in ("struct", "enum", "union") and tokens.ident(cursor + 1) and tokens.kind[cursor] == "i":
                cursor = data(cursor, end, generics)
            elif token in ("const", "static") and tokens.kind[cursor] == "i" and tokens.at(cursor + 1) not in (
                    "fn", "unsafe", "async", "{", "extern"):
                name = cursor + 2 if tokens.at(cursor + 1) == "mut" else cursor + 1
                if tokens.ident(name) and tokens.at(name + 1) == ":":
                    stop = _type_end(tokens, name + 2, end, ("=", ";"))
                    if not trait_impl:
                        check(name + 2, stop, generics)
                    cursor = stop
                else:
                    cursor += 1
            elif token == "type" and in_trait and tokens.ident(cursor + 1) and tokens.kind[cursor] == "i":
                equals = _type_end(tokens, cursor + 2, end, ("=", ";"))
                if tokens.at(equals) == "=":
                    stop = _type_end(tokens, equals + 1, end, (";",))
                    check(equals + 1, stop, generics)
                    cursor = stop
                else:
                    cursor = equals + 1
            elif token == "let" and tokens.kind[cursor] == "i":
                colon = _let_colon(tokens, cursor + 1, end)
                if colon is not None:
                    stop = _type_end(tokens, colon + 1, end, ("=", ";", "else"))
                    check(colon + 1, stop, generics)
                    cursor = stop
                else:
                    cursor += 1
            else:
                cursor += 1

    def function(keyword: int, end: int, generics: tuple[set[str], set[str]], trait_impl: bool) -> int:
        inner, cursor = joined(generics, keyword + 2)
        if tokens.at(cursor) != "(":
            return keyword + 1
        close = tokens.partner[cursor]
        if not trait_impl:
            for start, stop in split(tokens, cursor + 1, close):
                colon = _parameter_colon(tokens, start, stop)
                if colon is not None:
                    check(colon + 1, stop, inner, argument=True)
        after = close + 1
        body = _type_end(tokens, after, end, ("{", ";"))
        if tokens.at(after) == "->" and not trait_impl:
            check(after + 1, _type_end(tokens, after + 1, body, ("where",)), inner)
        if tokens.at(body) == "{":
            walk(body + 1, tokens.partner[body], inner)
            return tokens.partner[body] + 1
        return body + 1

    def data(keyword: int, end: int, generics: tuple[set[str], set[str]]) -> int:
        inner, cursor = joined(generics, keyword + 2)
        body = _type_end(tokens, cursor, end, ("{", "(", ";"))
        if tokens.at(body) == "(":
            fields(body, inner, positional=True)
            return tokens.partner[body] + 1
        if tokens.at(body) != "{":
            return body + 1
        close = tokens.partner[body]
        if tokens.text[keyword] == "enum":
            for start, stop in split(tokens, body + 1, close):
                start = skip_attributes(tokens, start)
                if tokens.ident(start) and tokens.at(start + 1) in ("(", "{"):
                    fields(start + 1, inner, positional=tokens.text[start + 1] == "(")
        else:
            fields(body, inner, positional=False)
        return close + 1

    def fields(open_: int, generics: tuple[set[str], set[str]], positional: bool) -> None:
        for start, stop in split(tokens, open_ + 1, tokens.partner[open_]):
            start = skip_attributes(tokens, start)
            if tokens.at(start) == "pub":
                start += 1
                if tokens.at(start) == "(":
                    start = tokens.partner[start] + 1
            if positional:
                check(start, stop, generics)
            elif tokens.ident(start) and tokens.at(start + 1) == ":":
                check(start + 2, stop, generics)

    walk(0, len(tokens), (set(), set()))
    return found


def _has_for(tokens: Tokens, start: int, end: int) -> bool:
    """Whether an `impl` header implements a trait (`impl Trait for Type`)."""
    depth, cursor = 0, start
    while cursor < end:
        token = tokens.text[cursor]
        if token in _OPEN:
            cursor = tokens.partner[cursor] + 1
            continue
        if token == "<":
            depth += 1
        elif token == ">" and depth:
            depth -= 1
        elif token == "for" and depth == 0 and tokens.at(cursor + 1) != "<":
            return True
        elif token == "where" and depth == 0:
            return False
        cursor += 1
    return False


def _parameter_colon(tokens: Tokens, start: int, stop: int) -> int | None:
    return _first_at_depth(tokens, skip_attributes(tokens, start), stop, ":")


def _let_colon(tokens: Tokens, start: int, end: int) -> int | None:
    cursor = start
    while cursor < end:
        token = tokens.text[cursor]
        if token in _OPEN:
            cursor = tokens.partner[cursor] + 1
            continue
        if token == ":":
            return cursor
        if token in ("=", ";", "else", "in"):
            return None
        cursor += 1
    return None



_PLAIN_ATTRIBUTES = {"doc", "allow", "expect", "warn", "deny", "forbid", "inline", "must_use", "track_caller",
                     "cold", "deprecated", "non_exhaustive", "repr", "rustfmt::skip", "no_mangle", "used"}


def items_after_test_module(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    if not any(build.test for build in reader.context.builds):
        return []
    found = []

    def module(start: int, end: int) -> None:
        items = []
        cursor = start
        while cursor < end:
            attributes, after = [], cursor
            while (next_ := attribute_end(tokens, after)) is not None:
                if tokens.at(after + 1) == "!":
                    after = next_
                    continue
                attributes.append(after + 1)
                after = next_
            if after >= end:
                break
            keyword = item_start(tokens, after)
            stop = unit_end(tokens, after, end) if keyword is not None else None
            if keyword is None:
                if tokens.ident(after) and tokens.at(after + 1) == "!":
                    bracket = after + 2 if tokens.at(after + 2) in _OPEN else after + 3
                    if tokens.at(bracket) not in _OPEN:
                        return
                    stop = tokens.partner[bracket] + 1
                    if tokens.at(stop) == ";":
                        stop += 1
                    items.append(("macro", attributes, after, stop))
                    cursor = stop
                    continue
                return
            items.append((tokens.text[keyword], attributes, after, stop, keyword))
            if tokens.text[keyword] == "mod" and tokens.at(keyword + 2) == "{":
                module(keyword + 3, tokens.partner[keyword + 2])
            cursor = stop
        for position, item in enumerate(items):
            if item[0] != "mod" or tokens.at(item[4] + 2) != "{":
                continue
            if not any(_is_cfg_test(tokens, open_) for open_ in item[1]):
                continue
            after = items[position + 1:]
            if not after or not reader.compiled(item[2]):
                return
            for later in after:
                if later[0] in ("mod", "macro"):
                    return
                for open_ in later[1]:
                    name = _attribute_parts(tokens, open_)[0]
                    if name not in _PLAIN_ATTRIBUTES and not (name == "cfg" and _is_cfg_test(tokens, open_)):
                        return
                if reader.allowed(later[2], "items_after_test_module"):
                    return
            if reader.allowed(item[2], "items_after_test_module"):
                return
            found.append(Finding(tokens.line[item[4]], "items_after_test_module",
                                 f"{len(after)} item(s) after `mod {tokens.text[item[4] + 1]}`, first on line "
                                 f"{tokens.line[after[0][2]]}"))
            return

    module(0, len(tokens))
    return found


def _is_cfg_test(tokens: Tokens, open_: int) -> bool:
    name, start, end = _attribute_parts(tokens, open_)
    return name == "cfg" and tokens.text[start:end] == ["test"]



_ASSERTIONS = {"assert_eq", "assert_ne", "debug_assert_eq", "debug_assert_ne"}


def _receiver_chain(tokens: Tokens, start: int, end: int) -> list[str] | None:
    """`a.b.0.c` from `start` to `end`: a local, a static or fields of either."""
    parts = tokens.text[start:end]
    if not parts or tokens.kind[start] != "i" or parts[0] in ("crate", "super", "Self"):
        return None
    chain = [parts[0]]
    for index in range(1, len(parts), 2):
        if parts[index] != "." or index + 1 >= len(parts) or tokens.kind[start + index + 1] not in ("i", "n"):
            return None
        chain.append(parts[index + 1])
    return chain


def _mutable_somewhere(tokens: Tokens, name: str) -> bool:
    for index, token in enumerate(tokens.text):
        if token == "mut" and tokens.at(index + 1) == name and tokens.at(index - 1) != "&":
            return True
    return False


def cloned_ref_to_slice_refs(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    found = []

    def single_clone(open_: int) -> list[str] | None:
        """The receiver of `[receiver.clone()]` at `open_`, when it is one Clippy calls immutable."""
        close = tokens.partner[open_]
        stop = close - 1 if tokens.at(close - 1) == "," else close
        if tokens.text[stop - 4:stop] != [".", "clone", "(", ")"]:
            return None
        chain = _receiver_chain(tokens, open_ + 1, stop - 4)
        if chain is None or _mutable_somewhere(tokens, chain[0]):
            return None
        return chain

    for index, token in enumerate(tokens.text):
        if token != "[" or not tokens.text[tokens.partner[index] - 1] in (")", ","):
            continue
        before = tokens.at(index - 1)
        if before in ("&", "&&"):
            if tokens.at(index - 2) == "mut" or (chain := single_clone(index)) is None:
                continue
            if reader.in_macro(index) or reader.in_attribute(index):
                continue
        elif before in ("(", ","):
            if (chain := single_clone(index)) is None:
                continue
            # The assertion macros borrow each side they compare: `assert_eq!(a, [x.clone()])`.
            macro = reader.innermost_macro(index)
            if macro is None or macro[2] not in _ASSERTIONS or tokens.at(macro[0] - 1) != "!":
                continue
            arguments = split(tokens, macro[0] + 1, macro[1])
            if (index, tokens.partner[index] + 1) not in arguments[:2]:
                continue
        else:
            continue
        if reader.reportable(index, "cloned_ref_to_slice_refs"):
            receiver = ".".join(chain)
            found.append(Finding(tokens.line[index], "cloned_ref_to_slice_refs",
                                 f"`[{receiver}.clone()]` is `std::slice::from_ref(&{receiver})`"))
    return found



def _constant_integer(tokens: Tokens, start: int, end: int) -> bool:
    """An integer literal, or `+`, `-`, `*` of them: a constant Clippy evaluates."""
    if start >= end:
        return False
    for position, index in enumerate(range(start, end)):
        if position % 2 == 0:
            if tokens.kind[index] != "n" or "." in tokens.text[index] or tokens.text[index].endswith(("f32", "f64")):
                return False
        elif tokens.text[index] not in ("+", "-", "*"):
            return False
    return (end - start) % 2 == 1


def chunks_exact_to_as_chunks(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    if not reader.context.package.meets(AS_CHUNKS):
        return []
    # A type of this file's own may define the method: then the receiver need not be a slice.
    if any(token == "fn" and tokens.at(index + 1) in ("chunks_exact", "chunks_exact_mut")
           for index, token in enumerate(tokens.text)):
        return []
    found = []
    for index, token in enumerate(tokens.text):
        if token not in ("chunks_exact", "chunks_exact_mut") or tokens.at(index - 1) != "." \
                or tokens.at(index + 1) != "(":
            continue
        close = tokens.partner[index + 1]
        if not _constant_integer(tokens, index + 2, close) or reader.in_macro(index):
            continue
        # Used where its type is its own: a method call on it, a `let`, or a `for` loop's iterator.
        # Where branches unify its type with another Clippy is silent, and so is this.
        following = tokens.at(close + 1)
        if following not in (".", ";") and not (following == "{" and _in_for_header(tokens, index)):
            continue
        if reader.reportable(index, "chunks_exact_to_as_chunks"):
            replacement = "as_chunks_mut" if token.endswith("mut") else "as_chunks"
            found.append(Finding(tokens.line[index], "chunks_exact_to_as_chunks",
                                 f"`.{token}({''.join(tokens.text[index + 2:close])})` is `.{replacement}::<N>()`"))
    return found


def _in_for_header(tokens: Tokens, index: int) -> bool:
    for cursor in range(index - 1, max(index - 200, -1), -1):
        token = tokens.text[cursor]
        if token == "in":
            return any(tokens.text[back] == "for" for back in range(cursor - 1, max(cursor - 40, -1), -1))
        if token in (";", "{", "}"):
            return False
    return False



_BOUNDARY_BEFORE = {"(", "{", "[", ",", ";", "&&", "||", "=", "if", "while", "return", "=>", "let"}
_BOUNDARY_AFTER = {")", "}", "]", ",", ";", "&&", "||", "{"}
_UNSIGNED = ("u8", "u16", "u32", "u64", "u128", "usize")
_SIGNED_SUFFIXES = ("i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64")


def manual_is_multiple_of(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    if not reader.context.package.meets(IS_MULTIPLE_OF):
        return []
    found = []
    for index, token in enumerate(tokens.text):
        if token != "%":
            continue
        left = _unsigned_operand_before(tokens, index)
        if left is None or tokens.at(left - 1) not in _BOUNDARY_BEFORE:
            continue
        right_end = _divisor_end(tokens, index + 1)
        if right_end is None:
            continue
        comparison = tokens.at(right_end)
        if comparison not in ("==", "!=", ">") or tokens.at(right_end + 1) != "0" \
                or tokens.at(right_end + 2) not in _BOUNDARY_AFTER:
            continue
        if reader.in_macro(index) or not reader.reportable(index, "manual_is_multiple_of"):
            continue
        found.append(Finding(tokens.line[index], "manual_is_multiple_of",
                             f"`{' '.join(tokens.text[left:right_end + 2])}` is "
                             f"`{'' if comparison == '==' else '!'}x.is_multiple_of(n)`"))
    return found


def _unsigned_operand_before(tokens: Tokens, percent: int) -> int | None:
    """Start of the % dividend when syntactically guaranteed unsigned: a parenthesized unsigned
    cast, or .len() on self, a typed enclosing fn parameter, or a field path of either.
    """
    end = percent
    if tokens.at(end - 1) == ")" and tokens.text[end - 2] in _UNSIGNED and tokens.at(end - 3) == "as":
        open_ = tokens.partner[end - 1]
        before = tokens.at(open_ - 1)
        if tokens.kind[open_ - 1:open_] == ["i"] and before not in _BOUNDARY_BEFORE or before in (")", "]", ">", "!"):
            return None  # A call or an index, whose result's type this cannot see.
        return open_
    if tokens.text[end - 4:end] != [".", "len", "(", ")"]:
        return None
    cursor = end - 4
    while tokens.at(cursor - 2) == "." and tokens.kind[cursor - 1] in ("i", "n"):
        cursor -= 2
    root = cursor - 1
    if not tokens.ident(root) or tokens.at(root - 1) in (".", "::"):
        return None
    name = tokens.text[root]
    if name == "self" or _is_parameter(tokens, root, name):
        return root
    return None


def _is_parameter(tokens: Tokens, index: int, name: str) -> bool:
    """Whether `name` at `index` is a typed parameter of the innermost `fn`
    around it, and nothing between that `fn` and `index` could bind it again:
    no closure, and no other mention of the name where a pattern could stand."""
    for cursor in range(index - 1, -1, -1):
        token = tokens.text[cursor]
        if token == "|":
            return False
        if token == name and tokens.at(cursor - 1) != "." and (
                tokens.at(cursor - 1) in ("let", "mut", "ref", "for", "(", ",", "|", "@", "{")
                or tokens.at(cursor + 1) in (")", ",", "=", "in", "|", "@", ":", "}")):
            parameters = _enclosing_parameters(tokens, cursor)
            if parameters is None:
                return False
            open_, close = parameters
            return tokens.at(cursor + 1) == ":" and tokens.at(cursor + 2) != ":" and open_ < cursor < close
        if token == "fn" and tokens.ident(cursor + 1):
            return False
    return False


def _enclosing_parameters(tokens: Tokens, index: int) -> tuple[int, int] | None:
    for open_ in range(index - 1, -1, -1):
        if tokens.text[open_] == "(" and tokens.partner[open_] > index:
            before = open_ - 1
            if tokens.at(before) == ">":
                depth = 0
                while before >= 0:
                    depth += {">": 1, "<": -1}.get(tokens.text[before], 0)
                    before -= 1
                    if depth == 0:
                        break
            if tokens.ident(before) and tokens.at(before - 1) == "fn":
                return open_, tokens.partner[open_]
            return None
    return None


def _divisor_end(tokens: Tokens, start: int) -> int | None:
    """The index after a divisor that is unsigned whatever else it meets: an
    unsuffixed or unsigned integer literal, `size_of::<T>()` or `align_of::<T>()`."""
    token = tokens.at(start)
    if tokens.kind[start:start + 1] == ["n"]:
        if "." in token or token.endswith(_SIGNED_SUFFIXES) or token.startswith(("0x", "0o", "0b")) and \
                token.endswith(("8", "16", "32", "64", "128", "size")) and "i" in token:
            return None
        return start + 1
    cursor = start
    while tokens.ident(cursor) and tokens.at(cursor + 1) == "::" and tokens.text[cursor] in ("std", "core", "mem"):
        cursor += 2
    if tokens.at(cursor) in ("size_of", "align_of") and tokens.at(cursor + 1) == "::" and tokens.at(cursor + 2) == "<":
        close = _angle_close(tokens, cursor + 2, len(tokens))
        if tokens.at(close + 1) == "(" and tokens.at(close + 2) == ")":
            return close + 3
    return None



def collapsible_if(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    package = reader.context.package
    let_chains = package.edition >= 2024 and package.meets(LET_CHAINS)
    found = []
    for index, token in enumerate(tokens.text):
        if token != "if" or tokens.kind[index] != "i":
            continue
        outer = _if_parts(tokens, index)
        if outer is None:
            continue
        condition_start, block = outer
        close = tokens.partner[block]
        if tokens.at(close + 1) == "else":
            continue
        if not let_chains and _is_let_condition(tokens, condition_start, block):
            continue
        inner = block + 1
        if tokens.at(inner) != "if" or tokens.source[tokens.end[block]:tokens.start[inner]].strip():
            continue
        inner_parts = _if_parts(tokens, inner)
        if inner_parts is None:
            continue
        inner_block = inner_parts[1]
        inner_close = tokens.partner[inner_block]
        if tokens.at(inner_close + 1) == "else":
            continue
        after = inner_close + 1
        if tokens.at(after) == ";":
            after += 1
        if after != close:
            continue
        if not let_chains and _is_let_condition(tokens, inner_parts[0], inner_block):
            continue
        if reader.in_macro(index) or reader.in_attribute(index):
            continue
        if reader.reportable(index, "collapsible_if") and reader.reportable(inner, "collapsible_if"):
            found.append(Finding(tokens.line[index], "collapsible_if",
                                 f"the `if` on line {tokens.line[inner]} is all of this `if`'s block"))
    return found


def _if_parts(tokens: Tokens, index: int) -> tuple[int, int] | None:
    """An `if`'s condition start and the `{` of its block. A condition holding
    a closure body or a `match` is left to Clippy."""
    cursor = index + 1
    while cursor < len(tokens):
        token = tokens.text[cursor]
        if token == "{":
            if tokens.at(cursor - 1) in ("|", "||", "move", "=>") or cursor == index + 1:
                return None
            return index + 1, cursor
        if token in ("(", "["):
            cursor = tokens.partner[cursor] + 1
            continue
        if token in (";", "}", "=>", "match", "loop", "unsafe", "async", "while", "for", "if"):
            return None
        cursor += 1
    return None


def _is_let_condition(tokens: Tokens, start: int, end: int) -> bool:
    return "let" in tokens.text[start:end]



# Macros whose expansion names nothing of the module that invokes them: the
# standard library's and the logging, JSON and error crates' the tree uses,
# which reach their own items through `$crate`.
_KNOWN_MACROS = frozenset({
    "assert", "assert_eq", "assert_ne", "debug_assert", "debug_assert_eq", "debug_assert_ne", "cfg", "column",
    "compile_error", "concat", "dbg", "env", "eprint", "eprintln", "file", "format", "format_args",
    "include_bytes", "include_str", "line", "matches", "module_path", "option_env", "panic", "print", "println",
    "stringify", "thread_local", "todo", "unimplemented", "unreachable", "vec", "write", "writeln",
    "trace", "debug", "info", "warn", "error", "event", "span", "trace_span", "debug_span", "info_span",
    "warn_span", "error_span", "json", "anyhow", "bail", "ensure", "format_err",
})
# Types, never traits, by the path an import names them by: an import of a
# trait is used by every call of its methods, which never name it.
_KNOWN_TYPES = frozenset({
    *(f"std::collections::{name}" for name in ("HashMap", "HashSet", "BTreeMap", "BTreeSet", "VecDeque",
                                                "BinaryHeap")),
    *(f"std::time::{name}" for name in ("Duration", "Instant", "SystemTime")),
    "std::path::Path", "std::path::PathBuf", "std::borrow::Cow", "std::marker::PhantomData",
    *(f"std::sync::{name}" for name in ("Arc", "Mutex", "RwLock", "Condvar", "Once", "OnceLock", "LazyLock",
                                         "Barrier", "Weak")),
    *(f"std::sync::mpsc::{name}" for name in ("Sender", "Receiver", "SyncSender")),
    *(f"std::sync::atomic::{name}" for name in ("AtomicBool", "AtomicU8", "AtomicU32", "AtomicU64", "AtomicUsize",
                                                 "AtomicI32", "AtomicI64", "Ordering")),
    "std::rc::Rc", "std::rc::Weak", "std::cell::Cell", "std::cell::RefCell", "std::cell::OnceCell",
    *(f"std::fs::{name}" for name in ("File", "OpenOptions", "Permissions", "Metadata", "DirEntry")),
    *(f"std::process::{name}" for name in ("Command", "Stdio", "Child", "ExitStatus", "Output")),
    *(f"std::ffi::{name}" for name in ("OsStr", "OsString", "CStr", "CString")),
    *(f"std::io::{name}" for name in ("BufReader", "BufWriter", "Cursor", "ErrorKind", "Error")),
    *(f"std::os::unix::net::{name}" for name in ("UnixStream", "UnixListener", "UnixDatagram")),
    *(f"std::os::fd::{name}" for name in ("OwnedFd", "BorrowedFd")),
    "std::cmp::Ordering", "std::cmp::Reverse", "std::ops::Range", "std::ops::RangeInclusive",
    "std::ops::ControlFlow", "std::thread::JoinHandle", "std::fmt::Formatter",
    "serde_json::Value", "serde_json::Map",
})
_LOCAL_PATH_STARTS = ("crate", "self", "super")


def _use_items(tokens: Tokens) -> list[tuple[int, int, list[int]]]:
    """Every private `use` item as (`use` index, `;` index, its outer
    attribute brackets): a `pub` one re-exports what it names."""
    found = []
    for index, token in enumerate(tokens.text):
        if token != "use" or tokens.kind[index] != "i":
            continue
        before = tokens.at(index - 1)
        if before == "pub" or (before == ")" and tokens.at(tokens.partner[index - 1] - 1) == "pub"):
            continue
        attributes, cursor = [], index
        while tokens.at(cursor - 1) == "]":
            open_ = tokens.partner[cursor - 1]
            if tokens.at(open_ - 1) != "#":
                break
            attributes.append(open_)
            cursor = open_ - 1
        if cursor > 0 and tokens.at(cursor - 1) not in (";", "{", "}", "]"):
            continue
        end = index + 1
        while end < len(tokens) and tokens.text[end] != ";":
            end = tokens.partner[end] + 1 if tokens.text[end] in _OPEN else end + 1
        if end < len(tokens):
            found.append((index, end, attributes))
    return found


def _use_bindings(tokens: Tokens, start: int, end: int, prefix: list[str],
                  found: list[tuple[str, int, str]]) -> None:
    """The names a use tree binds, as (name, its token, the path it names);
    a glob binds nothing this reader can see, and `as _` no name."""
    segments = list(prefix)
    cursor = start + 1 if tokens.at(start) == "::" else start
    while cursor < end:
        token = tokens.text[cursor]
        if token == "{":
            close = tokens.partner[cursor]
            inner = cursor + 1
            while inner < close:
                part_end = inner
                while part_end < close and tokens.text[part_end] != ",":
                    part_end = tokens.partner[part_end] + 1 if tokens.text[part_end] in _OPEN else part_end + 1
                if part_end > inner:
                    _use_bindings(tokens, inner, part_end, segments, found)
                inner = part_end + 1
            return
        if tokens.kind[cursor] != "i":
            return
        segments.append(token.removeprefix("r#"))
        if tokens.at(cursor + 1) == "as":
            if tokens.ident(cursor + 2) and tokens.text[cursor + 2] != "_":
                path = segments[:-1] if segments[-1] == "self" else segments
                found.append((tokens.text[cursor + 2].removeprefix("r#"), cursor + 2, "::".join(path)))
            return
        if tokens.at(cursor + 1) != "::":
            if segments[-1] == "self":
                segments.pop()
            if segments and segments[-1] not in _LOCAL_PATH_STARTS:
                found.append((segments[-1], cursor, "::".join(segments)))
            return
        cursor += 2


@dataclass
class PackageIndex:

    types: set[str] = field(default_factory=set)
    traits: set[str] = field(default_factory=set)
    # Names a `pub use` re-exports from another crate, or `*` for an external glob `pub use`:
    # a local path passing through one may reach a trait defined outside this package.
    external_reexports: set[str] = field(default_factory=set)
    # Each `macro_rules!` name with the words of its bodies.
    macros: dict[str, set[str]] = field(default_factory=dict)


_DEFINITION = re.compile(r"\b(struct|enum|union|type|trait)\s+(?:r#)?(\w+)")
_INVOCATION = re.compile(r"(?<![\w$])([^\W\d]\w*)!\s*[(\[{]")
_MACRO_RULES = re.compile(r"macro_rules!\s*(\w+)")
_DECLARED_MOD = re.compile(r"\bmod\s+(?:r#)?(\w+)\b")
_PUB_USE = re.compile(r"(?m)^[ \t]*pub(?:\s*\([^)]*\))?\s+use\s+([^;]+);")


def package_index(texts: Iterable[str]) -> PackageIndex:
    index = PackageIndex()
    for text in texts:
        for kind, name in _DEFINITION.findall(text):
            (index.traits if kind == "trait" else index.types).add(name)
        file_modules = set(_DECLARED_MOD.findall(text))
        for body in _PUB_USE.findall(text):
            try:
                use_tokens = tokenize(f"use {body};")
            except Unreadable:
                continue
            bindings: list[tuple[str, int, str]] = []
            _use_bindings(use_tokens, 1, len(use_tokens) - 1, [], bindings)
            for name, _at, path in bindings:
                first = path.split("::", 1)[0]
                if first not in _LOCAL_PATH_STARTS and first not in file_modules:
                    index.external_reexports.add(name)
            if "*" in use_tokens.text:
                first = use_tokens.text[2] if use_tokens.at(1) == "::" else use_tokens.at(1)
                if first and first not in _LOCAL_PATH_STARTS and first not in file_modules:
                    index.external_reexports.add("*")
        if not _MACRO_RULES.search(text):
            continue
        try:
            tokens = tokenize(text)
        except Unreadable:
            for name in _MACRO_RULES.findall(text):
                index.macros.setdefault(name, set()).update(_WORD.findall(text))
            continue
        for at in range(len(tokens) - 3):
            if tokens.text[at] == "macro_rules" and tokens.at(at + 1) == "!" and tokens.ident(at + 2) \
                    and tokens.at(at + 3) in _OPEN:
                body = tokens.source[tokens.start[at + 3]:tokens.end[tokens.partner[at + 3]]]
                index.macros.setdefault(tokens.text[at + 2], set()).update(_WORD.findall(body))
    return index


def _could_be_trait(name: str, path: str, reader: FileReader, declared_modules: set[str]) -> bool:
    """Whether the imported name may be a trait, used unseen by its methods:
    a lower-case name is a function, module, macro or constant, and a
    capitalised one a type only where the path or the package says so."""
    if not name[:1].isupper() or (len(name) > 1 and name.isupper()):
        return False
    first, *rest = path.split("::")
    normalized = "::".join(["std", *rest]) if first in ("core", "alloc") else path
    if normalized in _KNOWN_TYPES:
        return False
    if (first not in _LOCAL_PATH_STARTS and first not in declared_modules) or reader.context.package_index is None:
        return True
    index = reader.context.package_index()
    if "*" in index.external_reexports or any(segment in index.external_reexports for segment in rest):
        return True
    return name not in index.types or name in index.traits


def _macro_may_name(name: str, reader: FileReader, below: set[str]) -> bool:
    """Whether a macro this module or one below it invokes may expand to `name`: a `macro_rules!` body names items of the module it
    expands in, which reaches its parents' imports through `use super::*`."""
    invoked = {macro for _open, _close, macro in reader.macros()} | {word[:-1] for word in below
                                                                     if word.endswith("!")}
    invoked = {macro for macro in invoked if macro not in _KNOWN_MACROS and macro != "macro_rules"}
    if not invoked:
        return False
    if reader.context.package_index is None:
        return True
    macros = reader.context.package_index().macros
    return any(macro not in macros or name in macros[macro] for macro in invoked)


def unused_imports(reader: FileReader) -> list[Finding]:
    tokens = reader.tokens
    source = tokens.source
    context = reader.context
    if "include!" in source or context.package_index is None:
        return []
    items = _use_items(tokens)
    if not items:
        return []
    # An import inside an inline `mod name { … }` is that module's alone.
    modules = [(tokens.start[index + 2], tokens.end[tokens.partner[index + 2]])
               for index in range(len(tokens) - 2)
               if tokens.text[index] == "mod" and tokens.ident(index + 1) and tokens.at(index + 2) == "{"]
    indexed: dict[tuple[int, int], dict[str, list[int]]] = {}

    def places_in(offset: int) -> dict[str, list[int]]:
        span = min((module for module in modules if module[0] <= offset < module[1]),
                   key=lambda module: module[1] - module[0], default=(0, len(source)))
        if span not in indexed:
            places: dict[str, list[int]] = {}
            for match in _WORD.finditer(source, *span):
                places.setdefault(match.group(), []).append(match.start())
            indexed[span] = places
        return indexed[span]

    declared_modules = {tokens.text[index + 1] for index in range(len(tokens) - 1)
                        if tokens.text[index] == "mod" and tokens.ident(index + 1)}
    outlined = any(tokens.text[index] == "mod" and tokens.ident(index + 1) and tokens.at(index + 2) == ";"
                   for index in range(len(tokens) - 2))
    # In the build without tests a use only test code makes leaves the import unused.
    library = [build for build in context.builds if not build.test]
    occurrence = context.occurrence
    descendants: set[str] | None = None
    # Imports nothing in this file uses, as (name, its token, its path, whether only the library build counts).
    unused: list[tuple[str, int, str, bool]] = []
    for index, end, attributes in items:
        if any(_attribute_parts(tokens, open_)[0] not in ("doc", "allow", "expect", "cfg") for open_ in attributes):
            continue
        if reader.in_macro(index) or not reader.reportable(index, "unused_imports"):
            continue
        start, stop = tokens.start[attributes[-1] - 1 if attributes else index], tokens.end[end]
        in_library = occurrence is not None and any(
            all(evaluate(*scope.cfg, build) is True
                for scope in reader.scopes if scope.cfg is not None and scope.start <= index < scope.end)
            for build in library)
        bindings: list[tuple[str, int, str]] = []
        _use_bindings(tokens, index + 1, end, [], bindings)
        places = places_in(start)
        for name, at, path in bindings:
            elsewhere = [offset for offset in places.get(name, ()) if not start <= offset < stop]
            if elsewhere and (not in_library or any(occurrence(None, offset, name) for offset in elsewhere)):
                continue
            unused.append((name, at, path, in_library))
    if outlined and unused:
        if context.descendants is None:
            return []
        descendants = context.descendants()
        below = [item for item in unused if item[0] in descendants]
        if below:
            library_names = {name for name, _at, _path, in_library in below if in_library}
            used = {name for name, _at, _path, in_library in below if not in_library}
            if library_names and context.descendant_uses is not None:
                library_names -= context.descendant_uses(library_names)
            else:
                used |= library_names
                library_names = set()
            unused = [item for item in unused if item[0] not in used
                      and (item[0] not in descendants or item[0] in library_names)]
    found = []
    for name, at, path, _in_library in unused:
        if _could_be_trait(name, path, reader, declared_modules) or _macro_may_name(name, reader, descendants or set()):
            continue
        found.append(Finding(tokens.line[at], "unused_imports", f"`{name}` is imported and never named"))
    return found



# Attributes a function may carry and still be dead in the build without tests.
_DEAD_CODE_ATTRIBUTES = {"doc", "allow", "expect", "warn", "inline", "must_use", "cold", "track_caller",
                         "deprecated", "rustfmt::skip", "cfg"}
_RESTRICTED = {"crate", "super", "in"}
_WORD = re.compile(r"(?<![\w$])[^\W\d]\w*")
_PATH_ATTRIBUTE = re.compile(r'#\[\s*path\s*=\s*"([^"]*)"')
_INCLUDE = re.compile(r'\binclude!\s*\(\s*"([^"]*)"')
_GENERATED = re.compile(r'\binclude!\s*\(\s*concat!\s*\(\s*env!\s*\(\s*"OUT_DIR"')


def _enclosing_items(tokens: Tokens, index: int, opens: list[int]) -> list[str]:
    """The keywords of the items whose `{` blocks hold `index`, innermost
    first: `impl` for an inherent impl, `impl for` for a trait's, `trait`,
    `extern`, `mod`, `fn`, or `block` for any other block."""
    found = []
    position = bisect.bisect_left(opens, index) - 1
    while position >= 0:
        open_ = opens[position]
        position -= 1
        if tokens.text[open_] != "{" or tokens.partner[open_] < index:
            continue
        cursor, header = open_ - 1, []
        while cursor >= 0 and tokens.text[cursor] not in (";", "{", "}"):
            if tokens.text[cursor] in _CLOSE:
                cursor = tokens.partner[cursor] - 1
                continue
            header.append(cursor)
            cursor -= 1
        header.reverse()
        words = [tokens.text[at] for at in header if tokens.kind[at] == "i"]
        if "impl" in words:
            # `impl Trait for Type`, not the `for<'a>` of a bound.
            trait = any(tokens.text[at] == "for" and tokens.at(at + 1) != "<" for at in header)
            found.append("impl for" if trait else "impl")
        elif "trait" in words:
            found.append("trait")
        elif "extern" in words and "fn" not in words:
            found.append("extern")
        elif "mod" in words:
            found.append("mod")
        elif "fn" in words:
            found.append("fn")
        else:
            found.append("block")
    return found


def _dead_code_functions(tokens: Tokens) -> list[tuple[int, int, list[int], bool]]:
    """Every private, `pub(crate)`, `pub(super)` or `pub(in …)` function that
    is no trait's, as (its name's token, where it starts, its outer attribute
    brackets, whether it is a method of an inherent impl)."""
    found = []
    opens = [index for index, text in enumerate(tokens.text) if text in _OPEN]
    for index, token in enumerate(tokens.text):
        if token != "fn" or tokens.kind[index] != "i" or not tokens.ident(index + 1):
            continue
        cursor = index - 1
        while tokens.at(cursor) in ("const", "async", "unsafe"):
            cursor -= 1
        if tokens.at(cursor) == "extern" or tokens.kind[cursor:cursor + 1] == ["s"]:
            continue
        if tokens.at(cursor) == ")":
            open_ = tokens.partner[cursor]
            if tokens.at(open_ - 1) != "pub" or tokens.at(open_ + 1) not in _RESTRICTED:
                continue
            start = open_ - 1
        elif tokens.at(cursor) == "pub":
            continue
        else:
            start = cursor + 1
        attributes, before = [], start
        while tokens.at(before - 1) == "]":
            bracket = tokens.partner[before - 1]
            if tokens.at(bracket - 1) != "#":
                break
            attributes.append(bracket)
            before = bracket - 1
        if before > 0 and tokens.at(before - 1) not in (";", "{", "}"):
            continue
        name = tokens.text[index + 1]
        if name == "main":
            continue
        items = _enclosing_items(tokens, index, opens)
        owner = next((item for item in items if item != "block"), "mod")
        if owner in ("impl for", "trait", "extern"):
            continue
        found.append((index + 1, start, attributes, owner == "impl"))
    return found


def _test_function_ranges(tokens: Tokens) -> list[tuple[int, int]]:
    ranges = []
    for index, token in enumerate(tokens.text):
        if token == "[" and tokens.at(index - 1) == "#" and tokens.at(index + 1) == "test" \
                and tokens.at(index + 2) == "]":
            after = skip_attributes(tokens, tokens.partner[index] + 1)
            ranges.append((index, unit_end(tokens, after, len(tokens))))
    return ranges


def _exact_cfg_scopes(tokens: Tokens) -> list[tuple[int, int, int, int]]:
    """
    Returns (first, end, pred_start, pred_end) for cfg attributes with certain reach (item, macro
    call, or inner-attribute group).
    Unlike scopes (which over-approximates reach), this drops uncertain spans so dead_code
    conservatively keeps functions.
    """
    found = []
    opens = [index for index, text in enumerate(tokens.text) if text in _OPEN]
    for index, token in enumerate(tokens.text):
        if token != "#":
            continue
        inner = tokens.at(index + 1) == "!"
        bracket = index + 2 if inner else index + 1
        if tokens.at(bracket) != "[":
            continue
        name, start, end = _attribute_parts(tokens, bracket)
        if name != "cfg":
            continue
        if inner:
            first, last = enclosing(tokens, index, opens)
            found.append((first, last, start, end))
            continue
        after = tokens.partner[bracket] + 1
        target = skip_attributes(tokens, after)
        limit = enclosing(tokens, index, opens)[1]
        if item_start(tokens, target) is not None:
            found.append((after, unit_end(tokens, target, limit), start, end))
        elif tokens.ident(target) and tokens.at(target + 1) == "!" and tokens.at(target + 2) in _OPEN:
            found.append((after, tokens.partner[target + 2] + 1, start, end))
    return found


def _possibly_compiled(tokens: Tokens, scopes: list[tuple[int, int, int, int]], index: int,
                       builds: Iterable[Build]) -> bool:
    """Whether some build may compile the token: no `cfg` over it is false there."""
    covering = [(start, end) for first, last, start, end in scopes if first <= index < last]
    return any(all(evaluate(tokens, start, end, build) is not False for start, end in covering)
               for build in builds)


def _names_function(tokens: Tokens, index: int, name: str, method: bool) -> bool:
    """Whether index may reference function name: excludes comments, fn name, fields (name:,
    non-call .name), and method calls on free functions; strings match only attribute paths ("name",
    "a::name") or {name format args.
    """
    if tokens.kind[index] == "s":
        text = tokens.text[index]
        return bool(re.fullmatch(rf'(?:r#*)?"(?:::)?(?:\w+::)*{re.escape(name)}"#*', text)) or "{" + name in text
    before, after = tokens.at(index - 1), tokens.at(index + 1)
    if before == "fn" or after == ":":
        return False
    if before == ".":
        return method and after in ("(", "::")
    return True


def _serde_args_have_with(tokens: Tokens, start: int, end: int) -> bool:
    """Whether a `serde(...)` argument list contains a top-level `with = "..."`."""
    cursor = start
    while cursor < end:
        if (tokens.at(cursor) == "with"
                and tokens.ident(cursor)
                and tokens.at(cursor + 1) == "="
                and cursor + 2 < end
                and tokens.kind[cursor + 2] == "s"
                and (cursor + 3 == end or tokens.at(cursor + 3) == ",")):
            return True
        while cursor < end and tokens.text[cursor] != ",":
            if tokens.text[cursor] in _OPEN:
                cursor = tokens.partner[cursor] + 1
            else:
                cursor += 1
        cursor += 1
    return False


def _cfg_attr_has_serde_with(tokens: Tokens, start: int, end: int, builds: Iterable[Build]) -> bool:
    """Whether a `cfg_attr(predicate, ...)` active in some non-test build contains
    a `serde(..., with = "...")` attribute."""
    comma = start
    while comma < end and tokens.text[comma] != ",":
        if tokens.text[comma] in _OPEN:
            comma = tokens.partner[comma] + 1
        else:
            comma += 1
    if comma >= end or not any(evaluate(tokens, start, comma, build) is not False for build in builds):
        return False
    cursor = comma + 1
    while cursor < end:
        if tokens.at(cursor) == "serde" and tokens.at(cursor + 1) == "(":
            if _serde_args_have_with(tokens, cursor + 2, tokens.partner[cursor + 1]):
                return True
        elif tokens.at(cursor) == "cfg_attr" and tokens.at(cursor + 1) == "(":
            if _cfg_attr_has_serde_with(tokens, cursor + 2, tokens.partner[cursor + 1], builds):
                return True
        while cursor < end and tokens.text[cursor] != ",":
            if tokens.text[cursor] in _OPEN:
                cursor = tokens.partner[cursor] + 1
            else:
                cursor += 1
        cursor += 1
    return False


class _PackageUses:

    def __init__(self, layout: "Layout", package: Package):
        self.layout = layout
        own = layout.package_files(package)
        self.own = set(own)
        self.texts = {path: text for path in own if (text := layout.text(path)) is not None}
        # Files the package compiles from elsewhere by `#[path]`, with every file
        # below their directory for the modules they declare: anything they
        # name outside a comment counts as used.
        directories = set()
        for path, text in self.texts.items():
            for found in _PATH_ATTRIBUTE.finditer(text):
                for base in (PurePosixPath(path).parent, PurePosixPath(path).parent / PurePosixPath(path).stem):
                    target = os.path.normpath(f"{base}/{found.group(1)}").replace(os.sep, "/")
                    if target not in self.own and target in layout.files:
                        directories.add(str(PurePosixPath(target).parent) + "/")
        self.borrowed: dict[str, str] = {}
        if directories:
            prefixes = tuple(sorted(directories))
            for other in layout.files:
                if other.endswith(".rs") and other.startswith(prefixes) and other not in self.own \
                        and (other_text := layout.text(other)) is not None:
                    self.borrowed[other] = other_text
        # Files an `include!` pastes in: compiled wherever an inclusion is.
        self.included: dict[str, list[tuple[str, int]]] = {}
        for path, text in self.texts.items():
            for found in _INCLUDE.finditer(text):
                target = os.path.normpath(f"{PurePosixPath(path).parent}/{found.group(1)}").replace(os.sep, "/")
                self.included.setdefault(target, []).append((path, found.start()))
        self.generated = any(_GENERATED.search(text) for text in self.texts.values())
        self._readers: dict[str, tuple[Tokens, list[tuple[int, int, int, int]], list[tuple[int, int]],
                                       frozenset[Build] | None]] = {}

    def files(self, first: Iterable[str]) -> list[tuple[str, str]]:
        ordered = dict.fromkeys(path for path in first if path in self.texts)
        ordered.update(dict.fromkeys(self.texts))
        return [(path, self.texts[path]) for path in ordered] + list(self.borrowed.items())

    def forget(self, path: str) -> None:
        self._readers.pop(path, None)
        self.layout.release(path)

    def _reader(self, path: str) -> tuple[Tokens, list[tuple[int, int, int, int]], list[tuple[int, int]],
                                          frozenset[Build] | None] | None:
        """A file's tokens, exact `cfg` scopes and test functions, with the
        builds without tests that compile it: None where that is not known."""
        if path not in self._readers:
            tokens = self.layout.tokens(path)
            if tokens is None:
                return None
            builds: frozenset[Build] | None = None
            if path in self.own and path not in self.included:
                placement = self.layout.placement(path)
                if placement is not None and placement.builds:
                    builds = frozenset(build for build in placement.builds if not build.test)
            self._readers[path] = (tokens, _exact_cfg_scopes(tokens), _test_function_ranges(tokens), builds)
        return self._readers[path]

    def _compiled_without_tests(self, path: str, index: int, reader: tuple, seen: frozenset[str]) -> bool:
        tokens, cfg_scopes, test_functions, builds = reader
        if path in self.borrowed:
            return True
        if path in self.included:
            if path in seen or not any(self._position(site, offset, seen | {path})
                                       for site, offset in self.included[path]):
                return False
            builds = frozenset({Build(False, True)})
        elif builds is None:
            return True
        if not builds or any(start <= index < end for start, end in test_functions):
            return False
        return _possibly_compiled(tokens, cfg_scopes, index, builds)

    def _position(self, path: str, offset: int, seen: frozenset[str] = frozenset()) -> bool:
        """Whether code at `offset` of `path` may be compiled without tests."""
        reader = self._reader(path)
        if reader is None:
            return True
        tokens = reader[0]
        index = bisect.bisect_right(tokens.start, offset) - 1
        return self._compiled_without_tests(path, max(index, 0), reader, seen)

    def uses(self, path: str, offset: int, name: str, method: bool) -> bool:
        """Whether the word at `offset` of `path` may name the function outside
        test code: where this reader cannot tell, it may."""
        reader = self._reader(path)
        if reader is None:
            return True
        tokens = reader[0]
        index = bisect.bisect_right(tokens.start, offset) - 1
        if index < 0 or not tokens.start[index] <= offset < tokens.end[index]:
            return False  # A comment.
        if not _names_function(tokens, index, name, method):
            return False
        return self._compiled_without_tests(path, index, reader, frozenset())

    def uses_serde_with(self, path: str) -> bool:
        """Whether `path` compiles a `#[serde(..., with = "...")]` attribute
        outside test code, which generates calls to `serialize` and `deserialize`."""
        reader = self._reader(path)
        if reader is None:
            return True
        tokens, _cfg_scopes, _test_functions, builds = reader
        if path not in self.borrowed and path not in self.included and builds is not None and not builds:
            return False
        effective_builds = (
            frozenset({Build(False, True)}) if path in self.included
            else frozenset({Build(False, None)}) if path in self.borrowed or builds is None
            else builds
        )
        for index, token in enumerate(tokens.text):
            if token != "#" or tokens.at(index + 1) != "[":
                continue
            name, start, end = _attribute_parts(tokens, index + 1)
            if name == "serde":
                matched = _serde_args_have_with(tokens, start, end)
            elif name == "cfg_attr":
                matched = _cfg_attr_has_serde_with(tokens, start, end, effective_builds)
            else:
                continue
            if matched and self._compiled_without_tests(path, index, reader, frozenset()):
                return True
        return False


@dataclass(frozen=True)
class DeadCandidate:
    """A function the build without tests compiles, still to be looked for
    in the rest of its package."""

    path: str
    line: int
    offset: int
    name: str
    method: bool
    # Where its body ends: a use inside it counts once the function itself is used.
    end: int = 0


def dead_code_candidates(path: str, tokens: Tokens, placement: Placement) -> list[DeadCandidate]:
    """
    Returns private/pub(crate)/pub(super) non-trait functions compiled without cfg(test) and not
    #[allow]ed.
    Requires all_features so gated-off features cannot hide callers.
    """
    builds = frozenset(build for build in placement.builds if not build.test)
    if not builds or not placement.package.all_features or "fn" not in tokens.source:
        return []
    reader = FileReader(tokens, Context(placement.package, builds, frozenset(placement.allowed)))
    tests = _test_function_ranges(tokens)
    found = []
    for name_at, start, attributes, method in _dead_code_functions(tokens):
        if any(_attribute_parts(tokens, open_)[0] not in _DEAD_CODE_ATTRIBUTES for open_ in attributes):
            continue
        if reader.in_macro(start) or any(first <= start < last for first, last in tests):
            continue
        if reader.reportable(start, "dead_code"):
            end = unit_end(tokens, start, len(tokens))
            found.append(DeadCandidate(path, tokens.line[name_at], tokens.start[name_at],
                                       tokens.text[name_at].removeprefix("r#"), method,
                                       tokens.end[end - 1] if end > start else tokens.start[name_at]))
    return found


def dead_functions(layout: "Layout", candidates: Iterable[DeadCandidate],
                   uses_of: Callable[[Package], "_PackageUses"] | None = None) -> list[tuple[str, str, str]]:
    by_package: dict[str, list[DeadCandidate]] = {}
    for candidate in candidates:
        package = layout.package(candidate.path)
        if package is not None:
            by_package.setdefault(package.directory, []).append(candidate)
    found = []
    for directory, functions in sorted(by_package.items()):
        package = layout._by_directory[directory]
        uses = uses_of(package) if uses_of is not None else _PackageUses(layout, package)
        if uses.generated:
            continue
        # A name is used once anything but its own definitions names it outside
        # test code; a use inside another candidate's body counts once that one is used.
        pending: dict[str, set[tuple[str, int]]] = {}
        method: dict[str, bool] = {}
        bodies: dict[str, list[tuple[int, int, str]]] = {}
        for candidate in functions:
            # The name, or the name after `r#`.
            pending.setdefault(candidate.name, set()).update(
                {(candidate.path, candidate.offset), (candidate.path, candidate.offset + 2)})
            method[candidate.name] = method.get(candidate.name, False) or candidate.method
            bodies.setdefault(candidate.path, []).append((candidate.offset, candidate.end, candidate.name))
        # The candidates whose bodies use each candidate: used once one of them is.
        called_by: dict[str, set[str]] = {}

        def used(name: str) -> None:
            waiting = [name]
            while waiting:
                current = waiting.pop()
                if pending.pop(current, None) is None:
                    continue
                waiting.extend(callee for callee, callers in called_by.items()
                               if current in callers and callee in pending)

        wanted: re.Pattern | None = None
        wanted_for = 0
        for path, text in uses.files(candidate.path for candidate in functions):
            if not pending:
                break
            read = False
            if ("serialize" in pending or "deserialize" in pending) and "serde" in text and "with" in text:
                read = True
                if uses.uses_serde_with(path):
                    used("serialize")
                    used("deserialize")
                    if not pending:
                        uses.forget(path)
                        break
            # A few names are looked for at the regular expression engine's speed.
            if len(pending) <= 256:
                if wanted_for != len(pending):
                    wanted_for = len(pending)
                    wanted = re.compile(r"(?<![\w$])(?:" + "|".join(
                        re.escape(name) for name in sorted(pending, key=len, reverse=True)) + r")(?!\w)")
                if not wanted.search(text):
                    if read:
                        uses.forget(path)
                    continue
                matches = wanted.finditer(text)
            else:
                matches = (match for match in _WORD.finditer(text) if match.group() in pending)
            offsets: dict[str, list[int]] = {}
            for match in matches:
                if (path, match.start()) not in pending[match.group()]:
                    offsets.setdefault(match.group(), []).append(match.start())
            for name, places in offsets.items():
                for offset in places:
                    if name not in pending:
                        break
                    # An edge more than the code holds only keeps a function, so
                    # a use inside a candidate's body needs no closer reading.
                    inside = [caller for start, end, caller in bodies.get(path, ())
                              if start <= offset < end and caller != name]
                    if inside:
                        if any(caller not in pending for caller in inside):
                            used(name)
                        else:
                            called_by.setdefault(name, set()).update(inside)
                    elif uses.uses(path, offset, name, method[name]):
                        used(name)
            uses.forget(path)
        for candidate in functions:
            if candidate.name in pending:
                found.append((candidate.path, f"{candidate.path}:{candidate.line}: dead_code: `{candidate.name}` is "
                              "called only from test code", RULES["dead_code"]))
    return found



@dataclass(frozen=True)
class Rule:
    lint: str
    hint: Callable[[str], bool]
    run: Callable[[FileReader], list[Finding]]


_CLONE_HINT = re.compile(r"\.clone\(\)\s*,?\s*\]")
_REMAINDER_HINT = re.compile(r"\.len\(\)\s*%|\bas\s+u(?:8|16|32|64|128|size)\s*\)\s*%")
_IF_IN_IF = re.compile(r"\bif\b[^;{}]*\{\s*if\b")
_TEST_MODULE = re.compile(r"#\[cfg\(test\)\][^;{}]*?\bmod\s+\w+\s*\{")
def _test_module_hint(source: str) -> bool:
    """Whether some inline `#[cfg(test)]` module has text after it in its
    module, by counting the raw braces from its own: a module that closes the
    file or its enclosing block leaves nothing for the rule to find."""
    for found in _TEST_MODULE.finditer(source):
        depth = 0
        for brace in re.finditer(r"[{}]", source[found.end() - 1:]):
            depth += 1 if brace.group() == "{" else -1
            if depth == 0:
                rest = source[found.end() - 1 + brace.end():].lstrip()
                if rest and not rest.startswith("}"):
                    return True
                break
        else:
            return True
    return False


RULES_IN_ORDER = (
    Rule("disallowed_methods", lambda source: bool(_DISALLOWED_HINT.search(source)), disallowed_methods),
    Rule("type_complexity", lambda source: "<" in source or "(" in source, type_complexity),
    Rule("items_after_test_module", _test_module_hint, items_after_test_module),
    Rule("cloned_ref_to_slice_refs", lambda source: bool(_CLONE_HINT.search(source)), cloned_ref_to_slice_refs),
    Rule("chunks_exact_to_as_chunks", lambda source: "chunks_exact" in source, chunks_exact_to_as_chunks),
    Rule("manual_is_multiple_of", lambda source: bool(_REMAINDER_HINT.search(source)), manual_is_multiple_of),
    Rule("collapsible_if", lambda source: bool(_IF_IN_IF.search(source)), collapsible_if),
    Rule("unused_imports", lambda source: "use " in source, unused_imports),
)


def file_findings(path: str, source: str, context: Context, tokens: Tokens | None = None) -> list[tuple[str, str]]:
    rules = [rule for rule in RULES_IN_ORDER if rule.hint(source)]
    if not rules:
        return []
    if tokens is None:
        try:
            tokens = tokenize(source)
        except Unreadable:
            return []
    reader = FileReader(tokens, context)
    found = []
    for rule in rules:
        try:
            results = rule.run(reader)
        except (_Bail, KeyError, IndexError):
            # A shape this reader does not follow: Clippy says what it is.
            continue
        for finding in results:
            lint = finding.lint if finding.lint in RUSTC_LINTS else f"clippy::{finding.lint}"
            found.append((f"{path}:{finding.line}: {lint}: {finding.detail}", RULES[finding.lint]))
    return sorted(set(found), key=lambda item: (int(item[0].split(":")[1]), item[0]))



def scanned(paths: Iterable[str]) -> list[str]:
    return [path for path in paths
            if path.endswith(".rs") and not path.startswith("third-party/") and "/third-party/" not in path]


def blob_id(content: bytes) -> str:
    """Git's object id for a file's content, so a working file compares with a commit's."""
    return hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest()


def tree_findings(changed: Iterable[str], files: Iterable[str], read: Callable[[str], bytes | None],
                  packages: Iterable[Package]) -> list[tuple[str, str, str]]:

    def text(path: str) -> str | None:
        data = read(path)
        if data is None:
            return None
        try:
            return data.decode("utf-8")
        except UnicodeDecodeError:
            return None

    layout = Layout(packages, files, text)
    found = []
    by_package: dict[str, list[str]] = {}
    for path in sorted(scanned(changed)):
        owner = layout.package(path)
        if owner is not None:
            by_package.setdefault(owner.directory, []).append(path)

    for package_dir, package_changed in by_package.items():
        dead: list[DeadCandidate] = []
        indexes: dict[str, PackageIndex] = {}
        words: dict[str, frozenset[str]] = {}
        below: dict[str, list[str]] = {}
        package_uses: dict[str, _PackageUses] = {}
        touched_tokens: list[str] = []

        def uses_of(package: Package) -> _PackageUses:
            if package.directory not in package_uses:
                package_uses[package.directory] = _PackageUses(layout, package)
            return package_uses[package.directory]

        def below_of(path: str) -> list[str]:
            """The modules this file declares and every file below their
            directories, a superset of the modules below it."""
            if path not in below:
                found_files, prefixes = set(), []
                for child, _brackets in layout.children(path):
                    if child in layout.files:
                        found_files.add(child)
                        child_path = PurePosixPath(child)
                        directory = child_path.parent if child_path.name == "mod.rs" else child_path.with_suffix("")
                        prefixes.append(f"{directory}/")
                if prefixes:
                    found_files.update(file for file in layout.files
                                       if file.endswith(".rs") and file.startswith(tuple(prefixes)))
                below[path] = sorted(found_files - {path})
            return below[path]

        def words_of(path: str) -> frozenset[str]:
            if path not in words:
                source_text = layout.text(path) or ""
                words[path] = frozenset(_WORD.findall(source_text)) | {
                    f"{name}!" for name in _INVOCATION.findall(source_text)
                }
            return words[path]

        for path in package_changed:
            source = layout.text(path)
            if source is None or not any(rule.hint(source) for rule in RULES_IN_ORDER):
                continue
            placement = layout.placement(path)
            if placement is None or not placement.builds:
                continue
            tokens = layout.tokens(path)
            if tokens is not None:
                dead.extend(dead_code_candidates(path, tokens, placement))
                touched_tokens.append(path)

            def parent_imports(placement: Placement = placement) -> Mapping[str, str | None]:
                merged: dict[str, str | None] = {}
                for parent in placement.parents:
                    parent_tokens = layout.tokens(parent)
                    if parent_tokens is None:
                        continue
                    parent_reader = FileReader(parent_tokens, default_context())
                    for name, target in parent_reader.imports().items():
                        merged[name] = target if merged.get(name, target) == target else None
                return merged

            def descendants(path: str = path) -> set[str]:
                """Every word of the modules below this file, with `name!` for the macros they invoke."""
                words_found: set[str] = set()
                for file in below_of(path):
                    words_found |= words_of(file)
                return words_found

            def index_of(package: Package = placement.package) -> PackageIndex:
                if package.directory not in indexes:
                    indexes[package.directory] = package_index(
                        source_text for file in layout.package_files(package)
                        if (source_text := layout.text(file)) is not None)
                return indexes[package.directory]

            def occurrence(file: str | None, offset: int, name: str, path: str = path,
                           package: Package = placement.package) -> bool:
                return uses_of(package).uses(file or path, offset, name, False)

            def descendant_uses(names: set[str], path: str = path, package: Package = placement.package) -> set[str]:
                uses = uses_of(package)
                used_found: set[str] = set()
                read_count = 0
                for file in below_of(path):
                    remaining = names - used_found
                    if not remaining & words_of(file):
                        continue
                    read_count += 1
                    if read_count > DESCENDANTS_READ:
                        # Past this many modules, the rest count as used: silence costs nothing.
                        return set(names)
                    for match in _WORD.finditer(layout.text(file) or ""):
                        if match.group() in remaining and uses.uses(file, match.start(), match.group(), False):
                            used_found.add(match.group())
                            remaining.discard(match.group())
                    uses.forget(file)
                    if used_found == names:
                        break
                return used_found

            context = Context(placement.package, frozenset(placement.builds), frozenset(placement.allowed),
                              parent_imports, descendants, index_of, occurrence, descendant_uses)
            for finding, rule in file_findings(path, source, context, tokens):
                found.append((path, finding, rule))
            if placement.package.directory in package_uses:
                package_uses[placement.package.directory].forget(path)
        # Run dead-function analysis while this package's parsed tokens are still cached,
        # avoiding redundant re-tokenization, then release the package's token cache.
        found.extend(dead_functions(layout, dead, uses_of))
        for path in touched_tokens:
            layout._tokens.pop(path, None)
        for path in layout.package_files(layout._by_directory[package_dir]):
            layout._tokens.pop(path, None)
    return sorted(found, key=lambda item: (item[0], int(item[1].split(":")[1]), item[1]))


def packages_of(manifests: Mapping[str, Mapping], families: Mapping[str, str],
                clippy_commands: Iterable[str]) -> list[Package]:
    """The packages a Clippy job lints, as it lints them, from their
    manifests, their family (`root`, `app` or `shared`,
    scripts/test_job_coverage.py) and the commands of the Clippy jobs.

    Clippy lints only the packages its run selects: Cargo marks them primary
    (`CARGO_PRIMARY_PACKAGE`), and `clippy-driver` compiles every other crate,
    a workspace member it depends on included, without its lints. So a
    package no Clippy job names — the shared app crates, a member only others
    depend on — is not read here either."""
    commands = list(clippy_commands)
    root = manifests.get("Cargo.toml", {})
    packages = []
    for manifest, document in manifests.items():
        if not isinstance(document.get("package"), dict):
            continue
        family = families.get(manifest, "root")
        directory = str(PurePosixPath(manifest).parent)
        directory = "" if directory == "." else directory
        name = document["package"].get("name", "")
        own = [command for command in commands
               if f"-p {name} " in command or f'"$PWD/{manifest}"' in command
               or (directory and f'"$PWD/{directory}"' in command)]
        if not own:
            continue
        all_targets = any("--all-targets" in command or "--app-directory" in command for command in own)
        all_features = all("--all-features" in command for command in own)
        configuration = ROOT_CONFIGURATION if family == "root" else APPS_CONFIGURATION
        packages.append(package_of(directory, document, configuration, all_targets, all_features,
                                   root if family == "root" else None))
    return packages


def working_tree_findings(root: Path) -> list[tuple[str, str, str]]:
    """Every finding in the whole working tree of SeedDesk's checkout, as
    `tests/vm/test_clippy_early.py` holds it: every file counts as changed."""
    import json
    import sys

    sys.path.insert(0, os.fspath(root / "scripts"))
    from test_job_coverage import rust_packages
    from test_job_model import WorkingTree

    tree = WorkingTree(root)
    packages, _problems = rust_packages(tree)
    definitions = json.loads((root / "TestJobDefinitions.json").read_text())
    commands = [job["command"] for job in definitions["jobs"] if job["id"].startswith("clippy")]
    template = [job["command"] for job in definitions.get("app_job_template", []) if job["id"].startswith("clippy")]
    for package in packages:
        if package.family == "app" and template:
            directory = str(PurePosixPath(package.manifest).parent)
            commands.extend(command.replace("{directory}", directory) for command in template)
    manifests = {package.manifest: tomllib.loads((root / package.manifest).read_text())
                 for package in packages}
    families = {package.manifest: package.family for package in packages}
    files = list(tree.files())

    def read(path: str) -> bytes | None:
        try:
            return (root / path).read_bytes()
        except OSError:
            return None

    all_packages = packages_of(manifests, families, commands)
    rs_files = scanned(files)
    import tree_scan
    workers = min(tree_scan.worker_processes(), len(all_packages))
    if workers < 2:
        return tree_findings(rs_files, files, read, all_packages)
    # Partition scanned `.rs` files by owning package and process independent packages
    # in parallel across forked workers (largest package first to avoid tail stragglers).
    import ctypes
    import pickle
    import selectors
    import signal
    import struct

    owner_layout = Layout(all_packages, files, lambda _p: None)
    grouped: dict[str, list[str]] = {}
    for path in rs_files:
        owner = owner_layout.package(path)
        if owner is not None:
            grouped.setdefault(owner.directory, []).append(path)
    work = []
    for pkg in all_packages:
        pkg_files = grouped.get(pkg.directory)
        if not pkg_files:
            continue
        size = 0
        for path in pkg_files:
            try:
                size += (root / path).stat().st_size
            except OSError:
                continue
        work.append((size, pkg, pkg_files))
    work.sort(key=lambda item: (-item[0], item[1].directory))
    if len(work) < 2:
        return tree_findings(rs_files, files, read, all_packages)
    workers = min(workers, len(work))
    entry_struct = struct.Struct("=I")
    q_reader, q_writer = os.pipe()
    try:
        payload = memoryview(b"".join(entry_struct.pack(index) for index in range(len(work))))
        while payload:
            payload = payload[os.write(q_writer, payload):]
    finally:
        os.close(q_writer)
    parent = os.getpid()
    children: list[tuple[int, int]] = []
    try:
        for _ in range(workers):
            r_fd, w_fd = os.pipe()
            pid = os.fork()
            if pid == 0:
                status = 1
                try:
                    os.close(r_fd)
                    for _p, other in children:
                        os.close(other)
                    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGQUIT):
                        signal.signal(sig, signal.SIG_DFL)
                    ctypes.CDLL(None, use_errno=True).prctl(1, signal.SIGKILL, 0, 0, 0)
                    if os.getppid() == parent:
                        local_found: list[tuple[str, str, str]] = []
                        while True:
                            raw = os.read(q_reader, entry_struct.size)
                            if not raw:
                                break
                            index = entry_struct.unpack(raw)[0]
                            _size, pkg, pkg_files = work[index]
                            local_found.extend(tree_findings(pkg_files, files, read, (pkg,)))
                        data = memoryview(pickle.dumps(local_found, protocol=pickle.HIGHEST_PROTOCOL))
                        while data:
                            data = data[os.write(w_fd, data):]
                        status = 0
                except BaseException:
                    import traceback
                    traceback.print_exc()
                finally:
                    os._exit(status)
            os.close(w_fd)
            children.append((pid, r_fd))
        chunks: dict[int, list[bytes]] = {r_fd: [] for _pid, r_fd in children}
        with selectors.DefaultSelector() as selector:
            for _pid, r_fd in children:
                selector.register(r_fd, selectors.EVENT_READ)
            while selector.get_map():
                for key, _events in selector.select():
                    chunk = os.read(key.fd, 1 << 20)
                    if chunk:
                        chunks[key.fd].append(chunk)
                    else:
                        selector.unregister(key.fd)
        combined: list[tuple[str, str, str]] = []
        for pid, r_fd in children:
            _p, status = os.waitpid(pid, 0)
            os.close(r_fd)
            if status != 0:
                raise RuntimeError(f"clippy_early worker exited with wait status {status}")
            combined.extend(pickle.loads(b"".join(chunks[r_fd])))
        children.clear()
        return sorted(combined, key=lambda item: (item[0], int(item[1].split(":")[1]), item[1]))
    finally:
        for pid, r_fd in children:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.close(r_fd)
            try:
                os.waitpid(pid, 0)
            except ChildProcessError:
                pass
        os.close(q_reader)


if __name__ == "__main__":
    import sys

    found = working_tree_findings(Path(__file__).resolve().parents[1])
    for _path, finding, _rule in found:
        print(finding)
    sys.exit(1 if found else 0)

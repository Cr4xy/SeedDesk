"""Validate the physical privilege boundary without classifying account code as root."""
from __future__ import annotations

import ast
from dataclasses import dataclass, field
from fnmatch import fnmatchcase
import json
from pathlib import PurePosixPath
import posixpath
import re
import sys
import tomllib

from clippy_early import tokenize, Unreadable
import python_source


def privileged(path):
    return path == "root" or path.startswith("root/")


# GNU make reads GNUmakefile or makefile before Makefile, so either would replace the routing root's
# `sudo make` reads before entering root/. The classifier counts all three as root code; the tree
# keeps routing in Makefile alone.
SHADOWING_MAKEFILES = frozenset({"GNUmakefile", "makefile"})


def relative(directory, value):
    if value.startswith("/") or "\\" in value:
        raise ValueError("source paths must be relative to their own tree")
    result = posixpath.normpath(posixpath.join(directory, value))
    if result == ".." or result.startswith("../"):
        raise ValueError("source path escapes the checkout")
    return result


def same_side(source, destination):
    if privileged(source) != privileged(destination):
        raise ValueError(f"source dependency crosses the privilege boundary: {destination}")


def rust_string(token):
    raw = re.fullmatch(r'(?:b|c)?r(#{0,})"(.*)"\1', token, re.S)
    if raw:
        return raw[2]
    literal = token.removeprefix("b").removeprefix("c")[1:-1]
    escapes = {"n": "\n", "r": "\r", "t": "\t", "0": "\0", "\\": "\\", '"': '"', "'": "'"}
    def decode(match):
        value = match[1]
        if value in escapes:
            return escapes[value]
        if value.startswith("x"):
            return chr(int(value[1:], 16))
        if value.startswith("u{"):
            return chr(int(value[2:-1].replace("_", ""), 16))
        if value.startswith("\n"):
            return ""
        raise ValueError("unknown Rust string escape")
    return re.sub(r"\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|\n\s*|.)", decode, literal)


def source_expression(tokens, start, end, manifest, generators):
    if end == start + 2 and tokens.at(start) == "$" and tokens.ident(start + 1):
        return "@parameter/" + tokens.at(start + 1)
    if end == start + 1 and tokens.kind[start] == "s":
        return rust_string(tokens.at(start))
    name = tokens.at(start)
    if tokens.at(start + 1) != "!" or tokens.at(start + 2) != "(" or tokens.partner.get(start + 2) != end - 1:
        raise ValueError("unresolved Rust source expression")
    if name == "env" and tokens.kind[start + 3] == "s":
        variable = rust_string(tokens.at(start + 3))
        if variable == "CARGO_MANIFEST_DIR":
            return "@manifest/" + (manifest or ".")
        if variable == "OUT_DIR":
            return "@generated"
        if variable in generators:
            producers = generators[variable]
            if len({privileged(path) for path in producers}) != 1:
                raise ValueError("generated input has producers on both sides of the privilege boundary")
            return "@producer/" + min(producers)
        raise ValueError("source expression uses an undeclared environment path")
    if name != "concat":
        raise ValueError("unresolved Rust source macro")
    parts, begin, cursor = [], start + 3, start + 3
    while cursor < end - 1:
        if tokens.at(cursor) in ("(", "[", "{"):
            cursor = tokens.partner[cursor] + 1
            continue
        if tokens.at(cursor) == ",":
            parts.append(source_expression(tokens, begin, cursor, manifest, generators))
            begin = cursor + 1
        cursor += 1
    if begin < end - 1:
        parts.append(source_expression(tokens, begin, end - 1, manifest, generators))
    return "".join(parts)


def macro_ranges(tokens):
    return [(index + 3, tokens.partner[index + 3], tokens.at(index + 2))
            for index, token in enumerate(tokens.text) if token == "macro_rules"
            and tokens.at(index + 1) == "!" and tokens.at(index + 3) == "{"
            and index + 3 in tokens.partner]


def manifest_of(path, manifests):
    return max((directory for directory in manifests if path.startswith(directory + "/") or not directory), key=len, default="")


def resolved_calls(name, macro_calls, visited=()):
    if name in visited:
        raise ValueError("recursive source macro forwarding")
    for caller, argument in macro_calls.get(name, []):
        if isinstance(argument, tuple):
            yield from resolved_calls(argument[0], macro_calls, (*visited, name))
        elif argument is None:
            raise ValueError(f"unresolved source argument to {name} in {caller}")
        else:
            yield caller, argument


def rust_dependencies(path, text, manifests, generators, macro_calls, tokens=None):
    tokens = tokens if tokens is not None else tokenize(text)
    manifest = manifest_of(path, manifests)
    attributes = [(index + 1, tokens.partner[index + 1]) for index, token in enumerate(tokens.text)
                  if token == "#" and tokens.at(index + 1) == "[" and index + 1 in tokens.partner]
    for index, token in enumerate(tokens.text):
        if token == "path" and tokens.at(index + 1) == "=" and any(begin < index < end for begin, end in attributes):
            if tokens.kind[index + 2:index + 3] != ["s"]:
                raise ValueError("unresolved Rust module path attribute")
            same_side(path, relative(str(PurePosixPath(path).parent), rust_string(tokens.at(index + 2))))
        if token not in ("include", "include_str", "include_bytes") or tokens.at(index + 1) != "!":
            continue
        open_ = index + 2
        if tokens.at(open_) != "(" or open_ not in tokens.partner:
            raise ValueError("unresolved Rust include form")
        value = source_expression(tokens, open_ + 1, tokens.partner[open_], manifest, generators)
        values = [(path, value)]
        if "@parameter/" in value:
            scope = next(((begin, end, name) for begin, end, name in macro_ranges(tokens) if begin < index < end), None)
            if scope is None or value.count("@parameter/") != 1:
                raise ValueError("unresolved include macro parameter")
            begin, end, owner = scope
            parameter = re.search(r"@parameter/(\w+)", value)[1]
            matchers = []
            for cursor in range(begin + 1, end):
                close = tokens.partner.get(cursor)
                if (tokens.at(cursor) in {"(", "[", "{"} and close is not None
                        and tokens.at(close + 1) == "=>"
                        and close + 2 < index < tokens.partner.get(close + 2, -1)):
                    matchers.append(tokens.text[cursor + 1:close])
            if matchers != [["$", parameter, ":", "literal"]]:
                raise ValueError("source macros must take one literal source argument")
            values = []
            for caller, argument in resolved_calls(owner, macro_calls):
                expanded = re.sub(r"@parameter/\w+", lambda _: argument, value)
                expanded = expanded.replace("@manifest/" + (manifest or "."), "@manifest/" + (manifest_of(caller, manifests) or "."), 1)
                values.append((caller, expanded))
        for reader, value in values:
            include_dependency(reader, value)


def include_dependency(path, value):
    if value.startswith("@generated"):
        if ".." in PurePosixPath(value).parts:
            raise ValueError("generated include escapes its compiler output")
        return
    if value.startswith("@producer/"):
        if ".." in PurePosixPath(value).parts:
            raise ValueError("generated input escapes its declared producer")
        same_side(path, value.removeprefix("@producer/"))
        return
    destination = (relative("", value.removeprefix("@manifest/")) if value.startswith("@manifest/")
                   else relative(str(PurePosixPath(path).parent), value))
    same_side(path, destination)


def cargo_dependencies(path, text, manifests=()):
    document = tomllib.loads(text)
    directory = str(PurePosixPath(path).parent)
    if directory == ".":
        directory = ""

    def visit(value):
        if isinstance(value, dict):
            if isinstance(value.get("path"), str):
                same_side(path, relative(directory, value["path"]))
            for child in value.values():
                visit(child)
        elif isinstance(value, list):
            for child in value:
                visit(child)
    for key, value in document.items():
        if key in ("dependencies", "dev-dependencies", "build-dependencies", "target", "patch", "replace",
                   "lib", "bin", "test", "bench", "example"):
            visit(value)
    visit(document.get("workspace", {}).get("dependencies", {}))
    workspace = document.get("workspace", {})
    for member in workspace.get("members", []):
        pattern = relative(directory, member)
        same_side(path, pattern)
        excludes = [relative(directory, item) for item in workspace.get("exclude", [])]
        for candidate in manifests:
            if fnmatchcase(candidate, pattern) and not any(fnmatchcase(candidate, item) for item in excludes):
                same_side(path, candidate + "/Cargo.toml")
    package = document.get("package", {})
    if isinstance(package.get("workspace"), str):
        same_side(path, relative(directory, package["workspace"]))
    if isinstance(package.get("build"), str):
        same_side(path, relative(directory, package["build"]))


def python_dependencies(path, text, stems, tree=None):
    tree = tree if tree is not None else ast.parse(text, filename=path)
    side = privileged(path)
    # Evaluate source paths, never subprocess arguments or runtime data. Each
    # tree may call the other's independent executable through a process API.
    anchors = {"__file__": path, "root": "", "ROOT": "", "_ROOT": ""}

    def source_path(node):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return node.value
        if isinstance(node, ast.Name):
            return anchors.get(node.id)
        if isinstance(node, ast.Call):
            if isinstance(node.func, ast.Name) and node.func.id in {"str", "Path"} and node.args:
                return source_path(node.args[0])
            if isinstance(node.func, ast.Attribute) and node.func.attr in {"resolve", "absolute"}:
                return source_path(node.func.value)
        if isinstance(node, ast.Attribute) and node.attr == "parent":
            value = source_path(node.value)
            return posixpath.dirname(value) if value is not None else None
        if isinstance(node, ast.Subscript) and isinstance(node.value, ast.Attribute) and node.value.attr == "parents":
            value = source_path(node.value.value)
            if value is not None and isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, int):
                for _ in range(node.slice.value + 1):
                    value = posixpath.dirname(value)
                return value
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            left, right = source_path(node.left), source_path(node.right)
            if left is not None and right is not None:
                return posixpath.normpath(posixpath.join(left, right))
        return None

    for node in python_source.walk(tree):
        if isinstance(node, ast.Assign):
            value = source_path(node.value)
            if value is not None:
                for target in node.targets:
                    if isinstance(target, ast.Name):
                        anchors[target.id] = value
    for node in python_source.walk(tree):
        if not isinstance(node, ast.Call) or not isinstance(node.func, ast.Attribute):
            continue
        owner, method = node.func.value, node.func.attr
        candidate = None
        if method in {"read_text", "read_bytes", "open"}:
            candidate = source_path(owner)
        elif method == "spec_from_file_location" and len(node.args) >= 2:
            candidate = source_path(node.args[1])
        elif method in {"insert", "append", "extend"} and ast.unparse(owner) == "sys.path" and node.args:
            candidate = source_path(node.args[-1])
        source_directories = {"root", "scripts", "src", "crates", "config", "host", "protocols",
                              "supply-chain", "apps", "test-lists", "third-party", "tests", "tools"}
        if candidate is not None and not candidate.startswith("/"):
            parts = [part for part in PurePosixPath(candidate).parts if part not in {".", ".."}]
            if parts and parts[0] in source_directories:
                same_side(path, relative("", candidate))
    for node in python_source.walk(tree):
        names = []
        if isinstance(node, ast.Import):
            names = [item.name for item in node.names]
        elif isinstance(node, ast.ImportFrom):
            if node.level:
                directory = str(PurePosixPath(path).parent)
                destination = relative(directory, "../" * (node.level - 1) + (node.module or "").replace(".", "/"))
                same_side(path, destination)
                continue
            names = [node.module] if node.module else []
        for name in names:
            head = name.split(".", 1)[0]
            if head == "root" and not side:
                raise ValueError("account Python imports privileged source")
            if head in stems[not side] and head not in stems[side] and head not in sys.stdlib_module_names:
                raise ValueError(f"Python import resolves only across the privilege boundary: {name}")


def source_manifests(path, text):
    document = json.loads(text)
    if not isinstance(document, dict):
        return
    entries = document.get("files", [])
    for entry in entries:
        if isinstance(entry, dict) and isinstance(entry.get("source"), str):
            same_side(path, relative("", entry["source"]))
    for program in document.get("programs", []):
        if not isinstance(program, dict) or "root" not in program:
            continue
        for field in ("source", "manifest", "compiler_recipe"):
            if field in program and privileged(program[field]) != program["root"]:
                raise ValueError(f"native {field} disagrees with its privileged source directory")


class _Unresolved(Exception):
    """A Rust file's include names a generated input or a source macro: it is
    resolved once every file has been read (`FileFacts.deferred`)."""


class _AfterEveryFile:
    """Stands in for what only the whole tree knows -- the generated inputs
    and the source macros' callers -- while one file is read alone."""

    def __contains__(self, _key):
        raise _Unresolved

    def __getitem__(self, _key):
        raise _Unresolved

    def get(self, *_arguments):
        raise _Unresolved


_AFTER_EVERY_FILE = _AfterEveryFile()


def selected_sources(files):
    return [path for path in files if not path.startswith(("third-party/", "app-repositories/"))
            and (path.endswith((".rs", ".py", ".sh", ".mk", ".json", "Cargo.toml"))
                 or PurePosixPath(path).name == "Makefile" or path.startswith("root/package/"))]


@dataclass(frozen=True)
class Context:
    """What reading one file needs to know about the whole tree: the module
    names each side's Python offers and the directories of Cargo manifests."""
    stems: dict
    manifests: frozenset


def context(files):
    stems = {False: set(), True: set()}
    for path in selected_sources(files):
        if path.endswith(".py"):
            stems[privileged(path)].add(PurePosixPath(path).stem)
            if path.endswith("/__init__.py"):
                stems[privileged(path)].add(PurePosixPath(path).parent.name)
    manifests = frozenset(str(PurePosixPath(path).parent).removeprefix(".") for path in files if path.endswith("Cargo.toml"))
    return Context(stems, manifests)


@dataclass
class FileFacts:
    """Single-file scan results (`file_facts`): generated inputs, macro calls, finding (or
    `deferred` for whole-tree inputs/callers), and stored `prepass_error`/`error` so `problems`
    raises in file order.
    """
    generators: list = field(default_factory=list)
    macro_calls: list = field(default_factory=list)
    prepass_error: BaseException | None = None
    finding: str | None = None
    deferred: bool = False
    error: BaseException | None = None


def file_facts(path, data, boundary):
    """Scan one source file from `selected_sources` under `python_source.shared()` so Python AST
    parsing and Rust tokenization run once across whole-tree gathering and dependency checks.
    """
    with python_source.shared():
        return _file_facts(path, data, boundary)


def _file_facts(path, data, boundary):
    facts = FileFacts()
    tokens = python = None
    try:
        text = data.decode("utf-8")
        if path.endswith(".py"):
            python = python_source.parse(text)
            for node in python_source.walk(python):
                if (isinstance(node, ast.Assign) and isinstance(node.value, ast.Constant)
                        and isinstance(node.value.value, str) and re.fullmatch(r"SEEDDESK_[A-Z_]+", node.value.value)):
                    facts.generators.append(node.value.value)
        elif path.endswith(".sh"):
            facts.generators.extend(re.findall(r'(?m)^\s*"(SEEDDESK_[A-Z_]+)=', text))
        elif path.endswith(".rs"):
            tokens = tokenize(text)
            ranges = macro_ranges(tokens)
            for index, name in enumerate(tokens.text):
                if (not tokens.ident(index) or tokens.at(index + 1) != "!" or tokens.at(index + 2) != "("
                        or any(begin <= index <= end and owner == name for begin, end, owner in ranges)):
                    continue
                close = tokens.partner.get(index + 2)
                if close == index + 3:
                    continue
                nested = next((owner for begin, end, owner in ranges if begin <= index <= end), None)
                argument = (rust_string(tokens.at(index + 3))
                            if not nested and tokens.kind[index + 3:index + 4] == ["s"] else None)
                if nested and close == index + 5 and tokens.at(index + 3) == "$" and tokens.ident(index + 4):
                    argument = (nested, tokens.at(index + 4))
                facts.macro_calls.append((name, argument))
    except Exception as error:
        facts.prepass_error = error
        return facts
    try:
        _dependencies(path, data, boundary, _AFTER_EVERY_FILE, _AFTER_EVERY_FILE, tokens, python)
    except _Unresolved:
        facts.deferred = True
    except (ValueError, SyntaxError, Unreadable, IndexError) as error:
        facts.finding = str(error)
    except Exception as error:
        facts.error = error
    return facts


def _dependencies(path, data, boundary, generators, macro_calls, tokens=None, python=None):
    manifests, stems = boundary.manifests, boundary.stems
    text = data.decode("utf-8")
    if path.endswith("Cargo.toml"):
        cargo_dependencies(path, text, manifests)
    elif path.endswith(".rs"):
        rust_dependencies(path, text, manifests, generators, macro_calls, tokens)
        if PurePosixPath(path).name == "build.rs":
            manifest = manifest_of(path, manifests)
            for value in re.findall(r'cargo(?:::|:)rerun-if-changed=([^"\n{}]+)', text):
                same_side(path, relative(manifest, value))
            for expression in re.findall(r'\bfs::(?:read|read_to_string|copy)\s*\(\s*("(?:[^"\\]|\\.)*")', text):
                same_side(path, relative(manifest, rust_string(expression)))
            if privileged(path):
                if re.search(r'\b(?:fs::(?:read|read_to_string|copy)|File::open)\s*\(\s*(?!\s*")\S', text):
                    raise ValueError("privileged build source reads must name literal private inputs")
            else:
                tokens = tokens if tokens is not None else tokenize(text)
                for index, kind in enumerate(tokens.kind):
                    if kind == "s":
                        value = rust_string(tokens.at(index))
                        if not value.startswith("/") and privileged(posixpath.normpath(posixpath.join(manifest, value))):
                            raise ValueError("account build script names a privileged source input")
    elif path.endswith(".py"):
        python_dependencies(path, text, stems, python)
    elif path.endswith(".json") and ('"files"' in text or '"programs"' in text):
        source_manifests(path, text)
    if (path.endswith((".sh", ".mk")) or PurePosixPath(path).name == "Makefile"
            or path.startswith("root/package/")):
        for source in re.findall(r'(?m)^\s*(?:\.|source|include)\s+["\x27]?([^"\x27\s]+)', text):
            if source == "\\":
                continue  # A continued argument to the preceding command.
            anchored = any(variable in source for variable in ("$ROOT/", "${ROOT}/", "$(CURDIR)/", "$(SEEDDESK_ROOT)/", "$location_directory/"))
            value = source.replace("$location_directory/", str(PurePosixPath(path).parent) + "/")
            for variable in ("$ROOT/", "${ROOT}/", "$(CURDIR)/", "$(SEEDDESK_ROOT)/"):
                value = value.replace(variable, "")
            if value.startswith("/"):
                raise ValueError("shell source paths must stay relative to their own tree")
            if "$" in value:
                raise ValueError("unresolved shell or Make source path")
            same_side(path, relative("" if anchored else str(PurePosixPath(path).parent), value))


def problems(tree, directory=None, *, contents=None, facts=None):
    """Return `(path, reason)` crossings in file-listing order; optional `contents` and `facts` let
    callers (e.g. multi-process tree checks) supply pre-read bytes and `file_facts`.
    """
    files = set(tree.files())
    if "root/Cargo.toml" not in files:
        return []
    found = [(path, "make reads this before Makefile, so root's sudo make would run it instead of the "
                    "routing in Makefile; keep the top-level make routing in Makefile alone")
             for path in sorted(files & SHADOWING_MAKEFILES)]
    identities = tree.input_identities() if hasattr(tree, "input_identities") else {}
    for path in files:
        if path.startswith(("third-party/", "app-repositories/")):
            continue
        identity = identities.get(path)
        is_link = identity is not None and identity[0] == "120000"
        if identity is None and directory is not None:
            is_link = (directory / path).is_symlink()
        if is_link:
            try:
                if privileged(path):
                    raise ValueError("privileged inputs must be real files, never source symlinks")
                target = (tree.read(path).decode() if identity is not None
                          else str((directory / path).readlink()))
                same_side(path, relative(str(PurePosixPath(path).parent), target))
            except ValueError as error:
                found.append((path, str(error)))
    selected = selected_sources(files)
    sources = (tree.read_many(selected) if contents is None
               else {path: contents[path] for path in dict.fromkeys(selected)})
    boundary = context(files)
    if facts is None:
        facts = {path: file_facts(path, data, boundary) for path, data in sources.items()}
    # Compiler-supplied inputs name the script that actually supplies their
    # environment binding. An inherited, undeclared environment path refuses.
    generators, macro_calls = {}, {}
    for path in sources:
        if facts[path].prepass_error is not None:
            raise facts[path].prepass_error
        for name in facts[path].generators:
            generators.setdefault(name, set()).add(path)
        for name, argument in facts[path].macro_calls:
            macro_calls.setdefault(name, []).append((path, argument))
    for path, data in sources.items():
        read = facts[path]
        if read.error is not None:
            raise read.error
        if read.deferred:
            try:
                _dependencies(path, data, boundary, generators, macro_calls)
            except (ValueError, SyntaxError, Unreadable, IndexError) as error:
                found.append((path, str(error)))
        elif read.finding is not None:
            found.append((path, read.finding))
    return found

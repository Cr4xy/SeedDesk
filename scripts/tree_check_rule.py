"""Declarative driver and shared AST/Rust scanning helpers for `scripts/*_check.py`.

Every whole-file `make tree-check` rule (`scripts/test_jobs.py`) exposes a small
uniform interface: `scanned`, `findings`, `tree_findings`, standalone working-tree
entry points (`working_tree_contents`, `working_tree_findings`, CLI) and — for
rules with a shrinking `LISTED` or `EXISTING` table — `gone`, `listing`,
`stale_existing` and `stale_findings`. `TreeCheckRule`, `ListedCheckRule` and
`ExistingCheckRule` factor out that driver skeleton without changing any rule's
CLI, error wording, memoization/shadow contract or scanning semantics.
"""

from __future__ import annotations

import ast
import io
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import tokenize
from typing import Any, Callable, Iterable, Iterator, Mapping, Sequence

#: Function definition AST node types.
FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)
#: Scope-creating AST node types (functions, classes and lambdas).
SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)

_RUST_FUNCTION = re.compile(r"\bfn\s+(\w+)")


# Working tree & CLI --------------------------------------------------------


def working_tree_contents(root: Path, scanned: Callable[[Iterable[str]], list[str]], *,
                          pathspecs: Sequence[str] = (), follow_symlinks: bool = True,
                          extra: Callable[[str], bool] | None = None) -> dict[str, bytes]:
    """Read the scanned files of what the checkout at `root` would commit: tracked
    and untracked, unignored files, as `make tree-check` reads them."""
    command = ["git", "-C", os.fspath(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"]
    if pathspecs:
        command.extend(["--", *pathspecs])
    raw_listing = subprocess.run(command, check=True, capture_output=True).stdout
    paths = [raw.decode("utf-8", "surrogateescape") for raw in filter(None, raw_listing.split(b"\0"))]
    wanted = set(scanned(paths))
    if extra is not None:
        wanted.update(path for path in paths if extra(path))
    contents: dict[str, bytes] = {}
    for path in paths:
        if path not in wanted:
            continue
        target = root / path
        if not target.is_file() or (not follow_symlinks and target.is_symlink()):
            continue
        try:
            contents[path] = target.read_bytes()
        except (FileNotFoundError, IsADirectoryError):
            continue
    return contents


def run_cli(working_tree_findings_fn: Callable[[Path], list[tuple[str, str, str]]], root: Path, *,
            argv: Iterable[str] = (), listing_fn: Callable[[Mapping[str, bytes]], Mapping[str, int]] | None = None,
            working_tree_contents_fn: Callable[[Path], dict[str, bytes]] | None = None,
            exit_on_findings: bool = True) -> int:
    """Run a check script's standalone CLI, printing findings (or `--listing` counts)."""
    if listing_fn is not None and working_tree_contents_fn is not None and list(argv) == ["--listing"]:
        for path, count in listing_fn(working_tree_contents_fn(root)).items():
            print(f"    {path!r}: {count},")
        return 0
    found = working_tree_findings_fn(root)
    for _path, finding, _rule in found:
        print(finding)
    return 1 if (found and exit_on_findings) else 0


# Error decoding & shrinking-list formatting --------------------------------


def decode_and_check(path: str, content: bytes, analyze: Callable[[str, str], list[tuple[str, str]]],
                     unreadable: str, *, parse_errors: tuple[type[BaseException], ...] = (
                         SyntaxError, ValueError, tokenize.TokenError),
                     combined_error: bool = False, error_type_only: bool = False) -> list[tuple[str, str]]:
    """Decode `content` as UTF-8 and run `analyze(path, source)`, turning decode/parse
    errors into standard `(finding, unreadable)` tuples."""
    if combined_error:
        try:
            return analyze(path, content.decode("utf-8"))
        except (UnicodeDecodeError, *parse_errors) as error:
            detail = type(error).__name__ if error_type_only else error
            return [(f"{path}: cannot be read ({detail})", unreadable)]
    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", unreadable)]
    if not parse_errors:
        return analyze(path, source)
    try:
        return analyze(path, source)
    except parse_errors as error:
        return [(f"{path}: cannot be read ({error})", unreadable)]


def shrinking_list_deficit(path: str, count: int, allowed: int, subject: str, self_path: str) -> tuple[str, str]:
    """Standard shrinking-list finding when a listed file holds fewer sites than listed."""
    lowered = f"lower its count to {count}" if count else "remove its entry"
    return (f"{path}: has {count} {subject}, {allowed} listed",
            f"the list only shrinks: {lowered} in LISTED ({self_path})")


# Declarative rule drivers --------------------------------------------------


class TreeCheckRule:
    """Declarative driver for a `make tree-check` rule module."""

    def __init__(self, scanned: Callable[[Iterable[str]], list[str]], *,
                 analyze: Callable[[str, str], list[tuple[str, str]]] | None = None,
                 findings: Callable[..., list[tuple[str, str]]] | None = None,
                 unreadable: str = "",
                 parse_errors: tuple[type[BaseException], ...] = (SyntaxError, ValueError, tokenize.TokenError),
                 combined_error: bool = False, error_type_only: bool = False,
                 precheck: Callable[[bytes], bool] | None = None,
                 settle: Callable[[Mapping[str, bytes]], Mapping[str, Any]] | None = None,
                 stale_findings: Callable[[Mapping[str, bytes]], list[tuple[str, str, str]]] | None = None,
                 parallel: bool = False, pathspecs: Sequence[str] = (), follow_symlinks: bool = True,
                 extra_working_paths: Callable[[str], bool] | None = None, exit_on_findings: bool = True,
                 namespace: Mapping[str, Any] | None = None) -> None:
        self.scanned = scanned
        self._analyze = analyze
        self._findings = findings
        self.unreadable = unreadable
        self.parse_errors = parse_errors
        self.combined_error = combined_error
        self.error_type_only = error_type_only
        self._precheck = precheck
        self._settle = settle
        self._stale_findings = stale_findings
        self.parallel = parallel
        self.pathspecs = tuple(pathspecs)
        self.follow_symlinks = follow_symlinks
        self._extra_working_paths = extra_working_paths
        self.exit_on_findings = exit_on_findings
        self._namespace = namespace

    def _resolve(self, name: str, default: Any) -> Any:
        if self._namespace is not None and name in self._namespace:
            return self._namespace[name]
        return default

    def _active_findings(self) -> Callable[..., list[tuple[str, str]]]:
        return self._resolve("findings", self._findings if self._findings is not None else self.findings)

    def _active_stale(self) -> Callable[[Mapping[str, bytes]], list[tuple[str, str, str]]] | None:
        if self._stale_findings is None:
            return None
        return self._resolve("stale_findings", self._stale_findings)

    def findings(self, path: str, content: bytes) -> list[tuple[str, str]]:
        """Run this rule over one file, returning `(finding, rule)` pairs."""
        if self._findings is not None:
            return self._findings(path, content)
        if self._precheck is not None and not self._precheck(content):
            return []
        assert self._analyze is not None
        return decode_and_check(path, content, self._analyze, self.unreadable, parse_errors=self.parse_errors,
                                combined_error=self.combined_error, error_type_only=self.error_type_only)

    def tree_findings(self, contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
        """Run this rule over every scanned file in `contents`, in sorted path order."""
        findings_fn = self._active_findings()
        stale_fn = self._active_stale()
        scanned_fn = self._resolve("scanned", self.scanned)
        paths = sorted(scanned_fn(contents))
        if self._settle is not None:
            settle_fn = self._resolve("settle", self._settle)
            settled = settle_fn({path: contents[path] for path in paths})
            read_fn: Callable[[str, bytes], list[tuple[str, str]]] = (
                lambda path, data: findings_fn(path, data, **settled))
        else:
            read_fn = findings_fn
        if self.parallel:
            import tree_scan

            return tree_scan.scan_tree(contents, paths, read_fn, stale_fn=stale_fn)
        found = [(path, finding, rule) for path in paths for finding, rule in read_fn(path, contents[path])]
        if stale_fn is not None:
            found.extend(stale_fn(contents))
        return found

    def working_tree_contents(self, root: Path) -> dict[str, bytes]:
        """Read every scanned file of the checkout at `root`."""
        return working_tree_contents(root, self._resolve("scanned", self.scanned), pathspecs=self.pathspecs,
                                     follow_symlinks=self.follow_symlinks, extra=self._extra_working_paths)

    def working_tree_findings(self, root: Path) -> list[tuple[str, str, str]]:
        """Run `tree_findings` over `working_tree_contents(root)`."""
        contents_fn = self._resolve("working_tree_contents", self.working_tree_contents)
        tree_fn = self._resolve("tree_findings", self.tree_findings)
        return tree_fn(contents_fn(root))

    def entry_points(self) -> tuple[Callable, Callable, Callable]:
        """Return `(findings, tree_findings, working_tree_findings)` for explicit module-level binding."""
        return self.findings, self.tree_findings, self.working_tree_findings

    def tree_entry_points(self) -> tuple[Callable, Callable]:
        """Return `(tree_findings, working_tree_findings)` for rules with a custom `findings`."""
        return self.tree_findings, self.working_tree_findings

    def cli(self, root: Path | None = None, argv: Iterable[str] = ()) -> int:
        """Standalone CLI entry point."""
        target = Path(__file__).resolve().parents[1] if root is None else root
        wtf = self._resolve("working_tree_findings", self.working_tree_findings)
        return run_cli(wtf, target, argv=argv, exit_on_findings=self.exit_on_findings)


class ListedCheckRule(TreeCheckRule):
    """Driver for rules with a per-file count table (`LISTED: dict[str, int]`) that only shrinks."""

    def __init__(self, scanned: Callable[[Iterable[str]], list[str]],
                 sites: Callable[[str, str], list[tuple[int, str]]], *, rule: str, unreadable: str,
                 count_label: str, self_path: str, namespace: Mapping[str, Any],
                 parallel: bool = False) -> None:
        super().__init__(scanned, unreadable=unreadable, parallel=parallel, namespace=namespace)
        self._sites = sites
        self.rule = rule
        self.count_label = count_label
        self.self_path = self_path

    def _listed(self, listed: Mapping[str, int] | None) -> Mapping[str, int]:
        if listed is not None:
            return listed
        assert self._namespace is not None
        return self._namespace["LISTED"]

    def file_sites(self, path: str, content: bytes) -> tuple[list[tuple[int, str]], str | None]:
        """Decode and collect `(line, text)` sites for one file, or return an unreadable message."""
        try:
            source = content.decode("utf-8")
        except UnicodeDecodeError as error:
            return [], f"{path}: is not UTF-8 text ({error.reason})"
        try:
            return self._resolve("sites", self._sites)(path, source), None
        except (SyntaxError, ValueError, tokenize.TokenError) as error:
            return [], f"{path}: cannot be read ({error})"

    def findings(self, path: str, content: bytes, listed: Mapping[str, int] | None = None) -> list[tuple[str, str]]:
        """Judge one file against its listed count, refusing increases and stale counts."""
        allowed = self._listed(listed).get(path, 0)
        found, unreadable = self.file_sites(path, content)
        if unreadable is not None:
            return [(unreadable, self.unreadable)]
        if len(found) > allowed:
            if allowed == 0:
                return [(f"{path}:{line}: {text}", self.rule) for line, text in found]
            where = ", ".join(str(line) for line, _text in found)
            return [(f"{path}: {len(found)} {self.count_label} (lines {where}), {allowed} listed", self.rule)]
        if len(found) < allowed:
            lowered = f"lower its count to {len(found)}" if found else "remove its entry"
            return [(f"{path}: {len(found)} {self.count_label}, {allowed} listed",
                     f"the list only shrinks: {lowered} in LISTED ({self.self_path})")]
        return []

    def tree_findings(self, contents: Mapping[str, bytes],
                      listed: Mapping[str, int] | None = None) -> list[tuple[str, str, str]]:
        """Judge every scanned file of `contents` against `listed` (defaulting to module `LISTED`)."""
        active = self._listed(listed)
        findings_fn = self._active_findings()
        read_fn: Callable[[str, bytes], list[tuple[str, str]]] = lambda path, data: findings_fn(path, data, active)
        paths = sorted(self._resolve("scanned", self.scanned)(contents))
        if self.parallel:
            import tree_scan

            return tree_scan.scan_tree(contents, paths, read_fn)
        return [(path, finding, rule) for path in paths for finding, rule in read_fn(path, contents[path])]

    def gone(self, paths: Iterable[str], listed: Mapping[str, int] | None = None) -> list[str]:
        """Listed files that are no longer among `scanned(paths)`."""
        present = set(self._resolve("scanned", self.scanned)(paths))
        return sorted(path for path in self._listed(listed) if path not in present)

    def listing(self, contents: Mapping[str, bytes]) -> dict[str, int]:
        """Count sites per scanned file in `contents`, for building an initial `LISTED` map."""
        counts: dict[str, int] = {}
        for path in sorted(self._resolve("scanned", self.scanned)(contents)):
            found, _unreadable = self.file_sites(path, contents[path])
            if found:
                counts[path] = len(found)
        return counts

    def listed_entry_points(self) -> tuple[Callable, Callable, Callable, Callable, Callable, Callable]:
        """Return `(findings, tree_findings, gone, listing, working_tree_contents, working_tree_findings)`."""
        return (self.findings, self.tree_findings, self.gone, self.listing,
                self.working_tree_contents, self.working_tree_findings)

    def main(self, argv: Iterable[str]) -> int:
        """Standalone CLI supporting `--listing` and default working-tree checking."""
        root = Path(__file__).resolve().parents[1]
        return run_cli(
            self._resolve("working_tree_findings", self.working_tree_findings), root, argv=argv,
            listing_fn=self._resolve("listing", self.listing),
            working_tree_contents_fn=self._resolve("working_tree_contents", self.working_tree_contents))


class ExistingCheckRule(TreeCheckRule):
    """Driver for rules with a shrinking `EXISTING: frozenset[str]` (`path::owner`) exemption set."""

    def __init__(self, scanned: Callable[[Iterable[str]], list[str]],
                 analyze: Callable[[str, str], list[tuple[str, str]]],
                 unexplained: Callable[[str, str], Sequence[tuple[Any, ...]]], *,
                 unreadable: str, stale: str, namespace: Mapping[str, Any]) -> None:
        self._unexplained = unexplained
        self.stale = stale
        super().__init__(scanned, analyze=analyze, unreadable=unreadable, stale_findings=self.stale_findings,
                         namespace=namespace)

    def _existing(self) -> frozenset[str]:
        assert self._namespace is not None
        return self._namespace["EXISTING"]

    def stale_existing(self, contents: Mapping[str, bytes]) -> list[str]:
        """Entries of `EXISTING` whose file is in `contents` but no longer holds that finding."""
        existing = self._existing()
        present: set[str] = set()
        held: set[str] = set()
        for path in {entry.split("::", 1)[0] for entry in existing}:
            if path not in contents:
                continue
            held.add(path)
            try:
                present.update(f"{path}::{item[0]}" for item in self._unexplained(path, contents[path].decode("utf-8")))
            except (UnicodeDecodeError, SyntaxError, ValueError, tokenize.TokenError):
                continue
        return sorted(entry for entry in existing - present if entry.split("::", 1)[0] in held)

    def gone(self, paths: Iterable[str]) -> list[str]:
        """Entries of `EXISTING` whose file is no longer among `scanned(paths)`."""
        existing = self._existing()
        present = set(self._resolve("scanned", self.scanned)(list(paths)))
        return sorted(entry for entry in existing if entry.split("::", 1)[0] not in present)

    def existing_entry_points(self) -> tuple[Callable, Callable, Callable, Callable, Callable, Callable, Callable]:
        """Return `(findings, stale_existing, gone, stale_findings, tree_findings, working_tree_contents, working_tree_findings)`."""
        return (self.findings, self.stale_existing, self.gone, self.stale_findings,
                self.tree_findings, self.working_tree_contents, self.working_tree_findings)

    def stale_findings(self, contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
        """Stale `EXISTING` entries formatted as `(path, entry, stale_rule)`."""
        stale_fn = self._resolve("stale_existing", self.stale_existing)
        return [(entry.split("::", 1)[0], entry, self.stale) for entry in stale_fn(contents)]


# Shared AST & comment helpers ----------------------------------------------


def own_nodes(scope: ast.AST, *, stop: tuple[type[ast.AST], ...] = SCOPES,
              include_stop: bool = True) -> Iterator[ast.AST]:
    """Yield every descendant of `scope` outside nested `stop` scopes."""
    pending = list(ast.iter_child_nodes(scope))
    while pending:
        node = pending.pop()
        if isinstance(node, stop):
            if include_stop:
                yield node
            continue
        yield node
        pending.extend(ast.iter_child_nodes(node))


def own_body_nodes(nodes: Iterable[ast.AST], *, stop: tuple[type[ast.AST], ...] = SCOPES,
                   include_stop: bool = False) -> Iterator[ast.AST]:
    """Yield every node in `nodes` and their descendants outside nested `stop` scopes."""
    pending = list(nodes) if include_stop else [node for node in nodes if not isinstance(node, stop)]
    while pending:
        node = pending.pop()
        yield node
        if not isinstance(node, stop):
            if include_stop:
                pending.extend(ast.iter_child_nodes(node))
            else:
                pending.extend(child for child in ast.iter_child_nodes(node) if not isinstance(child, stop))


def ast_parents(tree: ast.AST) -> dict[ast.AST, ast.AST]:
    """Map every AST child node in `tree` to its immediate parent."""
    return {child: parent for parent in ast.walk(tree) for child in ast.iter_child_nodes(parent)}


def call_name(node: ast.AST) -> str:
    """Attribute or identifier name of a callee AST node, or empty string."""
    return node.attr if isinstance(node, ast.Attribute) else node.id if isinstance(node, ast.Name) else ""


def ast_docstrings(tree: ast.AST) -> set[int]:
    """Object ids of string-literal `ast.Constant` nodes that serve as docstrings in `tree`."""
    found: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, (*FUNCTIONS, ast.ClassDef, ast.Module)) and node.body:
            first = node.body[0]
            if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant) \
                    and isinstance(first.value.value, str):
                found.add(id(first.value))
    return found


def ast_number(node: ast.AST, known: Mapping[str, float], *, floor_div: bool = False) -> float | None:
    """Evaluate a numeric literal, known constant name, or arithmetic expression of them."""
    if isinstance(node, ast.Constant) and type(node.value) in (int, float):
        return node.value
    if isinstance(node, ast.Name):
        return known.get(node.id)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.USub, ast.UAdd)):
        operand = ast_number(node.operand, known, floor_div=floor_div)
        return None if operand is None else (-operand if isinstance(node.op, ast.USub) else operand)
    ops: tuple[type[ast.operator], ...] = (ast.Add, ast.Sub, ast.Mult, ast.Div, ast.FloorDiv) if floor_div else (
        ast.Add, ast.Sub, ast.Mult, ast.Div)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ops):
        left = ast_number(node.left, known, floor_div=floor_div)
        right = ast_number(node.right, known, floor_div=floor_div)
        if left is None or right is None:
            return None
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.Mult):
            return left * right
        if right == 0:
            return None
        return left // right if isinstance(node.op, ast.FloorDiv) else left / right
    return None


def comment_marked(comment: str, marker: str | tuple[str, ...], chars: str | None = " \t:-—#") -> bool:
    """Whether `comment` carries `marker` (or any marker in a tuple) followed by a non-empty reason."""
    markers = (marker,) if isinstance(marker, str) else marker
    for item in markers:
        at = comment.find(item)
        if at >= 0 and comment[at + len(item):].strip(chars):
            return True
    return False


def python_comments(source: str, marker: str, chars: str = " \t:-—#") -> tuple[set[int], set[int]]:
    """Return `(marked_lines, comment_only_lines)` for Python `source` and exemption `marker`."""
    marked: set[int] = set()
    code_lines: set[int] = set()
    comments: set[int] = set()
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        if token.type == tokenize.COMMENT:
            comments.add(token.start[0])
            if comment_marked(token.string, marker, chars):
                marked.add(token.start[0])
        elif token.type not in (tokenize.NL, tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT, tokenize.ENDMARKER):
            code_lines.update(range(token.start[0], token.end[0] + 1))
    return marked, comments - code_lines


def line_exempt(line: int, marked: set[int], preamble: set[int]) -> bool:
    """Whether `line`, or contiguous preamble lines directly above it, carries a mark."""
    while True:
        if line in marked:
            return True
        line -= 1
        if line not in preamble:
            return False


def qualified_function_lines(tree: ast.Module,
                             predicate: Callable[[ast.AST], bool]) -> list[tuple[str, ast.AST, list[int]]]:
    """Return `(qualified_name, scope_node, sorted_lines)` for every function and module top-level
    whose own code contains nodes matching `predicate`."""
    found: list[tuple[str, ast.AST, list[int]]] = []
    stop = (*FUNCTIONS, ast.ClassDef)

    def visit(node: ast.AST, prefix: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".")
            elif isinstance(child, FUNCTIONS):
                lines = sorted({item.lineno for item in own_nodes(child, stop=stop) if predicate(item)})
                if lines:
                    found.append((prefix + child.name, child, lines))
                visit(child, prefix + child.name + ".")
            else:
                visit(child, prefix)

    visit(tree, "")
    module_top = [node for node in tree.body if not isinstance(node, stop)]
    lines = sorted({item.lineno for item in own_body_nodes(module_top, stop=SCOPES, include_stop=True)
                    if predicate(item)})
    if lines:
        found.append(("<module>", tree, lines))
    return found


def unexplained_functions(path: str, source: str,
                          finder: Callable[[ast.Module], list[tuple[str, ast.AST, list[int]]]],
                          marker: str) -> list[tuple[str, int]]:
    """Return `(qualified_name, first_line)` for each scope from `finder(tree)` not fully exempted by `marker`."""
    tree = ast.parse(source, filename=path)
    marked, preamble = python_comments(source, marker)
    found: list[tuple[str, int]] = []
    for name, function, lines in finder(tree):
        starts = [] if isinstance(function, ast.Module) else [function.lineno]
        if all(any(line_exempt(line, marked, preamble) for line in (at, *starts)) for at in lines):
            continue
        found.append((name, lines[0]))
    return found


def program_files(paths: Iterable[str], self_path: str,
                  test_files: Callable[[Iterable[str]], list[str]]) -> list[str]:
    """Sorted non-test `.py` programs under `scripts/` or `tools/`, excluding `self_path`."""
    path_list = list(paths)
    tests = set(test_files(path_list))
    return sorted(
        path for path in path_list
        if path.endswith(".py") and path.startswith(("scripts/", "tools/")) and path not in tests
        and not PurePosixPath(path).name.startswith("test_") and path != self_path)


# Shared Rust scanning helpers ----------------------------------------------


def rust_statement_start(rows: list[str], line: int) -> int:
    """First line of the wrapped Rust statement containing 1-based `line`."""
    while line > 1 and rows[line - 2].rstrip().endswith(("=", "(", "[", ",", ".", "&", "+", "|")):
        line -= 1
    return line


def rust_preamble(rows: list[str], comments: Mapping[int, str], *, include_attributes: bool = True) -> set[int]:
    """Comment-only lines (and optionally attribute lines plus multi-line block comment lines) in Rust code."""
    preamble = {
        number for number, text in enumerate(rows, 1)
        if (not text.strip() and number in comments)
        or (include_attributes and text.strip().startswith(("#[", "#![")))}
    for line, comment in comments.items():
        preamble.update(range(line, line + comment.count("\n") + 1))
    return preamble


def rust_closing_brace(code: str, opening: int) -> int:
    """Offset of the `}` matching the `{` at `opening`, or `len(code)` if unclosed."""
    depth, end = 0, opening
    while end < len(code):
        if code[end] == "{":
            depth += 1
        elif code[end] == "}":
            depth -= 1
            if depth == 0:
                break
        end += 1
    return end


def rust_function_bodies(code: str, *,
                         closer: Callable[[str, int], int] = rust_closing_brace) -> list[tuple[int, int, str]]:
    """Return `(start, end, name)` for every `fn` body in comment- and literal-free Rust code."""
    bodies: list[tuple[int, int, str]] = []
    for function in _RUST_FUNCTION.finditer(code):
        depth, at = 0, function.end()
        while at < len(code):
            character = code[at]
            if character in "([":
                depth += 1
            elif character in ")]":
                depth -= 1
            elif depth == 0 and character == ";":
                break
            elif depth == 0 and character == "{":
                bodies.append((at, closer(code, at), function.group(1)))
                break
            at += 1
    return bodies

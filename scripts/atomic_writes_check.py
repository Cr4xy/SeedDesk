"""Every write another process may wait for is published whole: the checks.

A plain write creates its file before it fills it, and a process waiting for
that file reads nothing or half of it: "Anti-pattern: publishing a file
another process waits for, in place" in docs/agents/reference/TESTING.md. `make tree-check`,
which runs first in every gate, the Flake Gate and the flake hunt, runs the
three checks below over every `.py` and `.rs` file of the working tree
(`scripts/test_jobs.py check`), so a new in-place write fails every gate
whatever its change makes pending. `tests/vm/test_atomic_writes.py` (Python's
writes, in a file and inside literals) and `tests/vm/test_atomic_shell_writes.py`
test them and hold the repository to them as well.

Python's own writes (`python_writes`)
=====================================

`Path.write_text`, `Path.write_bytes`, and `open(...)`/`Path.open(...)`/
`gzip.open(...)` with a mode holding `w` (or a mode that is not a literal) are
refused unless they go through `scripts/atomic_file.py` (`atomic_file.write_*`,
or a stream `with atomic_file.replacing(...) as name` hands to `tarfile.open`
or `wave.open`), or a comment on one of the call's lines says
`# atomic-write: exempt <reason>`. Rust's own writes are Clippy's
(`clippy.toml`, `apps/clippy.toml`).

Shell lines inside literals (`shell_writes`)
============================================

A shell redirection inside a string that becomes a shell script or an `sh -c`
command — a fixture, a stand-in, a provider double, a guest probe — is
refused when it writes a file in place. Flake hunt report #0011
was one: Task Manager's stand-in ran `printf '%s' "$1" > started`, and its
waiter read "" the moment the name existed. The rule, exactly:

* Every string literal of every `.rs` and `.py` file is read as the
  language spells it — Rust's ordinary, byte, C and raw (`r#"…"#`) strings
  with their escapes and `\\`-newline continuations; Python's strings,
  f-strings and implicit concatenations — and scanned as shell text.
* A redirection is `>`, `>>`, `>|` or `&>`, with or without a descriptor
  number, outside shell quotes, comments, arithmetic and here-document
  bodies, preceded by the start of the text, white space, or one of `;&|(`
  — so `Vec<u8>`, `->`, `=>` and HTML are never one — and followed by a
  target word that does not start with `=`.
* It counts only on a command line: the literal is a shell script (its first
  line is a `#!` naming sh, bash or dash), or the redirection's simple
  command — after `!`, `{`, `if`, `then`, `do`, `command`… and `NAME=value`
  assignments — starts with a program: a path (not a PDF name such as
  `/Page`), a `$` or backquote expansion, a named placeholder (`{binary}`,
  never a bare `{}` or `{:?}`), or one of the programs `_PROGRAMS` lists.
  A literal whose `#!` names another interpreter is never shell text. So
  `assert x > 0`, `seeddesk > Rust` and `"{} > {}"` are not command lines;
  a fixture that runs an unlisted program by bare name is, once that name
  joins `_PROGRAMS`.
* It is accepted when its target cannot be read half-written: `&N`, `&-` and
  a process substitution `>(…)`; a device below `/dev/` other than
  `/dev/shm/`; a kernel file below `/proc/` or `/sys/`.
* It is accepted when it writes nothing: a command made of redirections
  alone, or of `:` or `true` (a fence whose only meaning is that it exists).
* It is accepted when it writes a sibling temporary name that a `mv` in the
  same literal renames over the target: the redirection's target, unquoted,
  is the `mv` source, and that source is the `mv` destination followed by a
  `.` suffix (`> "$f.new" && mv -- "$f.new" "$f"`).
* The script a command line hands to another shell as one quoted word —
  `sh -c '…'`, `bash -c "…"` (also behind sudo, setsid, env, timeout…),
  `trap '…'`, `eval '…'` — is read by the same rule, line for line.
* Otherwise it is refused, unless a comment carrying
  `atomic-write: exempt <reason>` (a reason is required) sits on the source
  line holding its `>` — a Rust `//` or Python `#` comment after the
  literal, or a shell `#` comment inside the literal on that line — or
  after the closing quote of the literal that spells it, which exempts
  every redirection that literal (one piece of an implicit concatenation)
  spells. The second form is for a multi-line literal whose lines cannot
  take a comment of either kind: a `\\`-continued Rust string, or text that
  must not change, such as the cloud config whose hash keys the shared VM
  image.

Python programs inside literals (`embedded_python_writes`)
==========================================================

A Python program a string carries — a `python3 -c` source, a stand-in's
script, a guest helper — is held to the refusals of Python's own writes.
One such program was a flake: the terminal pin test's `python3 -c`
child wrote its PID with `Path.write_text`, and the test read "" the moment
the file existed. The rule, exactly:

* A carrier is a string literal of a `.rs` file, read as `shell_writes`
  reads it, and in a `.py` file a string expression: a literal with its
  implicit concatenations, an f-string, or a chain of them joined by `+`,
  every other operand of the chain read as the one name `_`.
* A carrier is a Python program when it parses as one: as it stands with its
  common indentation removed, or else as a template, with `{{` and `}}` read
  as braces and every other `{…}` (a `str.format` or Rust `format!`
  placeholder) as a name. Prose, Rust and shell text do not parse. A `#!`
  naming sh, bash or dash makes it shell text, never a program.
* Programs hand programs on, and each is a carrier: in shell text, the word
  after a `python`/`python3` program's `-c` (with any flags before it, and
  behind any path), every here-document body, and both inside a script
  handed to another shell (`sh -c '…'`), as `shell_writes` reads one; in a
  program, each of its own string literals, a few levels deep.
* Inside a program the refusals of Python's own writes hold, with one
  addition and one omission. A write to a name that a rename after it in the
  same function moves over another (`os.replace(t, p)`, `os.rename(t, p)`,
  `t.replace(p)`, `t.rename(p)`) is published whole: a rename never copies,
  it succeeds whole or fails. A rename before the write, or in another
  function, publishes nothing. An `open()` whose mode is a placeholder is not
  refused, as a placeholder can stand for any mode; any other mode that is
  not a literal still is.
* A write stays in place when `atomic-write: exempt <reason>` (a reason is
  required) is in a `#` comment of the program on a line of the call, in a
  Rust `//` or Python `#` comment after the literal on a source line of the
  call, or after the closing quote of the literal piece the call starts in,
  which exempts every write that piece spells.
* The literals of this check's own test module of Python's writes
  (`EXAMPLES`) are the examples it refuses, so they are never carriers.
"""

from __future__ import annotations

import ast
import bisect
from dataclasses import dataclass, field
import os
from pathlib import Path
import re
import sys
from typing import Callable, Iterable

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import atomic_file  # noqa: E402
import python_source  # noqa: E402
from tree_check_rule import TreeCheckRule, comment_marked  # noqa: E402

MARKER = atomic_file.EXEMPTION
# The helper itself is the one place that opens a file for writing.
HELPER = "scripts/atomic_file.py"
PYTHON_RULE = ("a Python write creates its file before filling it: write it through scripts/atomic_file.py, or "
               f"mark a line that must write in place (a kernel file, a FIFO) `# {MARKER} <reason>`")
SHELL_RULE = ("a shell line creates its file before filling it: write a sibling name and rename it over the target "
              "(`> \"$f.new\" && mv -- \"$f.new\" \"$f\"`), or, where nothing reads the file while it is "
              f"written, mark the line `{MARKER} <reason>`")
EMBEDDED_RULE = ("a Python write creates its file before filling it, in a program a literal carries too: write a "
                 "sibling name and rename it over the target in the same program (`t = p.with_name(p.name + "
                 "'.new'); t.write_text(…); t.replace(p)`), or mark a line that must write in place (a FIFO, a "
                 f"live log) `{MARKER} <reason>`")
# This check's own test module of Python's writes: its literals are the
# examples `python_writes` has to refuse, never programs a process runs.
EXAMPLES = "tests/vm/test_atomic_writes.py"


# Python's own writes ---------------------------------------------------------

PLAIN_WRITES = {"write_text", "write_bytes"}
FILENAME_FIRST_OPEN_MODULES = {"gzip", "bz2", "lzma", "tarfile", "wave"}


def _filename_first_open(function: ast.expr) -> bool:
    return (isinstance(function, ast.Attribute) and function.attr == "open"
            and isinstance(function.value, ast.Name)
            and function.value.id in FILENAME_FIRST_OPEN_MODULES)


def _mode(call: ast.Call, position: int) -> ast.expr | None:
    for keyword in call.keywords:
        if keyword.arg == "mode":
            return keyword.value
    return call.args[position] if len(call.args) > position else None


def _numeric(node: ast.expr) -> bool:
    if isinstance(node, ast.Constant):
        return type(node.value) in (int, float, complex)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.UAdd, ast.USub, ast.Invert)):
        return _numeric(node.operand)
    return (isinstance(node, ast.BinOp) and not isinstance(node.op, ast.MatMult)
            and _numeric(node.left) and _numeric(node.right))


def _open_call(call: ast.Call) -> tuple[ast.expr | None, ast.expr | None] | None:
    """Mode and written path for the supported open signatures."""
    function = call.func
    if isinstance(function, ast.Name) and function.id == "open" or _filename_first_open(function):
        path = next((keyword.value for keyword in call.keywords if keyword.arg in ("file", "filename")),
                    call.args[0] if call.args else None)
        return _mode(call, 1), path
    if not isinstance(function, ast.Attribute) or function.attr != "open":
        return None
    if isinstance(function.value, ast.Name) and function.value.id in {"os", "Image"}:
        return None  # descriptor flags, or PIL's read-only image decoder
    if any(keyword.arg == "timeout" for keyword in call.keywords):
        return None  # URL opener, not Path.open
    if len(call.args) >= 3 and _numeric(call.args[2]):
        return None  # Path.open's encoding cannot be numeric
    return _mode(call, 0), function.value


def _published_calls(tree: ast.AST) -> set[int]:
    """Consumer calls whose atomic stream is live in this exact with block.

    Deferred scopes cannot borrow the exemption, and any rebinding makes the
    block ambiguous even when a particular call happens before that binding.
    """
    deferred = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef,
                ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)

    def direct(node: ast.AST):
        if isinstance(node, deferred):
            return
        yield node
        for child in ast.iter_child_nodes(node):
            yield from direct(child)

    def binds(node: ast.AST, name: str) -> bool:
        return (isinstance(node, ast.Name) and node.id == name
                and isinstance(node.ctx, (ast.Store, ast.Del))
                or isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef,
                                     ast.ExceptHandler, ast.MatchAs, ast.MatchStar)) and node.name == name
                or isinstance(node, ast.arg) and node.arg == name
                or isinstance(node, ast.alias) and (node.asname or node.name.split('.')[0]) == name
                or isinstance(node, ast.MatchMapping) and node.rest == name)

    calls = set()
    for block in python_source.walk(tree):
        if not isinstance(block, (ast.With, ast.AsyncWith)):
            continue
        for index, item in enumerate(block.items):
            call = item.context_expr
            if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute)
                    and call.func.attr == "replacing" and isinstance(call.func.value, ast.Name)
                    and call.func.value.id == "atomic_file" and isinstance(item.optional_vars, ast.Name)):
                continue
            name = item.optional_vars.id
            later = [part for other in block.items[index + 1:] for part in
                     (other.context_expr, other.optional_vars) if part is not None] + block.body
            if any(binds(node, name) for part in later for node in ast.walk(part)):
                continue
            for part in later:
                for node in direct(part):
                    if not isinstance(node, ast.Call) or not _filename_first_open(node.func):
                        continue
                    targets = [keyword.value for keyword in node.keywords if keyword.arg == "fileobj"]
                    # tarfile's first argument names a path even with fileobj;
                    # the other consumers take the stream as their first arg.
                    if node.func.value.id != "tarfile":
                        targets += node.args[:1]
                        argument = "f" if node.func.value.id == "wave" else "filename"
                        targets += [keyword.value for keyword in node.keywords if keyword.arg == argument]
                    if any(isinstance(target, ast.Name) and target.id == name for target in targets):
                        calls.add(id(node))
    return calls


def _placeholder(mode: ast.expr) -> bool:
    """Whether a mode is a template's placeholder: an f-string's field as
    `_python_cooked` spells it (`{mode}`, one set element), or a template's
    (`_____`)."""
    return ((isinstance(mode, ast.Set) and len(mode.elts) == 1)
            or (isinstance(mode, ast.Name) and not mode.id.strip("_")))


def _writes_in_place(call: ast.Call, published: set[int], *, placeholders: bool = False) -> str | None:
    """What plain write `call` is, or None when it is not one; with
    `placeholders`, a mode a template's placeholder spells is not one."""
    if id(call) in published:
        return None
    function = call.func
    if isinstance(function, ast.Attribute) and function.attr in PLAIN_WRITES:
        if isinstance(function.value, ast.Name) and function.value.id == "atomic_file":
            return None
        return f".{function.attr}()"
    opened = _open_call(call)
    if opened is None:
        return None
    mode, _path = opened
    if mode is None or (placeholders and _placeholder(mode)):
        return None
    if not isinstance(mode, ast.Constant):
        return "an open() whose mode is not a literal"
    if isinstance(mode.value, str) and "w" in mode.value:
        return f"open(..., {mode.value!r})"
    return None


def python_writes(path: str, source: str, tree: ast.AST | None = None) -> list[str]:
    """Every plain write one Python file makes, as `path:line: kind`; `tree`
    is the file already parsed, when it is."""
    candidates = _candidate_lines(source)
    if not candidates:
        return []
    tree = tree or python_source.parse(source, filename=os.fspath(path))
    published = _published_calls(tree) if "replacing" in source else set()
    exempt: set[int] | None = None
    found = []
    for node in _covering(tree, candidates):
        if not isinstance(node, ast.Call):
            continue
        kind = _writes_in_place(node, published)
        if kind is None:
            continue
        if exempt is None:
            exempt = _python_exempt_lines(source)
        if exempt.intersection(range(node.lineno, (node.end_lineno or node.lineno) + 1)):
            continue
        found.append((node.lineno, node.col_offset, f"{path}:{node.lineno}: {kind}"))
    return [finding for *_position, finding in sorted(found)]


_PYTHON_WRITE_NAME = re.compile(r"\b(?:write_text|write_bytes|open)\s*\(")


# The same names as a literal's source may spell them, after an escape such
# as the `\n` of `"import os\nopen(…)"`.
_SPELLED_WRITE_NAME = re.compile(r"(?:write_text|write_bytes|open)\s*\(")


def _candidate_lines(source: str, names: re.Pattern[str] = _PYTHON_WRITE_NAME) -> set[int]:
    """The lines naming a call `python_writes` can refuse."""
    lines, line, counted = set(), 1, 0
    for match in names.finditer(source):
        # Counted on from the previous match, never from the top again.
        line += source.count("\n", counted, match.start())
        counted = match.start()
        lines.add(line)
    return lines


def _covering(tree: ast.AST, lines: set[int]) -> Iterable[ast.AST]:
    """Every node whose source spans one of `lines`: the calls `python_writes`
    can refuse name `open`, `write_text` or `write_bytes` on a line inside
    their own span, so no other subtree needs a visit."""
    first, last = min(lines), max(lines)
    stack = [tree]
    while stack:
        node = stack.pop()
        start = getattr(node, "lineno", None)
        if start is not None:
            end = getattr(node, "end_lineno", None) or start
            if end < first or start > last or not any(start <= line <= end for line in lines):
                continue
        yield node
        stack.extend(ast.iter_child_nodes(node))


def _python_exempt_lines(source: str) -> set[int]:
    """The lines whose comment starts with the exemption and gives a reason."""
    lines = set()
    for line, comment in read_python(source).comments.items():
        text = comment.lstrip("#").strip()
        if text.startswith(MARKER) and text[len(MARKER):].strip():
            lines.add(line)
    return lines


# Shell lines inside literals ------------------------------------------------

@dataclass
class Literal:
    """One string literal's text as the program sees it, each character
    with the source line it was spelled on and the line its piece of source
    ends on (its closing quote)."""

    text: str
    lines: list[int]
    ends: list[int] = field(default_factory=list)


def _marked(comment: str) -> bool:
    """Whether a comment's text carries the exemption with a reason."""
    return comment_marked(comment, MARKER, None)


# Rust ----------------------------------------------------------------------

_RUST_SIMPLE_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", "'": "'", '"': '"'}


_RUST_START = re.compile(r"""//|/\*|['"]""")


def _identifier_character(source: str, index: int) -> bool:
    return index >= 0 and (source[index].isalnum() or source[index] == "_")


def _raw_hashes(source: str, quote: int) -> int | None:
    """The `#` count of the raw string (`r"`, `br#"`, `cr##"`…) whose opening
    quote is at `quote`, or None when that quote opens no raw string."""
    k = quote - 1
    while k >= 0 and source[k] == "#":
        k -= 1
    if k < 0 or source[k] != "r":
        return None
    before = k - 1
    if before >= 0 and source[before] in "bc":
        before -= 1
    return None if _identifier_character(source, before) else quote - 1 - k


def rust_literals(source: str) -> tuple[list[Literal], set[int]]:
    """Every string literal of a Rust file, and the lines whose `//` or
    `/* */` comment carries the exemption."""
    literals: list[Literal] = []
    exempt: set[int] = set()
    i, line, n = 0, 1, len(source)
    while True:
        found = _RUST_START.search(source, i)
        if found is None:
            return literals, exempt
        line += source.count("\n", i, found.start())
        i, token = found.start(), found.group()
        if token == "//":
            end = source.find("\n", i)
            end = n if end < 0 else end
            if _marked(source[i:end]):
                exempt.add(line)
            i = end
        elif token == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if source.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif source.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            if _marked(source[i:j]):
                exempt.add(line)
            line += source.count("\n", i, j)
            i = j
        elif token == "'":
            # A character literal, or a lifetime or loop label.
            if source.startswith("\\", i + 1):
                end = source.find("'", i + 3)
                i = n if end < 0 else end + 1
            elif i + 2 < n and source[i + 2] == "'":
                i += 3
            else:
                i += 1
        elif token == '"' and _raw_hashes(source, i) is None:
            # An ordinary, byte or C string: its prefix changes nothing here.
            i, line = _rust_string(source, i + 1, line, literals)
        elif token == '"':
            hashes = _raw_hashes(source, i)
            start = i + 1
            end = source.find('"' + "#" * hashes, start)
            end = n if end < 0 else end
            text = source[start:end]
            lines: list[int] = []
            for row, part in enumerate(text.split("\n")):
                lines.extend([line + row] * (len(part) + 1))
            line += text.count("\n")
            literals.append(Literal(text, lines[:len(text)], [line] * len(text)))
            i = end + 1 + hashes


_RUST_BODY = re.compile(r'(?:[^"\\]|\\.)*', re.DOTALL)


def _rust_string(source: str, i: int, line: int, literals: list[Literal]) -> tuple[int, int]:
    """Read the escaped string whose body starts at `i`, cooking it only when
    its text can hold a `>` or name a Python write; returns the index after
    it and the line there."""
    body = _RUST_BODY.match(source, i).group()
    folded = body.lower()
    if ">" in body or "\\x3e" in folded or "{3e}" in folded or _SPELLED_WRITE_NAME.search(body):
        literal, end, line = _rust_cooked(source, i, line)
        literals.append(literal)
        return end, line
    return i + len(body) + 1, line + body.count("\n")


def _rust_cooked(source: str, i: int, line: int) -> tuple[Literal, int, int]:
    """An escaped Rust string whose body starts at `i`; returns it, the index
    after its closing quote, and the line there."""
    text: list[str] = []
    lines: list[int] = []
    n = len(source)
    while i < n and source[i] != '"':
        c = source[i]
        if c == "\\" and i + 1 < n:
            e = source[i + 1]
            if e == "\n":
                # A continuation drops the newline and the next line's indent.
                i += 2
                line += 1
                while i < n and source[i] in " \t\r\n":
                    line += source[i] == "\n"
                    i += 1
                continue
            if e in _RUST_SIMPLE_ESCAPES:
                text.append(_RUST_SIMPLE_ESCAPES[e])
                i += 2
            elif e == "x":
                text.append(chr(int(source[i + 2:i + 4], 16)))
                i += 4
            elif e == "u":
                end = source.index("}", i)
                text.append(chr(int(source[i + 3:end], 16)))
                i = end + 1
            else:
                text.append(e)
                i += 2
            lines.append(line)
            continue
        text.append(c)
        lines.append(line)
        line += c == "\n"
        i += 1
    return Literal("".join(text), lines, [line] * len(lines)), i + 1, line


# Python --------------------------------------------------------------------

_PREFIX = re.compile(r"[A-Za-z]*")
_PYTHON_SIMPLE_ESCAPES = {**_RUST_SIMPLE_ESCAPES, "a": "\a", "b": "\b", "f": "\f", "v": "\v"}


_PYTHON_START = re.compile("#|'{3}|\"{3}|'|\"")
_PYTHON_PREFIXES = {"", "r", "b", "u", "f", "rb", "br", "fr", "rf"}


def _python_prefix(source: str, quote: int) -> str:
    """The letters that prefix the string whose quote is at `quote`."""
    k = quote
    while k > 0 and quote - k < 2 and source[k - 1] in "rRbBuUfF":
        k -= 1
    while k < quote and (_identifier_character(source, k - 1) or source[k:quote].lower() not in _PYTHON_PREFIXES):
        k += 1
    return source[k:quote]


@dataclass
class PythonSource:
    """What the checks read of one Python file without tokenizing all of it:
    its string literals (implicit concatenations joined, cooked only where a
    `>` could make one shell text) and its comments by line."""

    literals: list[Literal]
    comments: dict[int, str]


def _line_finder(source: str) -> Callable[[int], int]:
    """The line of `source` an index lies on."""
    newlines = [match.start() for match in re.finditer("\n", source)]
    return lambda index: bisect.bisect_left(newlines, index) + 1


def _cooked_pieces(source: str, pieces: Iterable[tuple[int, int]], line_of: Callable[[int], int]) -> Literal:
    """The string pieces `source[a:b]` of one implicit concatenation, cooked
    and joined, each character with its line and its piece's closing line."""
    literal = Literal("", [], [])
    for a, b in pieces:
        piece = _python_cooked(source[a:b], line_of(a))
        literal.text += piece.text
        literal.lines.extend(piece.lines)
        literal.ends.extend([line_of(b - 1)] * len(piece.text))
    return literal


def read_python(source: str) -> PythonSource:
    line_of = _line_finder(source)
    pieces: list[tuple[int, int, bool]] = []  # start, end, joined to the piece before
    comments: dict[int, str] = {}
    i, n = 0, len(source)
    previous_end = -1
    while True:
        found = _PYTHON_START.search(source, i)
        if found is None:
            break
        token, start = found.group(), found.start()
        if token == "#":
            end = source.find("\n", start)
            end = n if end < 0 else end
            comments[line_of(start)] = source[start:end]
            i = end
            continue
        prefix = _python_prefix(source, start)
        start -= len(prefix)
        end = _python_string_end(source, found.end(), token, "f" in prefix.lower())
        gap = source[previous_end:start] if previous_end >= 0 else None
        joined = gap is not None and _PYTHON_GAP.fullmatch(gap) is not None
        pieces.append((start, end, joined))
        previous_end = end
        i = end
    literals: list[Literal] = []
    run: list[tuple[int, int]] = []
    for start, end, joined in [*pieces, (n, n, False)]:
        if run and not joined:
            if any(">" in source[a:b] for a, b in run):
                literals.append(_cooked_pieces(source, run, line_of))
            run = []
        run.append((start, end))
    return PythonSource(literals, comments)


# Two literals with only blanks, newlines, comments and continuations
# between them are read as one implicit concatenation. Outside brackets that
# is two statements, which no file here juxtaposes; not tracking brackets is
# what keeps this reader fast.
_PYTHON_GAP = re.compile(r"(?:\s|\\\r?\n|#[^\n]*)*")


_PYTHON_BODY = {
    "'": re.compile(r"(?:[^'\\\n]|\\.)*'?", re.DOTALL),
    '"': re.compile(r'(?:[^"\\\n]|\\.)*"?', re.DOTALL),
    "'''": re.compile(r"(?:[^'\\]|\\.|'(?!''))*(?:'''|$)", re.DOTALL),
    '"""': re.compile(r'(?:[^"\\]|\\.|"(?!""))*(?:"""|$)', re.DOTALL),
}


def _python_string_end(source: str, i: int, quote: str, formatted: bool) -> int:
    """The index after the closing quote of a string whose body starts at `i`."""
    if not formatted:
        return _PYTHON_BODY[quote].match(source, i).end()
    n = len(source)
    while i < n:
        c = source[i]
        if c == "\\":
            i += 2
        elif source.startswith(quote, i):
            return i + len(quote)
        elif c == "\n" and len(quote) == 1:
            return i  # unterminated; the tokenizer would refuse it
        elif formatted and c == "{":
            if source.startswith("{{", i):
                i += 2
                continue
            # A replacement field: skip it, with any string nested in it.
            depth, i = 1, i + 1
            while i < n and depth:
                nested = _PYTHON_START.match(source, i)
                if nested and nested.group() != "#":
                    nested_prefix = _python_prefix(source, i)
                    i = _python_string_end(source, nested.end(), nested.group(), "f" in nested_prefix.lower())
                    continue
                depth += {"{": 1, "}": -1}.get(source[i], 0)
                i += 1
        else:
            i += 1
    return n


def python_literals(source: str) -> tuple[list[Literal], set[int]]:
    """Every string literal of a Python file that could hold shell text, and
    the lines whose comment carries the exemption."""
    read = read_python(source)
    return read.literals, {line for line, comment in read.comments.items() if _marked(comment)}


def _python_cooked(raw: str, line: int) -> Literal:
    prefix = _PREFIX.match(raw).group().lower()
    quote = raw[len(prefix):len(prefix) + 3]
    quote = quote if quote in ('"""', "'''") else raw[len(prefix)]
    body = raw[len(prefix) + len(quote):len(raw) - len(quote)]
    rawness, formatted = "r" in prefix, "f" in prefix
    text: list[str] = []
    lines: list[int] = []
    i, n = 0, len(body)
    while i < n:
        c = body[i]
        if formatted and c in "{}":
            if body.startswith(c * 2, i):
                text.append(c)
                lines.append(line)
                i += 2
                continue
            if c == "{":
                # A replacement field stands for one word of the shell text.
                depth, j = 1, i + 1
                while j < n and depth:
                    depth += {"{": 1, "}": -1}.get(body[j], 0)
                    j += 1
                # Spelled as one shell word whatever the expression holds.
                field_text = "{" + re.sub(r"[^\w.]", "_", "".join(body[i + 1:j - 1].split())) + "}"
                text.extend(field_text)
                lines.extend([line] * len(field_text))
                line += body.count("\n", i, j)
                i = j
                continue
        if c == "\\" and not rawness and i + 1 < n:
            e = body[i + 1]
            if e == "\n":
                line += 1
                i += 2
                continue
            if e in _PYTHON_SIMPLE_ESCAPES:
                text.append(_PYTHON_SIMPLE_ESCAPES[e])
                i += 2
            elif e == "x":
                text.append(chr(int(body[i + 2:i + 4], 16)))
                i += 4
            else:
                text.append("\\" + e)
                lines.append(line)
                i += 2
                continue
            lines.append(line)
            continue
        text.append(c)
        lines.append(line)
        line += c == "\n"
        i += 1
    return Literal("".join(text), lines)


# Shell ---------------------------------------------------------------------

_SEPARATORS = {";", "&", "|", "(", ")", "\n"}
_BOUNDARY = " \t\r\n;&|("


@dataclass
class Redirection:
    line: int
    end: int
    operator: str
    target: str
    words: list[str] = field(default_factory=list)


@dataclass
class _Command:
    words: list[str] = field(default_factory=list)
    redirections: list[Redirection] = field(default_factory=list)
    spelled: list[tuple[int, str]] = field(default_factory=list)  # each word's start and source
    heredocs: list[tuple[int, int]] = field(default_factory=list)  # each here-document body's span


class _Shell:
    """A deliberately small reader of shell text: quotes, comments,
    substitutions, here-documents, words, separators and redirections."""

    def __init__(self, literal: Literal):
        self.text = literal.text
        self.lines = literal.lines
        self.ends = literal.ends
        self.commands: list[_Command] = []
        self.exempt: set[int] = set()

    def line_at(self, i: int) -> int:
        return self.lines[min(i, len(self.lines) - 1)] if self.lines else 0

    def end_at(self, i: int) -> int:
        return self.ends[min(i, len(self.ends) - 1)] if self.ends else 0

    def read(self, i: int = 0, closing: str | None = None) -> int:
        text, n = self.text, len(self.text)
        command = _Command()
        self.commands.append(command)
        heredocs: list[tuple[str, bool, _Command]] = []
        while i < n:
            c = text[i]
            if closing and c == closing:
                return i + 1
            if c == "\n" and heredocs:
                i = self._skip_heredocs(i + 1, heredocs)
                heredocs = []
                command = _Command()
                self.commands.append(command)
                continue
            if c in " \t\r":
                i += 1
                continue
            if c == "#":
                end = text.find("\n", i)
                end = n if end < 0 else end
                if _marked(text[i:end]):
                    self.exempt.add(self.line_at(i))
                i = end
                continue
            if c in _SEPARATORS:
                if c == "(" and text.startswith("((", i):
                    i = self._skip_arithmetic(i + 2)
                    continue
                if c == "(":
                    i = self.read(i + 1, ")")
                elif c == "&" and text.startswith("&>", i) and (i == 0 or text[i - 1] in _BOUNDARY):
                    i = self._redirection(command, i, i + 2, "&>")
                    continue
                else:
                    i += 1
                command = _Command()
                self.commands.append(command)
                continue
            if c == "<":
                if text.startswith("<<", i) and not text.startswith("<<<", i):
                    j = i + 2 + text.startswith("-", i + 2)
                    while j < n and text[j] in " \t":
                        j += 1
                    word, j = self._word(j)
                    heredocs.append((_unquoted(word), text.startswith("<<-", i), command))
                    i = j
                    continue
                i += 1 + text.startswith("<<<", i) * 2
                continue
            if c == ">":
                if i and text[i - 1] not in _BOUNDARY:
                    # Glued to a word: `Vec<u8>`, `->`, `<b>`, never a redirection here.
                    i += 1
                    continue
                i = self._redirection(command, i, i + 1, ">")
                continue
            start = i
            word, i = self._word(i)
            if re.fullmatch(r"[0-9]+", word) and i < n and text[i] == ">":
                i = self._redirection(command, start, i + 1, word + ">")
                continue
            if word:
                command.words.append(_unquoted(word))
                command.spelled.append((start, word))
            elif i == start:
                i += 1
        return i

    def _redirection(self, command: _Command, at: int, i: int, operator: str) -> int:
        text, n = self.text, len(self.text)
        if i < n and text[i] in ">|":
            operator += text[i]
            i += 1
        if i < n and text[i] == "&" and operator.endswith(">"):
            j = i + 1
            while j < n and text[j] in " \t":
                j += 1
            target, j = self._word(j)
            if re.fullmatch(r"[0-9]+|-", target):
                return j
            operator += "&"
            i += 1
        elif i < n and text[i] == "(":
            return self.read(i + 1, ")")
        while i < n and text[i] in " \t":
            i += 1
        target, i = self._word(i)
        if target and not target.startswith("="):
            command.redirections.append(Redirection(self.line_at(at), self.end_at(at), operator, _unquoted(target)))
        return i

    def _word(self, i: int) -> tuple[str, int]:
        """A shell word starting at `i`, quotes and substitutions kept."""
        text, n = self.text, len(self.text)
        start = i
        while i < n:
            c = text[i]
            if c in " \t\r\n;&|()<>":
                break
            if c == "\\":
                i += 2
            elif c == "'":
                end = text.find("'", i + 1)
                i = n if end < 0 else end + 1
            elif c == '"':
                i = self._double_quoted(i + 1)
            elif c == "$" and text.startswith("$((", i):
                i = self._skip_arithmetic(i + 3)
            elif c == "$" and text.startswith("$(", i):
                i = self.read(i + 2, ")")
            elif c == "$" and text.startswith("${", i):
                end = text.find("}", i)
                i = n if end < 0 else end + 1
            elif c == "`":
                end = text.find("`", i + 1)
                i = n if end < 0 else end + 1
            else:
                i += 1
        return text[start:i], i

    def _double_quoted(self, i: int) -> int:
        text, n = self.text, len(self.text)
        while i < n:
            c = text[i]
            if c == "\\":
                i += 2
            elif c == '"':
                return i + 1
            elif text.startswith("$((", i):
                i = self._skip_arithmetic(i + 3)
            elif text.startswith("$(", i):
                i = self.read(i + 2, ")")
            else:
                i += 1
        return i

    def _skip_arithmetic(self, i: int) -> int:
        depth, n = 0, len(self.text)
        while i < n:
            if self.text.startswith("))", i) and depth == 0:
                return i + 2
            depth += {"(": 1, ")": -1}.get(self.text[i], 0)
            i += 1
        return i

    def _skip_heredocs(self, i: int, heredocs: list[tuple[str, bool, _Command]]) -> int:
        """Skip the bodies of `heredocs`, each recorded on the command that reads it."""
        text, n = self.text, len(self.text)
        for delimiter, strip_tabs, command in heredocs:
            start = i
            while i < n:
                end = text.find("\n", i)
                end = n if end < 0 else end
                body = text[i:end]
                row, i = i, end + 1
                if (body.lstrip("\t") if strip_tabs else body) == delimiter:
                    break
            else:
                row = min(i, n)
            command.heredocs.append((start, row))
        return i


def _unquoted(word: str) -> str:
    word = re.sub(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}", r"$\1", word)
    return re.sub(r"\\(.)|[\"']", lambda match: match.group(1) or "", word)


def _harmless(target: str) -> bool:
    """A target nothing can read half-written: a device or a kernel file."""
    return (target.startswith(("/proc/", "/sys/"))
            or (target.startswith("/dev/") and not target.startswith("/dev/shm/")))


def _renamed(target: str, moves: list[tuple[str, str]]) -> bool:
    return any(source == target and source.startswith(destination + ".") and len(source) > len(destination) + 1
               for source, destination in moves)


def _moves(commands: list[_Command]) -> list[tuple[str, str]]:
    moves = []
    for command in commands:
        words = command.words
        while words and words[0] in _PREFIX_WORDS:
            words = words[1:]
        if len(words) >= 3 and words[0] == "mv":
            operands = [word for word in words[1:] if not word.startswith("-")]
            if len(operands) == 2:
                moves.append((operands[0], operands[1]))
    return moves


# The programs a command line names by bare word. A line starting with any
# other bare word is prose or another language (`assert x > 0`, `a -> b`),
# unless its literal is a script (`#!` first).
_PROGRAMS = frozenset("""
    awk base64 basename bash busctl cargo cat command cp curl cut date dbus-send dd
    dirname echo env eval exec expr false find flock gdbus git grep gzip head id
    install jq journalctl kill ln loginctl ls make mkdir mktemp nohup od perl printf
    ps pwd python python3 readlink realpath rm runuser sed seq setsid sh sha256sum
    sleep sort stat stdbuf su sudo systemctl tail tar taskset tee test timeout
    touch tr true udevadm uname uniq wc xargs xxd yes zcat
""".split())
_PREFIX_WORDS = {"!", "{", "then", "do", "else", "elif", "if", "while", "until", "time", "command"}
_ASSIGNMENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*=")
_SHELL_INTERPRETER = re.compile(r"#! ?(/usr)?/bin/(env +)?(ba|da)?sh\b")


def _names_a_program(words: list[str]) -> bool:
    words = list(words)
    while words and (words[0] in _PREFIX_WORDS or _ASSIGNMENT.match(words[0])):
        words.pop(0)
    if not words:
        return True
    first = words[0].removeprefix("@")  # a make recipe's silent line
    if "/" in first:
        # A path names a program; `/Page` and `/Resources` are PDF names.
        return not re.match(r"/[A-Z]", first)
    # A named placeholder (`{program}`) or an expansion may name a program;
    # `{} > {}` and `{:?} > {:?}` are formatted values.
    return first in _PROGRAMS or first.startswith(("$", "`")) or bool(re.match(r"\{[A-Za-z_]", first))


_SHELLS = {"sh", "bash", "dash"}


def _nested_scripts(shell: _Shell, command: _Command) -> list[Literal]:
    """The quoted shell text `command` hands to another shell to run later:
    `sh -c '…'` (and bash, dash, under sudo, setsid, timeout…), `trap '…'`
    and `eval '…'`."""
    words = command.words
    starts = [index for index, word in enumerate(words) if word not in _PREFIX_WORDS
              and not _ASSIGNMENT.match(word)]
    first = starts[0] if starts else len(words)
    arguments = []
    if first < len(words) and words[first] in {"trap", "eval"} and first + 1 < len(words):
        arguments.append(first + 1)
    for index, word in enumerate(words[:-1]):
        if word.rsplit("/", 1)[-1] in _SHELLS:
            following = words[index + 1:]
            for offset, flag in enumerate(following[:-1]):
                if re.fullmatch(r"-[a-z]*c[a-z]*", flag):
                    arguments.append(index + 1 + offset + 1)
                    break
    nested = []
    for index in arguments:
        start, spelled = command.spelled[index]
        literal = _quoted_text(shell, start, spelled)
        if literal is not None:
            nested.append(literal)
    return nested


def _quoted_text(shell: _Shell, start: int, spelled: str) -> Literal | None:
    """A word that is one quoted string, as the shell that runs it reads it."""
    if len(spelled) < 2 or spelled[0] not in "'\"" or spelled[-1] != spelled[0]:
        return None
    text, lines, ends = [], [], []
    i, end = start + 1, start + len(spelled) - 1
    while i < end:
        c = shell.text[i]
        if spelled[0] == '"' and c == "\\" and i + 1 < end and shell.text[i + 1] in '"\\$`':
            i += 1
            c = shell.text[i]
        text.append(c)
        lines.append(shell.line_at(i))
        ends.append(shell.end_at(i))
        i += 1
    return Literal("".join(text), lines, ends)


def in_place_redirections(literal: Literal, exempt: set[int]) -> list[Redirection]:
    """The redirections in `literal` that write a file in place."""
    if ">" not in literal.text:
        return []
    script = literal.text.startswith("#!")
    if script and not _SHELL_INTERPRETER.match(literal.text):
        return []  # a Python or other script, not shell text
    shell = _Shell(literal)
    shell.read()
    moves = _moves(shell.commands)
    found = []
    for command in shell.commands:
        for nested in _nested_scripts(shell, command):
            found.extend(in_place_redirections(nested, exempt | shell.exempt))
        if not (script or _names_a_program(command.words)):
            continue
        writes = [word for word in command.words if word not in _PREFIX_WORDS | {":", "true"}]
        for redirection in command.redirections:
            if not writes or _harmless(redirection.target) or _renamed(redirection.target, moves):
                continue
            if {redirection.line, redirection.end} & exempt or redirection.line in shell.exempt:
                continue
            redirection.words = command.words
            found.append(redirection)
    return found


def shell_writes(path: str, source: str, read: tuple[list[Literal], set[int]] | None = None) -> list[str]:
    """Every in-place shell write one Rust or Python file's literals spell,
    as `path:line: operator target (in `command`)`; `read` is a Rust file's
    literals already read, when they are."""
    if ">" not in source:
        return []
    reader = rust_literals if os.fspath(path).endswith(".rs") else python_literals
    literals, exempt = read or reader(source)
    found = []
    for literal in literals:
        for redirection in in_place_redirections(literal, exempt):
            command = " ".join(redirection.words).replace("\n", "\\n")
            found.append(f"{path}:{redirection.line}: {redirection.operator} {redirection.target} "
                         f"(in `{command}`)")
    return found


# Python programs inside literals --------------------------------------------

@dataclass
class _Program:
    """A carrier parsed as Python: its tree, the text that was parsed (the
    carrier's, less its common indentation `margin`, a template's braces
    spelled in as many characters), and where each of its lines starts in
    the carrier's text."""

    tree: ast.Module
    text: str
    margin: int
    starts: list[int]

    def __post_init__(self) -> None:
        self.rows = self.text.split("\n")

    def index(self, line: int, column: int) -> int:
        """The carrier's character at a node's `line` and UTF-8 `column`."""
        row = self.rows[line - 1]
        prefix = row[:column] if row.isascii() else row.encode()[:column].decode("utf-8", "ignore")
        return self.starts[line - 1] + (self.margin if row else 0) + len(prefix)


_TEMPLATE = re.compile(r"\{\{|\}\}|\{[^{}\n]*\}")


def _template_spelling(match: re.Match[str]) -> str:
    """A template's escaped brace as the brace, a placeholder as a name."""
    token = match.group()
    return "{ " if token == "{{" else " }" if token == "}}" else "_" * len(token)


def python_program(carrier: Literal) -> _Program | None:
    """`carrier` parsed as a Python program, or None when it is not one."""
    text = carrier.text
    if _SHELL_INTERPRETER.match(text):
        return None
    rows = text.split("\n")
    indents = [row[:len(row) - len(row.lstrip(" \t"))] for row in rows if row.strip()]
    margin = len(os.path.commonprefix(indents)) if indents else 0
    dedented = "\n".join(row[margin:] if row.strip() else "" for row in rows)
    starts = [0]
    for row in rows[:-1]:
        starts.append(starts[-1] + len(row) + 1)
    for candidate in (dedented, _TEMPLATE.sub(_template_spelling, dedented) if "{" in dedented else None):
        if candidate is None:
            continue
        try:
            tree = ast.parse(candidate)
        except (SyntaxError, ValueError):
            continue
        return _Program(tree, candidate, margin, starts)
    return None


def _named(node: ast.expr) -> str:
    """The name an expression writes or renames, `Path(…)` taken off."""
    while (isinstance(node, ast.Call) and len(node.args) == 1 and not node.keywords
           and ((isinstance(node.func, ast.Name) and node.func.id == "Path")
                or (isinstance(node.func, ast.Attribute) and node.func.attr == "Path"))):
        node = node.args[0]
    return ast.dump(node)


_SCOPES = (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef)


def _scopes(tree: ast.AST) -> dict[int, int]:
    """Each node's innermost enclosing function, class or module, by `id`."""
    scopes = {}
    stack: list[tuple[ast.AST, int]] = [(tree, id(tree))]
    while stack:
        node, scope = stack.pop()
        scopes[id(node)] = scope
        inner = id(node) if isinstance(node, _SCOPES) else scope
        stack.extend((child, inner) for child in ast.iter_child_nodes(node))
    return scopes


def _renamed_names(tree: ast.AST, scopes: dict[int, int]) -> dict[tuple[int, str], list[tuple[int, int]]]:
    """The names a program renames over another, by the scope that does, each
    with where: `os.replace(t, p)`, `os.rename(t, p)`, `t.replace(p)` and
    `t.rename(p)`. `str.replace` takes two operands and is none of them."""
    names: dict[tuple[int, str], list[tuple[int, int]]] = {}
    for node in python_source.walk(tree):
        if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr in ("replace", "rename")):
            continue
        receiver = node.func.value
        if isinstance(receiver, ast.Name) and receiver.id == "os":
            if len(node.args) < 2:
                continue
            source = node.args[0]
        elif len(node.args) == 1 and not node.keywords:
            source = receiver
        else:
            continue
        names.setdefault((scopes[id(node)], _named(source)), []).append((node.lineno, node.col_offset))
    return names


def _written(call: ast.Call) -> str | None:
    """The name a write `_writes_in_place` refuses writes: the path whose
    `write_text`, `write_bytes` or `open(mode)` it is, or `open`'s file."""
    function = call.func
    if isinstance(function, ast.Attribute) and function.attr in PLAIN_WRITES:
        return _named(function.value)
    opened = _open_call(call)
    target = opened[1] if opened is not None else None
    return None if target is None else _named(target)


def _program_writes(program: _Program, carrier: Literal, exempt: Callable[[], set[int]]) -> list[tuple[int, int, str]]:
    """The writes a program makes in place, as (character, source line, kind);
    `exempt` gives the source lines a host comment exempts."""
    tree = program.tree
    published = _published_calls(tree) if "replacing" in program.text else set()
    renamed: dict[tuple[int, str], list[tuple[int, int]]] | None = None
    scopes: dict[int, int] = {}
    inside: set[int] | None = None
    found = []
    for node in python_source.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        kind = _writes_in_place(node, published, placeholders=True)
        if kind is None:
            continue
        if renamed is None:
            scopes = _scopes(tree)
            renamed = _renamed_names(tree, scopes)
        # Published only by a rename after it in the same function: one
        # before moves the old file away and leaves the write in place, and
        # one elsewhere may never run after it.
        key = (scopes[id(node)], _written(node))
        if any(at > (node.lineno, node.col_offset) for at in renamed.get(key, ())):
            continue
        if inside is None:
            inside = _python_exempt_lines(program.text)
        last = node.end_lineno or node.lineno
        if inside.intersection(range(node.lineno, last + 1)):
            continue
        limit = len(carrier.lines) - 1
        start = min(program.index(node.lineno, node.col_offset), limit)
        end = min(program.index(last, node.end_col_offset or node.col_offset), limit + 1)
        # Where the write is named: the line a reader looks for, whatever
        # placeholder or receiver the call starts with.
        function = node.func
        named = min(program.index(function.end_lineno, function.end_col_offset) - len(function.attr)
                    if isinstance(function, ast.Attribute) else program.index(function.lineno, function.col_offset),
                    limit)
        lines = set(carrier.lines[start:max(end, start + 1)])
        if carrier.ends:
            lines.add(carrier.ends[min(named, len(carrier.ends) - 1)])
        if lines & exempt():
            continue
        found.append((named, carrier.lines[named], kind))
    return found


_PYTHON_PROGRAMS = re.compile(r"python[0-9.]*")
_PYTHON_COMMAND = re.compile(r"-[A-Za-z]*c")


def _shell_programs(carrier: Literal) -> list[Literal]:
    """The Python programs shell text hands on: the word after a python
    program's `-c`, every here-document body, and both inside a script it
    hands to another shell."""
    shell = _Shell(carrier)
    shell.read()
    programs = []
    for command in shell.commands:
        programs.extend(Literal(shell.text[a:b], shell.lines[a:b], shell.ends[a:b]) for a, b in command.heredocs)
        for nested in _nested_scripts(shell, command):
            programs.extend(_shell_programs(nested))
        words = command.words
        for index, word in enumerate(words):
            if not _PYTHON_PROGRAMS.fullmatch(word.rsplit("/", 1)[-1]):
                continue
            flag = index + 1
            while flag < len(words) - 1 and words[flag].startswith("-") and not _PYTHON_COMMAND.fullmatch(words[flag]):
                flag += 1 + (words[flag] in ("-W", "-X"))
            if flag < len(words) - 1 and _PYTHON_COMMAND.fullmatch(words[flag]):
                program = _quoted_text(shell, *command.spelled[flag + 1])
                if program is not None:
                    programs.append(program)
            break
    return programs


def _carrier_writes(carrier: Literal, exempt: Callable[[], set[int]], depth: int = 0) -> list[tuple[int, int, str]]:
    """The writes the Python programs one carrier holds make in place: its
    own, and those of every program it hands on, a few levels deep."""
    if not _PYTHON_WRITE_NAME.search(carrier.text) or depth > _NESTING:
        return []
    program = python_program(carrier)
    if program is not None:
        return _program_writes(program, carrier, exempt) + [
            write for inner in _inner_literals(program, carrier) for write in _carrier_writes(inner, exempt, depth + 1)]
    if "python" not in carrier.text:
        return []
    return [write for nested in _shell_programs(carrier) for write in _carrier_writes(nested, exempt, depth + 1)]


# How deep programs hand programs on: a file's literal, the `sh -c` script it
# holds, the `python3 -c` source that hands on another.
_NESTING = 4


def _inner_literals(program: _Program, carrier: Literal) -> list[Literal]:
    """The string literals inside a program that name a write, each line of
    one placed on the source line its row starts on."""
    inner = []
    for node in ast.walk(program.tree):
        if not (isinstance(node, ast.Constant) and isinstance(node.value, str)
                and _PYTHON_WRITE_NAME.search(node.value)):
            continue
        literal = Literal("", [], [])
        last = node.end_lineno or node.lineno
        for row, text in enumerate(node.value.split("\n")):
            line = min(node.lineno + row, last)
            at = min(program.index(line, node.col_offset if line == node.lineno else 0), len(carrier.lines) - 1)
            piece = text + "\n"
            literal.text += piece
            literal.lines.extend([carrier.lines[at]] * len(piece))
            literal.ends.extend([carrier.ends[at] if carrier.ends else carrier.lines[at]] * len(piece))
        literal.text = literal.text[:-1]
        del literal.lines[-1], literal.ends[-1]
        inner.append(literal)
    return inner


def _string(node: ast.AST) -> bool:
    return isinstance(node, ast.JoinedStr) or (isinstance(node, ast.Constant) and isinstance(node.value, (str, bytes)))


def _operands(node: ast.AST) -> list[ast.AST]:
    """The operands of a `+` chain in order, or the node itself."""
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return _operands(node.left) + _operands(node.right)
    return [node]


def _python_carriers(source: str, tree: ast.AST, lines: set[int]) -> list[Literal]:
    """Every string expression of a Python file spanning one of `lines`: a
    literal and its implicit concatenations, an f-string, or a `+` chain of
    them, every other operand of the chain read as the name `_`."""
    line_of = _line_finder(source)
    starts = [0] + [match.end() for match in re.finditer("\n", source)]

    def index(line: int, column: int) -> int:
        begin = starts[line - 1]
        row = source[begin:starts[line] if line < len(starts) else len(source)]
        return begin + (column if row.isascii() else len(row.encode()[:column].decode("utf-8", "ignore")))

    first, last = min(lines), max(lines)
    carriers = []
    stack = [tree]
    while stack:
        node = stack.pop()
        start = getattr(node, "lineno", None)
        if start is not None:
            end = getattr(node, "end_lineno", None) or start
            if end < first or start > last or not any(start <= line <= end for line in lines):
                continue
        operands = _operands(node)
        if not any(_string(operand) for operand in operands):
            stack.extend(ast.iter_child_nodes(node))
            continue
        carrier = Literal("", [], [])
        for operand in operands:
            if _string(operand):
                a, b = index(operand.lineno, operand.col_offset), index(operand.end_lineno, operand.end_col_offset)
                piece = _cooked_pieces(source, _python_pieces(source, a, b), line_of)
            else:
                piece = Literal("_", [operand.lineno], [operand.end_lineno])
                stack.append(operand)
            carrier.text += piece.text
            carrier.lines.extend(piece.lines)
            carrier.ends.extend(piece.ends)
        carriers.append(carrier)
    return carriers


def _python_pieces(source: str, start: int, end: int) -> list[tuple[int, int]]:
    """The string pieces of the implicit concatenation `source[start:end]`."""
    pieces = []
    i = start
    while True:
        found = _PYTHON_START.search(source, i, end)
        if found is None:
            return pieces
        token, at = found.group(), found.start()
        if token == "#":
            close = source.find("\n", at, end)
            i = end if close < 0 else close
            continue
        prefix = _python_prefix(source, at)
        i = _python_string_end(source, found.end(), token, "f" in prefix.lower())
        pieces.append((at - len(prefix), i))


def embedded_python_writes(path: str | os.PathLike[str], source: str, tree: ast.AST | None = None,
                           read: tuple[list[Literal], set[int]] | None = None) -> list[str]:
    """Every in-place write a Python program one Rust or Python file's
    literals carry makes, as `path:line: kind (in a Python program)`;
    `tree` is a Python file already parsed and `read` a Rust file's literals
    already read, when they are."""
    path = os.fspath(path)
    lines = _candidate_lines(source, _SPELLED_WRITE_NAME) if path != EXAMPLES else set()
    if not lines:
        return []
    exempt_lines: set[int] | None = None
    if path.endswith(".rs"):
        literals, exempt_lines = read or rust_literals(source)
        carriers = [literal for literal in literals if _PYTHON_WRITE_NAME.search(literal.text)]
    else:
        carriers = _python_carriers(source, tree or python_source.parse(source, filename=path), lines)

    def exempt() -> set[int]:
        nonlocal exempt_lines
        if exempt_lines is None:
            exempt_lines = {line for line, comment in read_python(source).comments.items() if _marked(comment)}
        return exempt_lines

    found = sorted({(line, character, kind) for carrier in carriers
                    for character, line, kind in _carrier_writes(carrier, exempt)})
    return [f"{path}:{line}: {kind} (in a Python program)" for line, _character, kind in found]


# Python names every call `python_writes` can refuse; a file without one has none.
_PYTHON_WRITE_NAMES = ("write_text", "write_bytes", "open")


def scanned(paths: Iterable[str]) -> list[str]:
    """The files of a listing these checks read: every `.py` and `.rs` file."""
    return [path for path in paths if path.endswith((".py", ".rs"))]


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every in-place write in one file, as (finding, the rule it breaks)."""
    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", "its writes cannot be checked")]
    found: list[tuple[str, str]] = []
    try:
        tree = None
        if path.endswith(".py") and any(name in source for name in _PYTHON_WRITE_NAMES):
            tree = python_source.parse(source, filename=path)
            if path != HELPER:
                found.extend((finding, PYTHON_RULE) for finding in python_writes(path, source, tree))
        # A Rust file's literals are read once, for both checks of literals.
        read = rust_literals(source) if path.endswith(".rs") else None
        found.extend((finding, SHELL_RULE) for finding in shell_writes(path, source, read))
        found.extend((finding, EMBEDDED_RULE) for finding in embedded_python_writes(path, source, tree, read))
    except (SyntaxError, ValueError) as error:
        return [(f"{path}: cannot be read as {'Python' if path.endswith('.py') else 'Rust'} ({error})",
                 "its writes cannot be checked")]
    return found


_DRIVER = TreeCheckRule(scanned, findings=findings, parallel=True, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

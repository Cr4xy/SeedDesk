"""Nothing in SeedDesk sleeps to let something happen: the check Clippy cannot make.

A pause waits for nothing. It ends before the thing it hoped for, so its
caller looks again and pauses again, or long after it, so every caller waits
the pause out; and a loaded machine stretches it past any deadline it was
meant to fit inside. Clippy refuses every Rust pause it compiles
(`clippy.toml`, `apps/clippy.toml`); this check refuses the rest, in every
`.rs`, `.py` and `.sh` file of the working tree outside vendored
`third-party/` sources. `make tree-check`, which runs first in every gate, the
Flake Gate and the flake hunt, runs it (`scripts/test_jobs.py check`), so a
new pause fails every gate whatever its change makes pending.
`tests/vm/test_sleep_check.py` tests it and holds the repository to it.

What it refuses
===============

* Rust code calling `thread::sleep`, `sleep_ms`, `park_timeout`,
  `park_timeout_ms`, `seeddesk_wait::pause`, one of libc's and rustix's
  sleeps, or a zero-descriptor `libc::poll(ptr::null_mut(), 0, ...)` /
  `rustix::event::poll(&[], ...)` — so code no Clippy run compiles (a
  configuration it never builds, a guest probe) cannot keep one either.
* Python calling `time.sleep`, `asyncio.sleep`, a `sleep` imported from
  either module, or a zero-descriptor `select.select([], [], [], timeout)`
  with a finite timeout — in a Python file, or in a Python program a Rust
  literal carries.
* C/C++ code calling a zero-descriptor `poll(nullptr|NULL|0, 0, timeout)`
  with a non-negative timeout.
* A shell `sleep N` with a finite duration: in a shell script, or inside a
  Rust or Python string literal that a fixture, a stand-in or a guest probe
  runs — and a `sleep` program started with a finite duration as its own
  argument (`Command::new("sleep").arg("600")`, `["sleep", "5"]`).
  `sleep infinity` is a stand-in that waits for its test to end it and is
  never refused.

What to do instead
==================

Wait for the event itself: a child or any process ending (a pidfd), a
descriptor becoming readable, a file appearing (inotify), a value another
thread sets (`seeddesk_wait::Shared`, a condition variable), a message on a
channel; in a test, move the harness clock (`seeddesk::clock`) instead of
letting real time pass. `crates/seeddesk-wait` holds the Rust waits, and
docs/agents/reference/TESTING.md, "The clock", says how to choose.

Where a peer genuinely announces nothing, the pause stays and says so where
it stands: a comment carrying `sleep: exempt <reason>` (a reason is
required) on the pausing line or in the comment and attribute lines directly
above it — `// sleep: exempt …` in Rust, beside the
`#[allow(clippy::disallowed_methods)]` Clippy asks for, `# sleep: exempt …`
in Python and shell, or a shell `#` comment inside the literal on that line.
Every exception is found by searching for that marker, and none hides
behind a helper. The refused-accept pause of
`seeddesk_wait::descriptor_limit` is the one pause that sits behind a
helper, because every broker listener must take it; its users are found by
searching for `AcceptRefusals`.
"""

from __future__ import annotations

import ast
import io
import re
import tokenize
from typing import Iterable

import python_source
from tree_check_rule import (
    TreeCheckRule, comment_marked, line_exempt as _exempt, rust_preamble, rust_statement_start as _statement_start,
)

MARKER = "sleep: exempt"
RUST_RULE = ("a Rust pause waits for nothing: wait for the event itself (crates/seeddesk-wait), move a test's "
             "harness clock, or mark a genuine exception with #[allow(clippy::disallowed_methods)] and "
             f"`// {MARKER} <reason>` directly above it")
PYTHON_RULE = ("a Python sleep waits for nothing: wait for the event itself (a process, a pipe, a selector, "
               f"inotify, a condition), or mark a genuine exception with `# {MARKER} <reason>` on its line or "
               "the comment lines directly above it")
SHELL_RULE = ("a shell `sleep N` waits for nothing: wait for the event itself (a FIFO, a pipe, `wait`), stand "
              f"in with `sleep infinity` for a process the test ends, or mark a genuine exception with `{MARKER} "
              "<reason>` on its line or the comment lines directly above it")
C_RULE = ("a zero-descriptor `poll` waits for nothing: wait for the event itself (a pidfd, a pipe, inotify, a "
          f"socket), or mark a genuine exception with `// {MARKER} <reason>` directly above it")

_RUST_PAUSES = re.compile(
    r"\b(?:thread::sleep|thread::park_timeout(?:_ms)?|thread::sleep_ms|seeddesk_wait::pause|"
    r"libc::(?:sleep|usleep|nanosleep|clock_nanosleep)|rustix::thread::(?:nanosleep|clock_nanosleep_\w+))(?!\w)"
)
_RUST_ZERO_FD_POLL = re.compile(
    r"\b(?:libc::poll\s*\(\s*(?:std::)?ptr::null_mut\s*\(\s*\)\s*,\s*0\s*,|"
    r"rustix::event::poll\s*\(\s*&\s*(?:mut\s+)?\[\s*\]\s*,)"
)
_C_ZERO_FD_POLL = re.compile(
    r"(?<![\w.>-])\bpoll\s*\(\s*(?:nullptr|NULL|0)\s*,\s*0\s*,(?![ \t\n\r]*-)"
)
# A shell `sleep` with a finite duration: `sleep 1`, `sleep 0.05`, `sleep .5`, `sleep 2s`.
_SHELL_SLEEP = re.compile(r"(?<![\w.$/-])sleep[ \t]+(?:--[ \t]+)?(?:\d+(?:\.\d+)?|\.\d+)[smhd]?(?![\w.])")
_SLEEP_PROGRAMS = {"sleep", "/bin/sleep", "/usr/bin/sleep"}
# Python a Rust literal carries — a fake CLI, a stand-in server — sleeping.
_PYTHON_SLEEP = re.compile(r"\b(?:time|asyncio)\.sleep\(")
_FINITE_DURATION = re.compile(r"\d+(?:\.\d+)?[smhd]?|\.\d+[smhd]?")


def _marked(comment: str) -> bool:
    """Whether a comment's text carries the exemption with a reason."""
    return comment_marked(comment, MARKER, " \t:-—#/*")


def _escapes_spaced(text: str) -> str:
    """A literal's source text with its whitespace escapes read as space, so
    a command after an escaped newline starts a line, as the shell sees it."""
    return re.sub(r"\\[ntr]", "  ", text)


# Rust ----------------------------------------------------------------------

_RUST_START = re.compile(r"""//|/\*|['"]""")


def rust_tokens(source: str) -> tuple[str, list[tuple[int, str]], dict[int, str]]:
    """The code of a Rust file with every comment and literal blanked (lines
    kept), its string literals as (line, source text), and its comments by
    the line they start on."""
    code: list[str] = []
    literals: list[tuple[int, str]] = []
    comments: dict[int, str] = {}
    i, n = 0, len(source)
    # The line `counted` lies on, carried forward rather than counted from the
    # top for every token, which made a large file quadratic.
    line, counted = 1, 0
    while True:
        found = _RUST_START.search(source, i)
        if found is None:
            code.append(source[i:])
            break
        start, token = found.start(), found.group()
        code.append(source[i:start])
        line += source.count("\n", counted, start)
        counted = start
        if token == "//":
            end = source.find("\n", start)
            end = n if end < 0 else end
            comments[line] = comments.get(line, "") + source[start:end]
        elif token == "/*":
            depth, end = 1, start + 2
            while end < n and depth:
                if source.startswith("/*", end):
                    depth, end = depth + 1, end + 2
                elif source.startswith("*/", end):
                    depth, end = depth - 1, end + 2
                else:
                    end += 1
            comments[line] = comments.get(line, "") + source[start:end]
        elif token == "'":
            # A character literal, or a lifetime or loop label.
            if source.startswith("\\", start + 1):
                close = source.find("'", start + 3)
                end = n if close < 0 else close + 1
            elif start + 2 < n and source[start + 2] == "'":
                end = start + 3
            else:
                end = start + 1
        else:
            hashes = 0
            k = start - 1
            while k >= 0 and source[k] == "#":
                hashes, k = hashes + 1, k - 1
            raw = k >= 0 and source[k] == "r" and not (k > 0 and (source[k - 1].isalnum() or source[k - 1] == "_")
                                                        and source[k - 1] not in "bc")
            if raw:
                close = source.find('"' + "#" * hashes, start + 1)
                end = n if close < 0 else close + 1 + hashes
                body_end = n if close < 0 else close
            else:
                body = re.compile(r'(?:[^"\\]|\\.)*', re.DOTALL).match(source, start + 1).group()
                body_end = start + 1 + len(body)
                end = body_end + 1
            literals.append((line, source[start + 1:body_end]))
        # Keep the line structure of whatever was blanked.
        code.append("\n" * source.count("\n", start, end))
        i = end
    return "".join(code), literals, comments


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "sleep" not in source and "park_timeout" not in source and "pause" not in source and "poll" not in source:
        return []
    code, literals, comments = rust_tokens(source)
    marked = {line for line, comment in comments.items() if _marked(comment)}
    rows = code.split("\n")
    # A line holding only a comment, or only an attribute, belongs to the
    # code below it; a block comment's later lines hold no code either.
    preamble = rust_preamble(rows, comments)
    found: list[tuple[str, str]] = []
    for match in _RUST_PAUSES.finditer(code):
        line = _statement_start(rows, code.count("\n", 0, match.start()) + 1)
        if not _exempt(line, marked, preamble):
            found.append((f"{path}:{line}: {match.group().rstrip('( ')}", RUST_RULE))
    for match in _RUST_ZERO_FD_POLL.finditer(code):
        line = _statement_start(rows, code.count("\n", 0, match.start()) + 1)
        if not _exempt(line, marked, preamble):
            callee = match.group().split("(", 1)[0].strip()
            found.append((f"{path}:{line}: {callee}(0 fds)", RUST_RULE))
    found.extend(_literal_findings(path, literals, marked, preamble, python_programs=True))
    return found


def _literal_findings(path: str, literals: list[tuple[int, str]], marked: set[int],
                      preamble: set[int], *, python_programs: bool = False) -> list[tuple[str, str]]:
    """Every finite shell `sleep` the literals spell, every `sleep` program
    given a finite duration as the next literal, and — where literals carry
    Python programs (`python_programs`) — every Python sleep."""
    found: list[tuple[str, str]] = []
    for index, (line, text) in enumerate(literals):
        if "sleep" not in text:
            continue
        spaced = _escapes_spaced(text)
        rows = spaced.split("\n")
        for match in _SHELL_SLEEP.finditer(spaced):
            row = spaced.count("\n", 0, match.start())
            at = line + row
            shell_comment = rows[row][rows[row].find("#"):] if "#" in rows[row] else ""
            if _marked(shell_comment) or _exempt(at, marked, preamble):
                continue
            found.append((f"{path}:{at}: {match.group().strip()}", SHELL_RULE))
        # Read with its escapes as spaces, so `\ntime.sleep(` starts a word.
        for match in _PYTHON_SLEEP.finditer(spaced if python_programs else ""):
            at = line + spaced.count("\n", 0, match.start())
            if not _exempt(at, marked, preamble):
                found.append((f"{path}:{at}: {match.group().rstrip('(')}", PYTHON_RULE))
        if text.strip() in _SLEEP_PROGRAMS and index + 1 < len(literals):
            following_line, following = literals[index + 1]
            if following_line - line <= 3 and _FINITE_DURATION.fullmatch(following.strip()):
                if not _exempt(following_line, marked, preamble):
                    found.append((f"{path}:{following_line}: {text.strip()} {following.strip()}", SHELL_RULE))
    return found


# Python --------------------------------------------------------------------

# This check's own test module: its string literals are the examples the check
# has to refuse, so only its code is read.
EXAMPLES = "tests/vm/test_sleep_check.py"

def _empty_sequence(node: ast.AST) -> bool:
    return isinstance(node, (ast.List, ast.Tuple)) and not node.elts


def _zero_fd_select(node: ast.Call, select_modules: set[str], select_imported: set[str]) -> str | None:
    """The call name when `node` is a finite-timeout zero-fd `select.select([], [], [], timeout)`."""
    function = node.func
    name = (f"{function.value.id}.{function.attr}"
            if isinstance(function, ast.Attribute) and isinstance(function.value, ast.Name)
            else function.id if isinstance(function, ast.Name) else None)
    if name not in select_modules and name not in select_imported:
        return None
    if len(node.args) != 4 or node.keywords:
        return None
    if not all(_empty_sequence(arg) for arg in node.args[:3]):
        return None
    timeout = node.args[3]
    if isinstance(timeout, ast.Constant) and timeout.value is None:
        return None
    return f"{name}([], [], [], ...)"


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "sleep" not in source and "select" not in source:
        return []
    comments: dict[int, str] = {}
    literals: list[tuple[int, str]] = []
    code_lines: set[int] = set()
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        if token.type == tokenize.COMMENT:
            comments[token.start[0]] = token.string
        elif token.type in (tokenize.STRING, getattr(tokenize, "FSTRING_MIDDLE", -1)):
            literals.append((token.start[0], token.string))
            code_lines.update(range(token.start[0], token.end[0] + 1))
        elif token.type not in (tokenize.NL, tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT,
                                tokenize.ENDMARKER):
            code_lines.add(token.start[0])
    marked = {line for line, comment in comments.items() if _marked(comment)}
    preamble = {line for line in comments if line not in code_lines}
    tree = python_source.parse(source, filename=path)
    sleeps = {"time.sleep", "asyncio.sleep"}
    select_modules = {"select.select"}
    select_imported: set[str] = set()
    for node in python_source.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name in ("time", "asyncio"):
                    sleeps.add(f"{alias.asname or alias.name}.sleep")
                elif alias.name == "select":
                    select_modules.add(f"{alias.asname or alias.name}.select")
        elif isinstance(node, ast.ImportFrom) and node.module == "select":
            for alias in node.names:
                if alias.name == "select":
                    select_imported.add(alias.asname or alias.name)
    imported = {alias.asname or alias.name
                for node in python_source.walk(tree) if isinstance(node, ast.ImportFrom) and node.module in ("time", "asyncio")
                for alias in node.names if alias.name == "sleep"}
    found: list[tuple[str, str]] = []
    for node in python_source.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        function = node.func
        name = (f"{function.value.id}.{function.attr}"
                if isinstance(function, ast.Attribute) and isinstance(function.value, ast.Name)
                else function.id if isinstance(function, ast.Name) else None)
        if name in sleeps or (name in imported):
            if not any(_exempt(line, marked, preamble) for line in range(node.lineno, node.end_lineno + 1)):
                found.append((f"{path}:{node.lineno}: {name}", PYTHON_RULE))
            continue
        zero_select = _zero_fd_select(node, select_modules, select_imported)
        if zero_select is not None:
            if not any(_exempt(line, marked, preamble) for line in range(node.lineno, node.end_lineno + 1)):
                found.append((f"{path}:{node.lineno}: {zero_select}", PYTHON_RULE))
    if path != EXAMPLES:
        found.extend(_literal_findings(path, [(line, _python_body(text)) for line, text in literals],
                                       marked, preamble))
    return sorted(found)


def _python_body(token: str) -> str:
    """A string token's text between its quotes."""
    stripped = token.lstrip("rRbBuUfF")
    for quote in ('"""', "'''", '"', "'"):
        if stripped.startswith(quote) and stripped.endswith(quote) and len(stripped) >= 2 * len(quote):
            return stripped[len(quote):len(stripped) - len(quote)]
    return stripped


# Shell ---------------------------------------------------------------------

def shell_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "sleep" not in source:
        return []
    lines = source.split("\n")
    marked = {number for number, text in enumerate(lines, 1) if "#" in text and _marked(text[text.find("#"):])}
    preamble = {number for number, text in enumerate(lines, 1) if text.strip().startswith("#")}
    found: list[tuple[str, str]] = []
    for number, text in enumerate(lines, 1):
        code = text.split("#", 1)[0] if not text.lstrip().startswith("#!") else ""
        for match in _SHELL_SLEEP.finditer(code):
            if not _exempt(number, marked, preamble):
                found.append((f"{path}:{number}: {match.group().strip()}", SHELL_RULE))
    return found


# C / C++ -------------------------------------------------------------------

_C_START = re.compile(r"""//|/\*|['"]""")


def c_tokens(source: str) -> tuple[str, dict[int, str]]:
    """The code of a C/C++ file with comments and literals blanked (lines kept),
    and its comments by the line they start on."""
    code: list[str] = []
    comments: dict[int, str] = {}
    i, n = 0, len(source)
    line, counted = 1, 0
    while True:
        found = _C_START.search(source, i)
        if found is None:
            code.append(source[i:])
            break
        start, token = found.start(), found.group()
        code.append(source[i:start])
        line += source.count("\n", counted, start)
        counted = start
        if token == "//":
            end = source.find("\n", start)
            end = n if end < 0 else end
            comments[line] = comments.get(line, "") + source[start:end]
        elif token == "/*":
            close = source.find("*/", start + 2)
            end = n if close < 0 else close + 2
            comments[line] = comments.get(line, "") + source[start:end]
        elif token == "'":
            body = re.compile(r"(?:[^'\\]|\\.)*").match(source, start + 1).group()
            end = min(n, start + 1 + len(body) + 1)
        else:
            # Handle C++ raw string literals R"delim(...)delim" as well as ordinary strings.
            if start > 0 and source[start - 1] == "R" and (start == 1 or not (source[start - 2].isalnum() or source[start - 2] == "_")):
                paren = source.find("(", start + 1)
                delim = source[start + 1:paren] if paren > start and "\n" not in source[start + 1:paren] else None
                if delim is not None:
                    close = source.find(f"){delim}\"", paren + 1)
                    end = n if close < 0 else close + len(delim) + 2
                else:
                    body = re.compile(r'(?:[^"\\]|\\.)*', re.DOTALL).match(source, start + 1).group()
                    end = min(n, start + 1 + len(body) + 1)
            else:
                body = re.compile(r'(?:[^"\\]|\\.)*', re.DOTALL).match(source, start + 1).group()
                end = min(n, start + 1 + len(body) + 1)
        code.append("\n" * source.count("\n", start, end))
        i = end
    return "".join(code), comments


def c_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "poll" not in source:
        return []
    code, comments = c_tokens(source)
    marked = {line for line, comment in comments.items() if _marked(comment)}
    preamble = {number for number, text in enumerate(code.split("\n"), 1)
                if not text.strip() and number in comments}
    for line, comment in comments.items():
        preamble.update(range(line, line + comment.count("\n") + 1))
    rows = code.split("\n")
    found: list[tuple[str, str]] = []
    for match in _C_ZERO_FD_POLL.finditer(code):
        line = _statement_start(rows, code.count("\n", 0, match.start()) + 1)
        if not _exempt(line, marked, preamble):
            found.append((f"{path}:{line}: poll(0 fds)", C_RULE))
    return found


# The tree ------------------------------------------------------------------

# Code that runs in a VM guest, or drives one over SSH and QMP. A guest offers
# this harness no event to wait on, so these waits look at it again on a
# cadence. The scenario architecture bounds them through `context.deadline`,
# and `tests/vm/test_scenario_bounds.py` refuses a raw sleep in every migrated
# case and in the scenario infrastructure; an event channel from the guest is
# what would let this check read them too.
GUEST_POLLING = ("tests/vm/vm_acceptance/", "tests/vm/vm_transport.py", "tests/vm/portal_client.py",
                 "tests/vm/interactive_input.py")


def scanned(paths: Iterable[str]) -> list[str]:
    """The files of a listing this check reads: every `.rs`, `.py`, `.sh`,
    and C/C++ source file outside vendored `third-party/` sources and the
    guest-polling code `GUEST_POLLING` names."""
    return [path for path in paths
            if path.endswith((".rs", ".py", ".sh", ".c", ".h", ".cpp", ".hpp"))
            and "third-party/" not in f"/{path}"
            and not path.startswith("third-party/") and not path.startswith(GUEST_POLLING)]


def _source_findings(path: str, source: str) -> list[tuple[str, str]]:
    if path.endswith(".rs"):
        return rust_findings(path, source)
    if path.endswith(".py"):
        return python_findings(path, source)
    if path.endswith((".c", ".h", ".cpp", ".hpp")):
        return c_findings(path, source)
    return shell_findings(path, source)


_DRIVER = TreeCheckRule(
    scanned, analyze=_source_findings, unreadable="its pauses cannot be checked", parallel=True, namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    import sys

    sys.exit(_DRIVER.cli())

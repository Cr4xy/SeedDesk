"""No comment and no document tells when something happened: a `make tree-check` rule.

AGENTS.md: "Do not add dates to comments or use them to label implementation history in documentation. Explain the
behaviour and its reason; Git records when code changed." A dated comment (`failed on 2026-11-12 under load`) reads
as a lab notebook of one machine: the reader learns that something once went wrong, not what the code does about it,
and the date goes stale as the code around it changes. `make tree-check`, which runs first in
every gate, the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_dated_comment_check.py` tests it and holds the repository to it.

What it refuses
===============

A date in a comment of a source file (Rust, Python, C and C++, GLSL, WGSL, JavaScript, shell, TOML and Makefiles) or
in the prose of a Markdown document. A Python docstring counts as a comment. A date is written as

* ISO 8601: `2026-11-12`, also as the start of a timestamp such as `2026-11-12T22:22`;
* a day and a month name: `12 November 2026`, `November 12, 2026`, `Nov 12 2026`, or a whole month,
  `November 2026`;
* in numbers: `12.11.2026`, `11/12/2026` or `2026/11/12`.

What it keeps
=============

These carry a date as a value, never as history, and the rule does not read them:

* string literals and data files (JSON, TOML values, fixtures): a test's calendar input, a protocol value, an evidence
  record's window and the approval provenance the dependency rules require all live there;
* code in a comment or a document: a code span (`` `--since 2026-01-01` ``), a fenced block or a docstring's
  literal block after `::` names a value or shows a command, not when something happened;
* the Unix epoch, `1970-01-01`, which counts time and dates nothing;
* provenance records kept beside their material: Markdown under a `third-party`, `license-evidence`, `fonts`,
  `icons`, `data` or fixture directory (`human_docs_budget.counted` decides), whose retrieval and approval dates are
  required provenance;
* vendored files under a `third-party` directory, which are not SeedDesk's text, and the files of a composed asset
  repository (`app-repositories/`), which its own rules govern.

A date that carries calendar or protocol meaning in prose, such as a published release date, stays with
`date: kept <reason>` on its line (a reason is required); a Markdown line carries it in an HTML comment,
`<!-- date: kept <reason> -->`.

What to do instead
==================

Say what the code does and why, without the date: name the condition that made it necessary ("under a load of 94 on
a build server"), not the day it was seen. Git records when the code changed. A value the comment talks about goes in
a code span.

What it cannot see
==================

A date written another way ("last Tuesday", "in the autumn release", a week number), a date inside a code span used
as history, a date split across lines, a comment inside a program a string literal carries (an embedded Python or
shell script), and a comment in a language it does not read (Lua, systemd units, `.conf` files). Data files and
string values are not read at all. It cannot tell whether a `date: kept` reason is true.
"""

from __future__ import annotations

import ast
import io
import re
import tokenize
from typing import Iterable, Iterator

from human_docs_budget import counted as _human_document
from tree_check_rule import TreeCheckRule

MARKER = "date: kept"
RULE = ("comments and documents say what the code does and why, never when something happened (AGENTS.md): Git "
        "records when code changed. State the condition and its reason without the date, put a value the text talks "
        f"about in a code span, or keep a date of calendar or protocol meaning with `{MARKER} <reason>` on its line "
        "(scripts/dated_comment_check.py)")

C_FAMILY = (".rs", ".c", ".h", ".cc", ".cpp", ".hpp", ".glsl", ".wgsl", ".js")
HASH_FAMILY = (".sh", ".toml", ".mk")
VENDORED = "third-party"
COMPOSED = "app-repositories/"

_MONTHS = ("January|February|March|April|May|June|July|August|September|October|November|December")
_SHORT = "Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec"
_DAY = r"(?:0?[1-9]|[12][0-9]|3[01])(?:st|nd|rd|th)?"
_YEAR = r"(?:19|20)[0-9]{2}"
DATE = re.compile("|".join((
    rf"\b{_YEAR}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])(?![0-9])",
    rf"\b{_DAY} (?:{_MONTHS}|(?:{_SHORT})\.?),? {_YEAR}\b",
    rf"\b(?:{_MONTHS}|(?:{_SHORT})\.?) {_DAY},? {_YEAR}\b",
    rf"\b(?:{_MONTHS}) {_YEAR}\b",
    rf"(?<![0-9.])(?:0?[1-9]|[12][0-9]|3[01])\.(?:0?[1-9]|1[0-2])\.{_YEAR}\b",
    rf"(?<![0-9/])(?:0?[1-9]|1[0-2])/(?:0?[1-9]|[12][0-9]|3[01])/{_YEAR}\b",
    rf"\b{_YEAR}/(?:0[1-9]|1[0-2])/(?:0[1-9]|[12][0-9]|3[01])\b",
)))
#: Every form above writes a year; a file without one dates nothing, and looking for years first is quick (a
#: pattern that starts with literal text is searched for fast).
_YEARS = (re.compile("19[0-9]{2}"), re.compile("20[0-9]{2}"))
_SPAN = re.compile(r"(`+)(?:(?!\1).)+?\1")
_FENCE = re.compile(r"^\s*(```+|~~~+)")
_KEPT = re.compile(re.escape(MARKER) + r"\s+[A-Za-z]")
_COMMENT_START = re.compile(r"^\s*(?://[/!]?|#!?|/\*+!?|\*(?!/))?")
#: The Unix epoch, which counts time and dates nothing that happened.
EPOCH = "1970-01-01"


def scanned(paths: Iterable[str]) -> list[str]:
    """The files of a listing whose comments or prose this rule reads, in path order."""

    def read(path: str) -> bool:
        if VENDORED in path.split("/")[:-1] or path.startswith(COMPOSED):
            return False
        name = path.rsplit("/", 1)[-1]
        if path.endswith(".md"):
            return _human_document(path) or path == "AGENTS.md" or path.startswith("docs/agents/")
        return path.endswith(C_FAMILY + HASH_FAMILY + (".py",)) or name == "Makefile"

    return sorted(path for path in paths if read(path))


def _line_at(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


def _c_family_comments(text: str, rust: bool) -> Iterator[tuple[int, str]]:
    """Each comment of a C-family or Rust source as (first line, text); strings and character literals are skipped."""

    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            end = text.find("\n", i)
            end = n if end < 0 else end
            yield _line_at(text, i), text[i:end]
            i = end
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if rust and text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            yield _line_at(text, i), text[i:j]
            i = j
        elif rust and c == "r" and re.match(r'r#*"', text[i:i + 260]) and not _identifier_before(text, i, "b"):
            hashes = len(re.match(r"r(#*)", text[i:]).group(1))
            close = text.find('"' + "#" * hashes, i + 2 + hashes)
            i = n if close < 0 else close + 1 + hashes
        elif not rust and c == "R" and text.startswith('R"', i) and not _identifier_before(text, i, "u8LU"):
            opening = text.find("(", i + 2)
            delimiter = text[i + 2:opening] if opening >= 0 else ""
            close = text.find(")" + delimiter + '"', opening)
            i = n if close < 0 or opening < 0 else close + len(delimiter) + 2
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            i = j + 1
        elif c == "'":
            if rust and not (text.startswith("\\", i + 1) or text.startswith("'", i + 2)):
                i += 1  # a lifetime or a label
                continue
            j = i + 1
            while j < n and text[j] != "'" and text[j] != "\n":
                j += 2 if text[j] == "\\" else 1
            i = j + 1
        else:
            i += 1


def _identifier_before(text: str, index: int, prefixes: str) -> bool:
    """Whether the raw-string opener at `index` continues an identifier (`bar"`, `parse_r"`), allowing the
    string prefixes `prefixes` (`b` of `br"…"`, `u8` or `L` of `u8R"…"`)."""

    j = index
    while j > 0 and text[j - 1] in prefixes:
        j -= 1
    return j > 0 and (text[j - 1].isalnum() or text[j - 1] == "_")


def _hash_comments(text: str, toml: bool) -> Iterator[tuple[int, str]]:
    """Each `#` comment of a shell script, Makefile or TOML file as (line, text); quoted text is skipped, and a
    TOML multi-line string as a whole."""

    triple = None
    for number, line in enumerate(text.splitlines(), 1):
        quote = None
        i = 0
        while i < len(line):
            if triple is not None:
                close = line.find(triple, i)
                if close < 0:
                    break
                i, triple = close + 3, None
                continue
            c = line[i]
            if quote is not None:
                if c == "\\" and quote == '"':
                    i += 2
                    continue
                if c == quote:
                    quote = None
            elif toml and line.startswith(('"""', "'''"), i):
                triple, i = line[i:i + 3], i + 3
                continue
            elif c in "\"'" and (toml or c == '"' or not line[:i].endswith(("\\",))):
                quote = c
            elif c == "#" and (toml or i == 0 or line[i - 1] in " \t;|&("):
                yield number, line[i:]
                break
            i += 1


def _python_comments(text: str, code: bool) -> Iterator[tuple[int, str]]:
    """Each comment and docstring line of a Python source as (line, text), a docstring's literal blocks only with
    `code`."""

    for token in tokenize.generate_tokens(io.StringIO(text).readline):
        if token.type == tokenize.COMMENT:
            yield token.start[0], token.string
    lines = text.splitlines()
    for node in ast.walk(ast.parse(text)):
        if not isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)) or not node.body:
            continue
        first = node.body[0]
        if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant) and isinstance(first.value.value, str):
            literal = None
            for number in range(first.lineno, first.end_lineno + 1):
                line = lines[number - 1]
                indent = len(line) - len(line.lstrip())
                if literal is not None and (not line.strip() or indent > literal):
                    continue
                literal = indent if line.rstrip().endswith("::") and not code else None
                yield number, line


def _markdown_prose(text: str, code: bool) -> Iterator[tuple[int, str]]:
    """Each Markdown line as (line, text), those of a fenced code block only with `code`."""

    if code:
        yield from enumerate(text.splitlines(), 1)
        return
    fence = None
    for number, line in enumerate(text.splitlines(), 1):
        opened = _FENCE.match(line)
        if fence is not None:
            if opened and opened.group(1)[0] == fence[0] and len(opened.group(1)) >= len(fence):
                fence = None
            continue
        if opened:
            fence = opened.group(1)
            continue
        yield number, line


def comments(path: str, source: str, *, code: bool = False) -> list[tuple[int, str]]:
    """The comment or prose lines of a file `scanned` names, as (line, text), one entry per physical line. Fenced and
    literal blocks inside them are left out unless `code` asks for them, as the commit-id rule of
    `scripts/private_terms_check.py` does."""

    if path.endswith(".md"):
        found = _markdown_prose(source, code)
    elif path.endswith(".py"):
        found = _python_comments(source, code)
    elif path.endswith(C_FAMILY):
        found = _c_family_comments(source, rust=path.endswith(".rs"))
    else:
        found = _hash_comments(source, toml=path.endswith(".toml"))
    lines: dict[int, list[str]] = {}
    for first, text in found:
        for offset, part in enumerate(text.split("\n")):
            lines.setdefault(first + offset, []).append(part)
    if code or path.endswith(".md"):
        return [(number, " ".join(parts)) for number, parts in sorted(lines.items())]
    prose, fence = [], None
    for number, parts in sorted(lines.items()):
        text = " ".join(parts)
        opened = _FENCE.match(_COMMENT_START.sub("", text))
        if fence is not None:
            if opened and opened.group(1)[0] == fence[0] and len(opened.group(1)) >= len(fence):
                fence = None
        elif opened:
            fence = opened.group(1)
        else:
            prose.append((number, text))
    return prose


def dates(line: str) -> list[str]:
    """The dates a comment or prose line writes outside its code spans."""

    prose = _SPAN.sub(lambda span: " " * len(span.group(0)), line)
    return [match.group(0) for match in DATE.finditer(prose) if not match.group(0).startswith(EPOCH)]


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Each dated comment or prose line of a file, as (finding, the rule it breaks)."""

    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", "its comments cannot be read for dates")]
    if not any(DATE.search(source, max(0, year.start() - 32), year.end() + 12)
               for years in _YEARS for year in years.finditer(source)):
        return []
    try:
        read = comments(path, source)
    except (SyntaxError, tokenize.TokenError) as error:
        return [(f"{path}: cannot be read as Python ({error})", "its comments cannot be read for dates")]
    raw = source.splitlines()
    found = []
    for number, text in read:
        written = dates(text)
        if not written or (number <= len(raw) and _KEPT.search(raw[number - 1])):
            continue
        quoted = ", ".join(f"`{date}`" for date in written)
        found.append((f"{path}:{number}: dates its text with {quoted}; say what the code does and why instead", RULE))
    return found


_DRIVER = TreeCheckRule(scanned, findings=findings, exit_on_findings=False, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
working_tree_contents = _DRIVER.working_tree_contents

if __name__ == "__main__":
    _DRIVER.cli()

"""No code matches `atomic_file` stage names without saying why no live writer's stage is taken: a `make tree-check` rule.

`atomic_file` writes a file under a stage name beside it (`.<name>.<hex>.partial`)
and renames the stage to its name when the file is whole. Until then the stage
is its writer's. Code that matches stage names to remove the ones a dead writer
left behind takes a live writer's stage too, unless something excludes every
writer of that directory while it runs: a removal by pattern that relied on all
writers sharing one pass failed a guest run when a second caller retained a
proof meanwhile (its publication found its stage gone). `make tree-check`, which
runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`). `tests/vm/test_stage_name_check.py` tests it and
holds the repository to it.

What it refuses
===============

In the repository's own Python code outside tests (`scanned` says which files),
apart from `scripts/atomic_file.py` itself, a pattern that matches stage names:
a string holding the regular expression `\\.partial`, or `.endswith(".partial")`.
A plain name that merely ends so (a writer naming its own stage) is not one.

What to do instead
==================

Leave stages to `atomic_file`, which removes its own on any failure. Where a
directory's leftovers from a writer that died must go, or a listing must skip
stages, the pattern stays and says, where it stands, why no live writer's stage
can be taken: a comment carrying `stage name: exempt <reason>` (a reason is
required: the lock or lane every writer of that directory holds while this
runs, or that the matched names are only skipped) on the pattern's line or in
the comment lines directly above it.

What it cannot see
==================

It reads patterns, not what code does with them: a stage matched by a pattern
built from pieces (`"." + suffix`), by a stored description (`suffix=".partial"`)
or read from elsewhere passes. It cannot check that the lock an exemption names
is held.
"""

from __future__ import annotations

import io
import tokenize
from typing import Iterable

from tree_check_rule import TreeCheckRule, comment_marked, line_exempt

MARKER = "stage name: exempt"
STAGE_SUFFIX = ".partial"
RULE = ("a pattern matching atomic_file's stage names (`\\.partial`, `endswith(\".partial\")`) outside atomic_file: a "
        "stage is its writer's until it is published, so a removal by that pattern takes a live writer's file unless "
        f"something excludes every writer: say what with `# {MARKER} <reason>` on its line or the comment lines "
        "directly above it")
OWN = ("scripts/atomic_file.py", "scripts/stage_name_check.py")
CODE_ROOTS = ("scripts/", "tools/")


def scanned(paths: Iterable[str]) -> list[str]:
    """The repository's own Python code that is no test: every `.py` file under
    `CODE_ROOTS` outside a `tests` directory and not named `test_*.py`, apart
    from `atomic_file` itself and vendored `third-party/` sources. (The
    gate's own `scripts/test_*.py` modules are code and are read.)"""
    found = []
    for path in paths:
        if not path.endswith(".py") or path in OWN or not path.startswith(CODE_ROOTS) or "/third-party/" in path:
            continue
        parts = path.split("/")
        if "tests" in parts[:-1] or (parts[-1].startswith("test_") and not path.startswith("scripts/")):
            continue
        found.append(path)
    return found


def _marked(comment: str) -> bool:
    return comment_marked(comment, MARKER)


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every unmarked string holding the stage suffix in one source, as (finding, rule)."""
    strings, marked, code_lines, comments, before = [], set(), set(), set(), []
    kinds = {tokenize.STRING} | ({tokenize.FSTRING_MIDDLE} if hasattr(tokenize, "FSTRING_MIDDLE") else set())
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        if token.type == tokenize.COMMENT:
            comments.add(token.start[0])
            if _marked(token.string):
                marked.add(token.start[0])
            continue
        if token.type in (tokenize.NL, tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT, tokenize.ENDMARKER):
            continue
        code_lines.update(range(token.start[0], token.end[0] + 1))
        if token.type in kinds and ("\\" + STAGE_SUFFIX in token.string
                                    or (token.string.strip("'\"") == STAGE_SUFFIX
                                        and [value.string for value in before[-2:]] == ["endswith", "("])):
            strings.append(token.start[0])
        before.append(token)
    preamble = comments - code_lines
    lines = source.splitlines()
    return [(f"{path}:{line}: {lines[line - 1].strip()}", RULE)
            for line in sorted(set(strings)) if not line_exempt(line, marked, preamble)]


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its strings cannot be checked", namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

"""A host reads a file a gate wrote only through `seeddesk_workflow::gate_outputs`: the check.

A gate's outputs below `.artifacts/` in the checkout it ran in are written by
the code under test, which can put anything at those names: a named pipe, on
which a plain open waits until something writes to it, or a link to somewhere
else. No host process (the Merge Manager, a chat's build broker, a chat host)
may wait on such a file or follow a link in its path.
`crates/seeddesk-workflow/src/gate_outputs.rs` is the one place that names a
file a gate writes for a host to read, and the one place that opens one: its
`open` and `read` resolve the name below the checkout with no link anywhere in
it and open it without waiting. Its names give no path to open by hand, and
the root `clippy.toml` refuses its test-only `fixture_path` outside a marked
fixture. This check holds the names spelled by hand.

`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check over the working tree (`scripts/test_jobs.py
check`). `tests/vm/test_gate_output_check.py` tests it and holds the
repository to it.

What it refuses
===============

Every Rust string literal that contains `.artifacts` in the non-test code of
the host processes that read gates' outputs: `crates/seeddesk-workflow/src/`,
`crates/seeddesk-merge-manager/src/`, and the Mutator backend's `gate/` and
`host/`, apart from `gate_outputs.rs` itself. Test code is not read: files
below a `tests/` folder, files named `tests.rs` or `*_tests.rs`, and items
under `#[cfg(test)]`.

What to do instead
==================

Read a gate's file through `seeddesk_workflow::gate_outputs` (`open` or
`read`, with one of its names). A literal that names a place the host only
writes, removes or shows, or one it reads through held folders that refuse
links and never wait, stays, and says so where it stands: a comment carrying
`gate-output: <reason>` (a reason is required) on the line of the statement
that spells it or directly above that statement or one of its lines. Every
exception is found by searching for `gate-output:`.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import sys
from typing import Iterable

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from sleep_check import rust_tokens  # noqa: E402
from tree_check_rule import (  # noqa: E402
    TreeCheckRule, comment_marked, line_exempt, rust_closing_brace, rust_preamble,
    rust_statement_start as _statement_start,
)

MARKER = "gate-output:"
RULE = ("read a gate's file through seeddesk_workflow::gate_outputs (open or read), which never waits on a pipe "
        "and follows no link; mark a name the host only writes, removes or shows with "
        f"`// {MARKER} <reason>` on its statement's line or directly above it")

#: The folders whose Rust this check reads.
ROOTS = (
    "crates/seeddesk-workflow/src/",
    "crates/seeddesk-merge-manager/src/",
    "crates/seeddesk-mutator-backend/src/gate/",
    "crates/seeddesk-mutator-backend/src/host/",
)
#: The one module that names and opens a gate's outputs.
GATE_OUTPUTS = "crates/seeddesk-workflow/src/gate_outputs.rs"

_CFG_TEST = re.compile(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")


def _marked(comment: str) -> bool:
    """Whether a comment's text carries the exemption with a reason."""
    return comment_marked(comment, MARKER, " \t:-—#/*")


def _test_lines(code: str) -> set[int]:
    """The lines of every item under `#[cfg(test)]` in comment- and
    literal-free Rust code: from the attribute to the end of the item it
    stands on, its closing brace or its semicolon."""
    lines: set[int] = set()
    for attribute in _CFG_TEST.finditer(code):
        depth, at = 0, attribute.end()
        end = len(code)
        while at < len(code):
            character = code[at]
            if character in "([":
                depth += 1
            elif character in ")]":
                depth -= 1
            elif depth == 0 and character == ";":
                end = at
                break
            elif depth == 0 and character == "{":
                end = rust_closing_brace(code, at)
                break
            at += 1
        first = code.count("\n", 0, attribute.start()) + 1
        last = code.count("\n", 0, end) + 1
        lines.update(range(first, last + 1))
    return lines


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    if ".artifacts" not in source:
        return []
    code, literals, comments = rust_tokens(source)
    spelled = [(line, text) for line, text in literals if ".artifacts" in text]
    if not spelled:
        return []
    rows = code.split("\n")
    marked = {line for line, comment in comments.items() if _marked(comment)}
    # A line holding only a comment, or only an attribute, belongs to the
    # code below it; so do a block comment's later lines.
    preamble = rust_preamble(rows, comments)
    tests = _test_lines(code)

    def exempt(line: int) -> bool:
        return any(line_exempt(candidate, marked, preamble)
                   for candidate in range(_statement_start(rows, line), line + 1))

    return [(f"{path}:{line}: {_excerpt(text)}", RULE)
            for line, text in sorted(spelled) if line not in tests and not exempt(line)]


def _excerpt(text: str) -> str:
    """The line of a literal that spells `.artifacts`."""
    lines = text.split("\n")
    return next((line for line in lines if ".artifacts" in line), lines[0]).strip()[:80]


def _test_file(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    return "/tests/" in f"/{path}" or name == "tests.rs" or name.endswith("_tests.rs")


def scanned(paths: Iterable[str]) -> list[str]:
    """The files this check reads: the non-test Rust of `ROOTS`, apart from
    `gate_outputs.rs`."""
    return [path for path in paths
            if path.endswith(".rs") and path.startswith(ROOTS) and path != GATE_OUTPUTS
            and not _test_file(path)]


_DRIVER = TreeCheckRule(
    scanned, analyze=rust_findings, unreadable="its gate-output names cannot be checked", parse_errors=(),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

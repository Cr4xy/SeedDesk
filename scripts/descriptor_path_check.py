"""No descriptor number reaches a launched child outside the spawner: the check.

A path such as `/proc/self/fd/199` names whatever this process holds at 199.
Handed to a child as its program, an argument or an environment value, it
names whatever the child holds at 199 once the spawner has placed the
child's inherited descriptors, which can be something else entirely: a
retained executable image named that way became the cooperation helper's
control socket, exec failed with EACCES, and every application's start was
refused for the broker's lifetime. The spawner
(`crates/seeddesk-core/src/spawner/`) is the one place that writes such a
path for a child: a launch names its program by `spawner::Program`, hands a
descriptor over at a `spawner::Slot`, and names it to the child with
`spawner::ChildValue::number` or `ChildValue::path`, which render the slot's
number in the child.

`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check over the working tree (`scripts/test_jobs.py
check`). `tests/vm/test_descriptor_path_check.py` tests it and holds the
repository to it.

What it refuses
===============

Every Rust string literal outside the spawner that spells a descriptor path,
`/proc/self/fd/` or `/dev/fd/` with or without a number after it, and the
bare directory `"/proc/self/fd"` or `"/dev/fd"` when the code joins a name
onto it. It reads Rust in every crate, app and binary of the tree, but not
vendored `third-party/` sources or the privileged `root/` tree, which shares
no code with the spawner and starts its few fixed programs itself. Rust is
where descriptors are remapped for a child; Python's `subprocess` keeps the
parent's numbers (`pass_fds`), so this check does not read Python.

What to do instead
==================

Start the child through `seeddesk_core::spawner::ChildCommand`: a descriptor
program is `Program::Borrowed` or `Program::Owned`, an inherited descriptor
goes to its `Slot`, and an argument or variable naming it is
`ChildValue::number(slot)` or `ChildValue::path(slot)`.

A path that never leaves this process — `fs::read_link`, `fs::read_dir`,
`File::open`, `metadata` or a syscall on one of its own descriptors — stays,
and says so where it stands: a comment carrying `descriptor-path: in-process
<reason>` (a reason is required) on the line of the statement that spells it
or in the comment and attribute lines directly above that statement or one
of its lines. A program that a literal carries and that reads its own
descriptor table is in-process for that program, and is marked the same way.

A package that cannot depend on `seeddesk-core`, such as the apps' shared
toolkit, cannot reach the spawner. Where such a package hands a child a
descriptor at the very number it has in the parent, and nothing between fork
and exec moves any descriptor, the path names the same descriptor in the
child; the statement says so with `descriptor-path: same-number <reason>`.
Every exception is found by searching for `descriptor-path:`.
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
    TreeCheckRule, comment_marked, line_exempt, rust_preamble, rust_statement_start as _statement_start,
)

MARKER = "descriptor-path: in-process"
#: The form for a launch outside `seeddesk-core`'s reach that moves nothing.
SAME_NUMBER = "descriptor-path: same-number"
RULE = ("a descriptor path built outside the spawner can name another descriptor in a launched child: start the "
        "child through seeddesk_core::spawner::ChildCommand (Program, Slot, ChildValue::number/path), or, for a path "
        f"this process alone uses, mark the statement with `// {MARKER} <reason>` on its line or directly above it "
        f"(`// {SAME_NUMBER} <reason>` for a launch in a package without seeddesk-core that moves no descriptor)")

#: The spawner: the one place that renders a descriptor path for a child.
SPAWNER = ("crates/seeddesk-core/src/spawner.rs", "crates/seeddesk-core/src/spawner/")

_DESCRIPTOR_PATH = re.compile(r"/(?:proc/self|dev)/fd/")
_DIRECTORY = re.compile(r"/(?:proc/self|dev)/fd")
_JOINED = re.compile(r'"(/(?:proc/self|dev)/fd)"\s*\)\s*\.join\(')


def _marked(comment: str) -> bool:
    """Whether a comment's text carries an exemption with a reason."""
    return comment_marked(comment, (MARKER, SAME_NUMBER), " \t:-—#/*")


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "/fd" not in source:
        return []
    code, literals, comments = rust_tokens(source)
    rows = code.split("\n")
    marked = {line for line, comment in comments.items() if _marked(comment)}
    # A line holding only a comment, or only an attribute, belongs to the
    # code below it; so do a block comment's later lines.
    preamble = rust_preamble(rows, comments)

    def exempt(line: int) -> bool:
        # The mark stands on, or directly above, a line of the statement
        # between where it starts and the line that spells the path.
        return any(line_exempt(candidate, marked, preamble)
                   for candidate in range(_statement_start(rows, line), line + 1))

    spelled = [(line, text) for line, text in literals if _DESCRIPTOR_PATH.search(text)]
    # The bare directory, refused only where a name is joined onto it.
    directories = {(line, text) for line, text in literals if _DIRECTORY.fullmatch(text)}
    for joined in _JOINED.finditer(source):
        line = source.count("\n", 0, joined.start()) + 1
        text = joined.group(1)
        if (line, text) in directories:
            spelled.append((line, text))
    return [(f"{path}:{line}: {_excerpt(text)}", RULE)
            for line, text in sorted(spelled) if not exempt(line)]


def _excerpt(text: str) -> str:
    """The line of a literal that spells the descriptor path."""
    lines = text.split("\n")
    spelled = next((line for line in lines if _DIRECTORY.search(line)), lines[0])
    return spelled.strip()[:80]


def scanned(paths: Iterable[str]) -> list[str]:
    """The files this check reads: every `.rs` file outside vendored
    `third-party/` sources, the privileged `root/` tree and the spawner."""
    return [path for path in paths
            if path.endswith(".rs") and "third-party/" not in f"/{path}"
            and not path.startswith(("root/",) + SPAWNER)]


_DRIVER = TreeCheckRule(
    scanned, analyze=rust_findings, unreadable="its descriptor paths cannot be checked", parse_errors=(),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

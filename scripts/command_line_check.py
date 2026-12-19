"""No program decides what a process is from its command line without saying how it reads a process in execve.

`/proc/<pid>/cmdline` shows a process's arguments as its current image holds
them. From a `fork` until the child's `execve` drops the old image it shows the
parent's arguments; inside `execve`, from the new image's mapping until its
arguments are set up, it reads empty; it reads empty again once the process has
released its memory on its way out. A parent's `subprocess.Popen` returns inside
that empty stretch, as the child's close-on-exec pipe closes. A program that
finds a process by its new arguments therefore misses one caught a moment
early, and how long that moment lasts is the host's load: abandonment
once called a configuration "gone"
while its launched supervisor was inside its `execve`, in a loaded guest run of
test_abandon_a_configuration_whose_supervisor_child_lives_keeps_it.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake
hunt, runs this check (`scripts/test_jobs.py check`), so a new such reader fails
every gate whatever its change makes pending. `tests/vm/test_command_line_check.py`
tests it and holds the repository to it.

What it refuses
===============

In a program under `scripts/` or `tools/` (not a test module), a function that
names a process's `cmdline` file (a string `cmdline` or one ending in
`/cmdline`; the kernel's own `/proc/cmdline` is no process) without a comment
carrying `command line: exempt <reason>` (a reason is required) on that line,
in the comment lines directly above it, or on its function's `def` line.

What to do instead
==================

Decide what every state of a process means for the decision and say it where
the file is read: count the parent's image and an empty command line as the
process it may become where a miss is unsafe (the scheduler
counts both as a launched supervisor), or say why only the finished image
matters, as for a display or a diagnostic. Better still, identify a process by
something that exists from its fork on: its pid with its start time, a pidfd,
a lock it inherits.

The readers that were in the tree when this check came are listed in
`EXISTING`: none of them was seen to fail, and each is still to be given its
reason or changed. The list can only shrink: an entry that no longer names a
finding is itself refused. A tree
that does not hold an entry's file (a fixture tree) is not judged by it; the
rule's repository test refuses an entry whose file left the repository.

What it cannot see
==================

It reads names, not meaning: it does not see a command line read through
another file (`/proc/<pid>/stat`'s name, `ps`), nor whether the reason given
is right.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import scanned as test_files  # noqa: E402
from tree_check_rule import ExistingCheckRule, program_files, qualified_function_lines, unexplained_functions  # noqa: E402

MARKER = "command line: exempt"
RULE = ("a process's /proc/<pid>/cmdline is its parent's arguments from its fork until its execve, then empty until "
        "its new arguments are set up (Popen returns inside that), and empty again as it exits, and load decides how "
        "long each lasts: count those states where a miss is unsafe, "
        f"and say how this reader treats them with `# {MARKER} <reason>` where it reads the file")
# This check names the file it looks for.
SELF = "scripts/command_line_check.py"
STALE = "no longer an unexplained command-line reader: remove it from EXISTING in scripts/command_line_check.py"

# Readers in the tree when this check came, as `path::Qualified.function`. Only shrinks.
EXISTING = frozenset({
    "scripts/flake_hunt.py::supervisor_alive",
    "tools/fresh-install/development_startup_observer.py::qemu_facts",
})


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python programs of a listing: `.py` files under `scripts/` or `tools/` that are not test modules, apart from this check."""
    return program_files(paths, SELF, test_files)


def _names_cmdline(node: ast.AST) -> bool:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        value = node.value
        return (value == "cmdline" or value.endswith("/cmdline") or "/cmdline'" in value or "/cmdline\"" in value) \
            and "/proc/cmdline" not in value
    return False


def _readers(tree: ast.Module) -> list[tuple[str, ast.AST, list[int]]]:
    """Every function naming a cmdline file in its own body, with its qualified name and the lines naming it."""
    return qualified_function_lines(tree, _names_cmdline)


def _unexplained(path: str, source: str) -> list[tuple[str, int]]:
    return unexplained_functions(path, source, _readers, MARKER)


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "cmdline" not in source:
        return []
    return [(f"{path}:{line}: {name}", RULE) for name, line in _unexplained(path, source)
            if f"{path}::{name}" not in EXISTING]


_DRIVER = ExistingCheckRule(
    scanned, python_findings, _unexplained, unreadable="its command-line readers cannot be checked", stale=STALE,
    namespace=globals(),
)
(findings, stale_existing, gone, stale_findings,
 tree_findings, working_tree_contents, working_tree_findings) = _DRIVER.existing_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

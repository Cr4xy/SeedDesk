"""The Cargo wrapper makes its private Cargo home where the input witness knows it: a `make tree-check` rule.

`scripts/cargo.sh` makes a private Cargo home for each Cargo command below `/tmp` and
removes it when the command ends. A build script that resolves links (khronos_api's
does) makes rustc name the crate files Cargo unpacked there by that home's own name,
not by the view `/proc/self/fd/9` Cargo was shown. The compiler-input witnesses
(`scripts/production_build_inputs.py`, `scripts/checked_test_reuse.py`) pass those
files as the Cargo home's only while `build_inputs.PRIVATE_CARGO_HOME` recognises the
name. A home made anywhere else, or named otherwise, is not recognised: its crate
files are judged as inputs that are absent once the command ended, in a folder every
process writes to, so every build that unpacked a crate keeps no evidence and leaves
no copy for another machine (root builds did so before the witness knew the
name). `make tree-check`, which runs first in every gate, the Flake
Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_cargo_home_name_check.py` tests it and holds the repository to it.

What it refuses
===============

A `scripts/cargo.sh` that does not set `PRIVATE_CARGO_HOME` from exactly one
`mktemp -d "<template>"`, or whose template, with its `$INVOKING_UID` an account
number and its run of `X` what `mktemp` puts there, is not a name
`build_inputs.PRIVATE_CARGO_HOME` matches whole.

What to do instead
==================

Change the template and `build_inputs.PRIVATE_CARGO_HOME` together.

What it cannot see
==================

It reads the one assignment by its text; a home made by another line or another
script passes. It checks the name, not that the wrapper removes the home.
"""

from __future__ import annotations

import re
from typing import Iterable

from build_inputs import PRIVATE_CARGO_HOME
from tree_check_rule import TreeCheckRule

SCANNED = "scripts/cargo.sh"
ASSIGNMENT = re.compile(r'^\s*PRIVATE_CARGO_HOME=\$\(/usr/bin/mktemp -d "([^"]*)"\)\s*$', re.MULTILINE)
RULE = ("the private Cargo home must be made with a name `build_inputs.PRIVATE_CARGO_HOME` recognises: a crate "
        "source a build script names by it is otherwise judged as an input that is gone once Cargo ends, and every "
        "build that unpacked a crate keeps no evidence and leaves no copy; change the two together")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Cargo wrapper, the one file this rule reads."""
    return [path for path in paths if path == SCANNED]


def made_name(template: str) -> str:
    """A name `mktemp -d` makes from the wrapper's template, for a sample account."""
    named = template.replace("${INVOKING_UID}", "1000").replace("$INVOKING_UID", "1000")
    run = re.search(r"X{3,}$", named)
    if run is None:
        return named
    return named[:run.start()] + ("aZ09" * len(run.group()))[:len(run.group())]


def _check_source(path: str, source: str) -> list[tuple[str, str]]:
    made = list(ASSIGNMENT.finditer(source))
    if len(made) != 1:
        return [(f"{path}: sets PRIVATE_CARGO_HOME from {len(made)} `mktemp -d \"...\"` lines, not one", RULE)]
    template = made[0].group(1)
    line = source.count("\n", 0, made[0].start()) + 1
    if PRIVATE_CARGO_HOME.fullmatch(made_name(template)) is None:
        return [(f"{path}:{line}: makes its Cargo home as {template!r}, which names "
                 f"{made_name(template)!r} for an account, not a name `{PRIVATE_CARGO_HOME.pattern}` matches", RULE)]
    return []


_DRIVER = TreeCheckRule(
    scanned, analyze=_check_source, unreadable="its Cargo home cannot be checked", parse_errors=(),
    pathspecs=(SCANNED,), namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

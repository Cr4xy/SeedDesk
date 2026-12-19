"""The kernel's table of Unix sockets is read as bytes: a `make tree-check` rule.

`/proc/net/unix` lists every Unix socket of the machine, and a socket's name is
whatever bytes the process that bound it chose: any program may bind an
abstract name that is not text. Read as text, the table then fails to decode,
and a reader that takes that as a failed look fails for as long as such a name
is bound — the Mutator's scheduler supervisor read it with `read_to_string`
and failed most of its tests that way while other programs held such names.
The reader is what has to change. `make tree-check`, which runs first in every gate, the Flake Gate and
the flake hunt, runs this check (`scripts/test_jobs.py check`);
`tests/vm/test_socket_table_text_check.py` tests it and holds the repository to
it.

What it refuses
===============

In every Rust and Python file (`scanned` says which), a line that reads
`/proc/net/unix` as text: `read_to_string("/proc/net/unix")` or
`String::from_utf8(fs::read("/proc/net/unix")?)` in Rust;
`Path("/proc/net/unix").read_text()`, `open("/proc/net/unix")` without a
binary mode or with an encoding, or `.read_bytes().decode()` without
`errors=` in Python. Files that read it so when the rule began are listed in
`LISTED` with how many such lines each has: a listed file may have fewer, and
then the check asks for its count to be lowered (or the entry removed), so the
list only shrinks; it may never have more, and a file not listed may have none.

What to do instead
==================

Read the table as bytes (`std::fs::read`, `Path.read_bytes()`) and compare a
name as bytes, or decode it with `os.fsdecode`, which keeps every byte.

What it cannot see
==================

It reads lines as written: the path in a variable, built from parts, or read
through another function passes.
"""

from __future__ import annotations

import re
from typing import Iterable

from tree_check_rule import TreeCheckRule, shrinking_list_deficit

RULE = ("/proc/net/unix is read as bytes: a socket's name is any bytes its program chose, a build's dependency "
        "precheck binds one of random bytes while it runs, and the table read as text then fails for every reader; "
        "read it with std::fs::read or Path.read_bytes() and compare names as bytes (scripts/socket_table_text_check.py)")
#: This rule and its tests, whose text names the refused reads.
OWN_FILES = ("scripts/socket_table_text_check.py", "tests/vm/test_socket_table_text_check.py")
TABLE = r"""["']/proc/net/unix["']"""
RUST_TEXT = re.compile(
    r"read_to_string\s*\(\s*" + TABLE
    # Bytes decoded strictly fail as text does; `from_utf8_lossy` keeps reading.
    + r"|\bfrom_utf8\s*\(\s*&?\s*(?:std::)?fs::read\s*\(\s*" + TABLE)
PYTHON_TEXT = re.compile(
    r"Path\s*\(\s*" + TABLE + r"\s*\)\s*\.read_text\s*\("
    # `open` with no mode, a mode without `b`, or an encoding.
    + r"|\bopen\s*\(\s*" + TABLE + r"\s*(?:\)|,\s*(?:mode\s*=\s*)?[\"'][^\"'b]*[\"']|,\s*encoding\s*=)"
    # Bytes decoded strictly, which fails as text does.
    + r"|Path\s*\(\s*" + TABLE + r"\s*\)\s*\.read_bytes\s*\(\s*\)\s*\.decode\s*\((?![^)]*errors\s*=)")
# Every such line when the rule began, by file. Lower a count when a line reads the table as bytes, and remove the
# entry when none is left; never raise one or add a file.
LISTED: dict[str, int] = {}


def scanned(paths: Iterable[str]) -> list[str]:
    """Every Rust and Python file but this rule's own."""
    return [path for path in paths if path.endswith((".rs", ".py")) and path not in OWN_FILES]


def sites(path: str, source: str) -> list[int]:
    """The lines of `source` that read the table as text."""
    pattern = RUST_TEXT if path.endswith(".rs") else PYTHON_TEXT
    return [number for number, line in enumerate(source.splitlines(), 1) if pattern.search(line)]


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused line in one file, as (finding, the rule it breaks), against its listed count."""
    allowed = LISTED.get(path, 0)
    if b"/proc/net/unix" not in content and not allowed:
        return []
    found = sites(path, content.decode("utf-8", errors="replace"))
    if len(found) > allowed:
        return [(f"{path}:{line}: reads /proc/net/unix as text", RULE) for line in found]
    if len(found) < allowed:
        return [shrinking_list_deficit(path, len(found), allowed, "such lines", "scripts/socket_table_text_check.py")]
    return []


_DRIVER = TreeCheckRule(scanned, findings=findings, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

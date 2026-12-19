"""Git on a folder an agent can write runs through the one helper: the check behind `make tree-check`.

The chat host, the Mutator window, the Merge Manager and SDScheduler run Git
as the person, outside every sandbox, on folders a chat's agent or a gate's
code can write. Git started there the ordinary way finds its repository from
the folder and reads configuration in that folder's reach, which can name
programs. `crates/seeddesk-agent-git` builds every such command instead: it
names the Git directories, reads only host-only configuration, switches off
every program Git could start and offers a fixed vocabulary of commands.
SDScheduler does the same through its one function `treeGit`, and its shell
scripts name the repository with `--git-dir` from an argument SDScheduler
passed.

`make tree-check`, which runs first in every gate, the Flake Gate and the
flake hunt, runs this check (`scripts/test_jobs.py check`), so a new raw Git
call fails every gate whatever its change makes pending.
`tests/vm/test_host_git_check.py` tests it and holds the repository to it.

What it refuses
===============

In the non-test Rust sources of `seeddesk-workflow`, `seeddesk-mutator-backend`,
`seeddesk-mutator` and `seeddesk-merge-manager` (`scanned` says which files), a
`Command::new` of `"git"`, `"/usr/bin/git"` or `GIT_PATH`. In SDScheduler's
sources (`sdscheduler/src`), an argument vector that starts with `"git"`, and a
line of a raw string (the shell scripts SDScheduler runs) that runs `git`
without naming its repository with `--git-dir`.

The places that may still run Git the ordinary way are listed by file in
`LISTED`, with how many each file holds: the Merge Manager's own runners,
clones in the app-repository store, commands that name a common or
Quarantine Git directory with `--git-dir`, the bare repository SeedDesk makes
for the guest source, the one working-directory discovery helper, and the
asset-repository test fixture. Ordinary Git in the SeedDesk checkout or a
clone runs through `own_repository_git` in `seeddesk-agent-git`, which names
the repository itself, refuses linked worktrees and switches off
repository-named programs. SDScheduler's listed places run Git on its own
configured checkout, on repositories it made itself, or are `treeGit` itself.
The list only shrinks: a listed file may hold fewer than listed, and then the
check asks for its count to be lowered (or the entry removed); it may never
hold more, and a file not listed may hold none.

What to do instead
==================

Run Git on a chat's worktree, private Git directory, app worktree, gate
checkout or chat branch through `seeddesk-agent-git` (in the Mutator through
`ChatGit`), adding a method of its vocabulary, with its row in the
vocabulary test, when a new command is needed. Run ordinary Git in the
SeedDesk checkout or a configured clone through `own_repository_git` in
`seeddesk-agent-git`. In SDScheduler, run it through `treeGit`, or give a
script line `--git-dir` from an argument.

What it cannot see
==================

It reads sources by their text. It does not see Git started through another
name (`let program = "git"; Command::new(program)`), through a shell
(`Command::new("sh").args(["-c", "git …"])`), or a Git call moved inside a
listed file: within a listed file it counts, it does not place. It reads no
Python; scripts read a chat's worktree through `open_checkout` in
`scripts/chat_worktrees.py`. Inline test modules at the end of a source file
(`#[cfg(test)] mod … {`) and test files are not read.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from tree_check_rule import ListedCheckRule  # noqa: E402

RULE = ("Git on a folder an agent can write runs through seeddesk-agent-git (SDScheduler: treeGit), which names "
        "the repository and switches off every program Git could start (scripts/host_git_check.py)")

#: The crates whose non-test Rust sources are read.
RUST_ROOTS = (
    "crates/seeddesk-workflow/src/",
    "crates/seeddesk-mutator-backend/src/",
    "crates/seeddesk-mutator/src/",
    "crates/seeddesk-merge-manager/src/",
)

#: SDScheduler's sources.
SDSCHEDULER_ROOT = "sdscheduler/src/"

#: Rust files that hold tests, or test helpers, only.
TEST_FILE_NAMES = frozenset({"tests.rs", "tests_prelude.rs", "test_git.rs", "test_support.rs"})

# Every place that runs Git the ordinary way, by file. Lower a count when a call moves to
# the helper, and remove the entry when none is left; never raise one or add a file.
LISTED: dict[str, int] = {
    # The Merge Manager's repository and its own scratch worktrees.
    "crates/seeddesk-merge-manager/src/git.rs": 1,
    # The Merge Manager's clones.
    "crates/seeddesk-merge-manager/src/repositories.rs": 1,
    # Clones in the app-repository store.
    "crates/seeddesk-mutator-backend/src/asset_repositories.rs": 1,
    # Both name the common directory with `--git-dir`.
    "crates/seeddesk-mutator-backend/src/canonical_source.rs": 2,
    # The folder a CLI command was started in (no sandbox writes it).
    "crates/seeddesk-mutator-backend/src/workspace/git.rs": 1,
    # `make standing-closure`, in the caller's own process.
    "crates/seeddesk-mutator-backend/src/gate/closure.rs": 1,
    # A developer's tool, in the caller's own process.
    "crates/seeddesk-workflow/src/bin/root-code-replay.rs": 1,
    # Quarantine's own repositories, named with `--git-dir`, and the `init` that makes one.
    "crates/seeddesk-mutator-backend/src/quarantine/ingest.rs": 2,
    # The bare repository SeedDesk makes for the guest source.
    "crates/seeddesk-mutator-backend/src/vm_controller/planning.rs": 2,
    # The asset repository test fixture.
    "crates/seeddesk-mutator-backend/src/workspace/app_worktrees.rs": 1,
    # SDScheduler's own configured checkout, and the runner's bare repositories it makes itself.
    "sdscheduler/src/config.cpp": 1,
    "sdscheduler/src/service.cpp": 1,
}

_RUST_GIT = re.compile(r'Command::new\(\s*(?:"git"|"/usr/bin/git"|GIT_PATH)\s*\)')
_CPP_ARGV = re.compile(r'\{\s*"git"\s*[,}]')
_RAW_STRING_OPEN = re.compile(r'R"([^()\\\s]{0,16})\(')
_SHELL_GIT = re.compile(r'(?:^|[\s;|&(`$])(?:/usr/bin/)?git(?=\s|$)')


def scanned(paths: Iterable[str]) -> list[str]:
    """The non-test Rust sources of the four crates, and SDScheduler's sources."""
    found = []
    for path in paths:
        if path.startswith(RUST_ROOTS) and path.endswith(".rs"):
            parts = path.split("/")
            name = parts[-1]
            if "tests" in parts[:-1] or name in TEST_FILE_NAMES or name.endswith("_tests.rs"):
                continue
            found.append(path)
        elif path.startswith(SDSCHEDULER_ROOT) and path.endswith((".cpp", ".hpp", ".h")):
            found.append(path)
    return found


def _without_test_modules(source: str) -> str:
    """`source` up to its first inline test module (`#[cfg(test)]` before `mod … {`)."""
    lines = source.splitlines(keepends=True)
    for index, line in enumerate(lines):
        if line.strip() != "#[cfg(test)]":
            continue
        look = index + 1
        while look < len(lines):
            stripped = lines[look].strip()
            if not stripped or stripped.startswith(("#[", "//")):
                look += 1
                continue
            break
        if look >= len(lines):
            continue
        declaration = lines[look].strip()
        if not declaration.startswith(("mod ", "pub mod ", "pub(crate) mod ", "pub(super) mod ")):
            continue
        while look < len(lines):
            text = lines[look].split("//", 1)[0].strip()
            if "{" in text:
                return "".join(lines[:index])
            if ";" in text:
                break
            look += 1
    return source


def _line_of(source: str, offset: int) -> int:
    return source.count("\n", 0, offset) + 1


def _rust_sites(source: str) -> list[tuple[int, str]]:
    body = _without_test_modules(source)
    lines = source.splitlines()
    return [(line, lines[line - 1].strip())
            for line in sorted({_line_of(body, match.start()) for match in _RUST_GIT.finditer(body)})]


def _raw_string_lines(source: str) -> set[int]:
    """The line numbers that lie inside a C++ raw string literal, its first line included."""
    inside: set[int] = set()
    position = 0
    while True:
        opened = _RAW_STRING_OPEN.search(source, position)
        if opened is None:
            return inside
        closing = f"){opened.group(1)}\""
        end = source.find(closing, opened.end())
        if end < 0:
            raise ValueError(f"a raw string opened on line {_line_of(source, opened.start())} never closes")
        inside.update(range(_line_of(source, opened.start()), _line_of(source, end) + 1))
        position = end + len(closing)


def _cpp_sites(source: str) -> list[tuple[int, str]]:
    lines = source.splitlines()
    found = {_line_of(source, match.start()) for match in _CPP_ARGV.finditer(source)}
    for number in _raw_string_lines(source):
        text = lines[number - 1] if number - 1 < len(lines) else ""
        command = text.split("#", 1)[0]
        if _SHELL_GIT.search(command) and "--git-dir" not in command:
            found.add(number)
    return [(line, lines[line - 1].strip()) for line in sorted(found)]


def sites(path: str, source: str) -> list[tuple[int, str]]:
    """Every raw Git call of one file, as (line, the line's text)."""
    if "git" not in source:
        return []
    if path.endswith(".rs"):
        return _rust_sites(source)
    return _cpp_sites(source)


_DRIVER = ListedCheckRule(
    scanned, sites, rule=RULE, unreadable="its Git calls cannot be checked",
    count_label="raw Git calls", self_path="scripts/host_git_check.py", namespace=globals(),
)
(findings, tree_findings, gone, listing,
 working_tree_contents, working_tree_findings) = _DRIVER.listed_entry_points()
main = _DRIVER.main

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

"""No time is told to the footage recorder's applications without waiting for their answer: a `make tree-check` rule.

The scripted footage recorder (`src/compositor/footage/`) runs real applications on its own clock: it tells them
the time over `seeddesk-footage-clock-v1` (`FootageClock::tell_the_time`), and each answers `settled` once it has
drawn everything that time asked. Whatever the recorder does next — a key the hand presses, a frame it composes —
must wait for that answer. Sent before it, the hand's events reach an application that is still taking the time in,
and how many of them it reads together with the time is the machine's timing. The player told the time at the
instant the hand was about to type and went straight on: Calculator read a `(`'s Shift press with that time, drew,
waited for a frame callback the recorder sends only for the frames it keeps, and left the `(` out of the next
frame, so `compositor::footage_client_tests::an_application_on_the_recorders_clock_records_the_same_frames_twice`
found frame 64 different between two recordings in a loaded gate and passed alone.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`), so a new unanswered time fails every gate whatever its change makes pending.
`tests/vm/test_footage_answer_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Rust file, a call of `.tell_the_time(` with no call of `settled(` after it in the body of the same function
(`FootageClock::settled`, the answer every application gave to the newest time).

What to do instead
==================

Wait for the answer where the time is told: `session.wait_for(…, |_| footage.settled())`, as the player's `fence`
does, or call `fence` instead of telling the time. A time told where nothing can act before the answer says so: a
comment carrying `footage time: exempt <reason>` (a reason is required) on the call's line or in the comment lines
directly above it.

What it cannot see
==================

It reads one function's own text. It does not see an answer awaited in the caller, a wait that only sometimes runs,
nor a time told through another name.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from sleep_check import rust_tokens  # noqa: E402
from tree_check_rule import TreeCheckRule, comment_marked, line_exempt, rust_function_bodies, rust_preamble  # noqa: E402

MARKER = "footage time: exempt"
RULE = ("an application told the time is still taking it in until it answers settled, so whatever the recorder does "
        "before that answer reaches it partly with the time and partly after it, as the machine's timing decides: wait "
        "for FootageClock::settled() in the same function (the player's fence does), or say why nothing can act "
        f"before the answer with `// {MARKER} <reason>` on the call's line or the comment lines directly above it")

_TOLD = re.compile(r"\.\s*tell_the_time\s*\(")
_ANSWERED = re.compile(r"\bsettled\s*\(")


def _marked(comment: str) -> bool:
    return comment_marked(comment, MARKER, " \t:-—#/*")


def _bodies(code: str) -> list[tuple[int, int]]:
    """The (start, end) offsets of every function body in comment- and literal-free Rust code."""
    return [(start, end) for start, end, _name in rust_function_bodies(code)]


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    if "tell_the_time" not in source:
        return []
    code, _literals, comments = rust_tokens(source)
    marked = {line for line, comment in comments.items() if _marked(comment)}
    rows = code.split("\n")
    preamble = rust_preamble(rows, comments, include_attributes=False)
    bodies = _bodies(code)
    found = []
    for told in _TOLD.finditer(code):
        containing = [body for body in bodies if body[0] < told.start() < body[1]]
        if not containing:
            continue
        start, end = max(containing)
        if _ANSWERED.search(code, told.end(), end):
            continue
        line = code.count("\n", 0, told.start()) + 1
        if not line_exempt(line, marked, preamble):
            found.append((f"{path}:{line}: {rows[line - 1].strip()}", RULE))
    return found


def scanned(paths: Iterable[str]) -> list[str]:
    """The Rust files of a listing, apart from vendored `third-party/` sources."""
    return [path for path in paths
            if path.endswith(".rs") and not path.startswith("third-party/") and "/third-party/" not in path]


_DRIVER = TreeCheckRule(
    scanned, analyze=rust_findings, unreadable="its footage times cannot be checked", parse_errors=(),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

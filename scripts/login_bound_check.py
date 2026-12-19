"""No login is ended by a clock a busy machine can run out: the check behind `make tree-check`.

A SeedDesk login waits for its broker, and the broker for its peers, with time limits. Each one measured in wall
time is crossed by a busy machine rather than by a hang: on a guest whose disk was starved a broker's probe of the
privileged service gave up after one second while socket activation was still starting the service, its supervisor
ended a broker that was still restoring its desktop after twenty seconds, and the login unit's own thirty-second
start bound ended the login while the next broker was seconds from ready. The repair
waits for the events themselves and judges what does not answer on the time the machine was free for it
(`src/bin/seeddeskctl/session/free_time.rs`, its root copy `root/spawner/free_time.rs`).

`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`), so a new bound fails every gate whatever its change makes pending.
`tests/vm/test_login_bound_check.py` tests it and holds the repository to it.

What it refuses
===============

* In the files that decide whether a login starts (`LOGIN_FILES`: the account's session supervisor, the console
  opener and its login waits, the display-manager route's preparer, the supervisor's start and the mount recipes
  both routes use, the privileged service's client, the display manager's session program asking its preparer), outside their test modules, a bare wall-clock
  deadline: `.deadline(`, `.within(`, `watchdog() +`, `ready_before(`, `recv_timeout(`, `connect_with_timeout(`,
  `set_read_timeout(…)` and `set_write_timeout(…)` with anything but `None`; a bound set on a connection for all
  its later calls or waits on it (`SO_RCVTIMEO`, `SO_SNDTIMEO`, and the name of `sd_bus_set_method_call_timeout`
  or `sd_bus_wait` where it is looked up, since those calls go through a pointer); a `poll`, `poll_ready`, `ppoll`
  or `epoll_wait` whose timeout is not `-1` or `0`; unless a comment carrying `login bound: <reason>` (a reason
  is required) stands on its line or in the comment lines directly above it. A blocking call with no timeout of
  its own (a pidfd or child wait without a deadline, a read on a stream without one) is no bound and passes.
* A systemd unit SeedDesk ships (`*.service` under `root/` or `src/bin/seeddeskctl/session/`) with `Type=notify`, or one of `LOGIN_UNITS`
  (the console login, the display-manager route's one-shot preparer), whose start may end on a clock: one without
  `TimeoutStartSec=infinity`, unless a comment carrying `start bound: <reason>` stands in it. Without the line
  systemd's default of 90 s applies.

What to do instead
==================

Wait for the event: the peer's answer, its end of the connection closing, its process ending (a pidfd). Where a
peer can neither answer nor end, judge it on free time (`FreeTime`, `Patience`), never on the wall. A bound that
decides nothing about a login's start (the grace of a logout's cleanup, a broker already being ended) says so with
the marker.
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
from tree_check_rule import TreeCheckRule, comment_marked, rust_closing_brace  # noqa: E402

MARKER = "login bound:"
UNIT_MARKER = "start bound:"
LOGIN_FILES = (
    "src/bin/seeddeskctl/session/account.rs",
    "root/spawner/console.rs",
    "root/spawner/login.rs",
    "crates/seeddesk-core/src/privileged_service.rs",
    "root/spawner/display_manager.rs",
    "root/spawner/spawn.rs",
    "root/spawner/mounts.rs",
    "crates/seeddesk-core/src/spawner.rs",
)
#: The units whose start is a login's start, whatever their type.
LOGIN_UNITS = ("seeddesk-login@.service", "system-seeddesk-login-preparer@.service")
RULE = ("a wall-clock deadline in the code that decides whether a login starts is crossed by a busy machine, not "
        "only by a hang: wait for the answer, the closed connection or the ended process, and judge what neither "
        "answers nor ends on free time (session/free_time.rs, root/spawner/free_time.rs); or say why this bound "
        f"decides no login's start with `// {MARKER} <reason>` on its line or the comment lines directly above it")
UNIT_RULE = ("a Type=notify unit's start bound is crossed by a busy machine: set TimeoutStartSec=infinity and let "
             "the start end on its events, or say why a clock may end it with a comment carrying "
             f"`# {UNIT_MARKER} <reason>`")

_BOUND = re.compile(r"\.\s*deadline\s*\(|\.\s*within\s*\(|\bwatchdog\s*\(\s*\)\s*\+|\bready_before\s*\("
                    r"|\brecv_timeout\s*\(|\bconnect_with_timeout\s*\(|\bset_(?:read|write)_timeout\s*\(\s*(?!None\b)"
                    r"|\bSO_(?:RCV|SND)TIMEO\b")
#: Functions looked up by name that bound every later call of a connection, or wait on it with a timeout: the
#: bound stands where the name is, since the calls go through a pointer.
BOUND_SYMBOLS = ("sd_bus_set_method_call_timeout", "sd_bus_wait")
#: The system calls, not a method of that name (`duty.poll(now)` polls a cleanup, not a descriptor) nor the
#: definition of one (`fn poll(&mut self, stream)` takes what arrived on a nonblocking stream and calls nothing).
_POLL = re.compile(r"(?<![.\w])(?<!\bfn )(?:poll|poll_ready|ppoll|epoll_wait)\s*\(")
#: Poll timeouts that bound nothing: wait for ever, or look without waiting.
_UNBOUNDED_POLL = ("-1", "0")
_TEST_MODULE = re.compile(r"#\[cfg\(test\)\]\s*mod\s+\w+\s*\{")


def _test_modules(code: str) -> list[tuple[int, int]]:
    return [(module.start(), rust_closing_brace(code, module.end() - 1)) for module in _TEST_MODULE.finditer(code)]


def _marked(comment: str, marker: str) -> bool:
    return comment_marked(comment, marker, " \t:-—#/*")


def _last_argument(code: str, opening: int) -> str:
    """The last top-level argument of the call whose `(` stands at `opening`."""
    depth, arguments, start = 0, [], opening + 1
    for end in range(opening, len(code)):
        if code[end] in "([{":
            depth += 1
        elif code[end] in ")]}":
            depth -= 1
            if depth == 0:
                arguments.append(code[start:end])
                break
        elif code[end] == "," and depth == 1:
            arguments.append(code[start:end])
            start = end + 1
    arguments = [" ".join(argument.split()) for argument in arguments]
    return next((argument for argument in reversed(arguments) if argument), "")


def _bounds(code: str, literals: list[tuple[int, str]]) -> list[int]:
    """The lines of every bound in `code` (literals blanked) and the named functions among `literals`."""
    positions = [bound.start() for bound in _BOUND.finditer(code)]
    for call in _POLL.finditer(code):
        argument = _last_argument(code, call.end() - 1)
        if argument and argument not in _UNBOUNDED_POLL:
            positions.append(call.start())
    tests = _test_modules(code)
    lines = {code.count("\n", 0, at) + 1 for at in positions if not any(start <= at <= end for start, end in tests)}
    test_lines = [(code.count("\n", 0, start) + 1, code.count("\n", 0, end) + 1) for start, end in tests]
    lines.update(line for line, text in literals
                 if text in BOUND_SYMBOLS and not any(start <= line <= end for start, end in test_lines))
    return sorted(lines)


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    code, literals, comments = rust_tokens(source)
    marked = {line for line, comment in comments.items() if _marked(comment, MARKER)}
    rows = code.split("\n")
    preamble = set()
    for line, comment in comments.items():
        preamble.update(range(line, line + comment.count("\n") + 1))
    found = []
    for line in _bounds(code, literals):
        # The marker stands on the bound's line, in the comment lines directly
        # above it, or above the first line of the statement it continues.
        exempt, above = line in marked, line - 1
        while not exempt and above >= 1:
            text = rows[above - 1].strip()
            if not text and above not in preamble:
                break
            if text and text.endswith((";", "{", "}")):
                break
            exempt, above = above in marked, above - 1
        if not exempt:
            found.append((f"{path}:{line}: {source.splitlines()[line - 1].strip()}", RULE))
    return found


def unit_findings(path: str, source: str) -> list[tuple[str, str]]:
    lines = [line.strip() for line in source.splitlines()]
    if "Type=notify" not in lines and not path.endswith(LOGIN_UNITS):
        return []
    if any(line.startswith("#") and _marked(line, UNIT_MARKER) for line in lines):
        return []
    bounds = [line for line in lines if line.startswith(("TimeoutStartSec=", "TimeoutSec="))]
    if bounds and all(line.split("=", 1)[1].strip() == "infinity" for line in bounds):
        return []
    return [(f"{path}: {', '.join(bounds) or 'no TimeoutStartSec (systemd default 90s)'}", UNIT_RULE)]


def _is_unit(path: str) -> bool:
    return path.endswith(".service") and path.startswith(("root/", "src/bin/seeddeskctl/"))


def scanned(paths: Iterable[str]) -> list[str]:
    """The login-deciding Rust files and the shipped units of a listing."""
    return [path for path in paths if path in LOGIN_FILES or _is_unit(path)]


_DRIVER = TreeCheckRule(
    scanned,
    analyze=lambda path, source: unit_findings(path, source) if _is_unit(path) else rust_findings(path, source),
    unreadable="its login bounds cannot be checked", parse_errors=(), namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())

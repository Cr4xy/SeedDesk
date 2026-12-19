#!/usr/bin/env python3
"""
Shared runtime for Mutator scripted first turns
(crates/seeddesk-mutator-backend/src/scripted_turn.rs), e.g. dependency_upgrade_turn.py and
rust_toolchain_upgrade_turn.py.
Stdout lines are shown directly to the reader, full command output goes to the log, and failures
emit the command, bounded tail, and log path.
"""

from __future__ import annotations

from collections import deque
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402


RESULT_SCHEMA = 1
UTC_TIMESTAMP = "%Y-%m-%dT%H:%M:%SZ"
MAX_OUTPUT_TAIL_BYTES = 16 * 1024
MAX_TAIL_LINES = 200
#: Max gate attempts (3): 1 is normal, 2 re-proves after committing build-written tracked files, and
#: 3 indicates a non-converging build that should fail rather than loop.
MAX_GATE_ATTEMPTS = 3
#: How much of every command's output the log keeps. The gate alone can print
#: a great deal, and a chat's checkout is not a place to let one file grow
#: without a bound.
MAX_LOG_BYTES = 64 * 1024 * 1024


class TurnFailure(RuntimeError):

    def __init__(self, step: str, command: str, detail: str) -> None:
        super().__init__(f"{step}: {detail}")
        self.step = step
        self.command = command
        self.detail = detail


class Log:

    def __init__(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        self.path = path
        self._stream = path.open("a", encoding="utf-8", errors="replace")
        self._written = 0
        self._full = False
        self.tail: deque[str] = deque(maxlen=MAX_TAIL_LINES)

    def write(self, text: str) -> None:
        self.tail.extend(text.splitlines(keepends=True))
        if self._full:
            return
        self._written += len(text)
        if self._written > MAX_LOG_BYTES:
            self._full = True
            text = (
                f"\n[This log reached its {MAX_LOG_BYTES}-byte limit. The rest of "
                "what these commands printed was not kept.]\n"
            )
        self._stream.write(text)
        self._stream.flush()

    def flush(self) -> None:
        self._stream.flush()

    def close(self) -> None:
        self._stream.close()


def say(text: str) -> None:

    print(text, flush=True)


def describe(command: list[str]) -> str:
    return " ".join(command)


def run(
    log: Log,
    step: str,
    command: list[str],
    *,
    cwd: Path,
    environment: dict[str, str] | None = None,
    keep_stdout: bool = True,
) -> None:
    """Runs a command and logs its output; set keep_stdout=False for noisy machine output (e.g.
    cargo metadata printing MBs per lockfile) so only diagnostics hit the log and failure tail.
    """

    described = describe(command)
    log.write(f"\n$ {described}\n")
    tail: deque[str] = deque(maxlen=MAX_TAIL_LINES)
    try:
        process = subprocess.Popen(
            command,
            cwd=str(cwd),
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if keep_stdout else subprocess.DEVNULL,
            stderr=subprocess.STDOUT if keep_stdout else subprocess.PIPE,
            text=True,
            errors="replace",
        )
    except OSError as error:
        raise TurnFailure(step, described, f"the command could not be started: {error}")
    output = process.stdout if keep_stdout else process.stderr
    assert output is not None
    with output:
        for line in output:
            log.write(line)
            tail.append(line)
    status = process.wait()
    if status != 0:
        raise TurnFailure(step, described, bounded_tail(tail))


def bounded_tail(lines: "deque[str] | list[str]") -> str:
    text = "".join(lines)
    encoded = text.encode("utf-8", "replace")
    if len(encoded) <= MAX_OUTPUT_TAIL_BYTES:
        return text
    return encoded[-MAX_OUTPUT_TAIL_BYTES:].decode("utf-8", "replace")


# Prevent native Git from detaching background maintenance or auto-GC after
# scripted repository operations, matching the sandbox Git adapter.
GIT_DEFAULTS = ("-c", "gc.auto=0", "-c", "maintenance.auto=false")


def git(root: Path, *arguments: str) -> str:
    completed = subprocess.run(
        ["/usr/bin/git", *GIT_DEFAULTS, "-C", str(root), *arguments],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        raise TurnFailure(
            "reading this chat's checkout",
            describe(["git", *arguments]),
            (completed.stdout + completed.stderr).strip(),
        )
    return completed.stdout


def worktree_is_clean(root: Path) -> bool:
    return not git(root, "status", "--porcelain").strip()


def changed_paths(root: Path) -> list[str]:
    paths = []
    for line in git(root, "status", "--porcelain", "-z", "--untracked-files=all").split("\0"):
        if len(line) > 3:
            paths.append(line[3:])
    return sorted(paths)


def commit_everything(log: Log, root: Path, step: str, message: str) -> str:
    run(log, step, ["/usr/bin/git", *GIT_DEFAULTS, "add", "-A"], cwd=root)
    descriptor, temporary = tempfile.mkstemp(prefix=".scripted-turn-message-")
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            stream.write(message)
        run(log, step, ["/usr/bin/git", *GIT_DEFAULTS, "commit", "--file", temporary], cwd=root)
    finally:
        Path(temporary).unlink(missing_ok=True)
    return git(root, "rev-parse", "HEAD").strip()


def run_the_gate(log: Log, root: Path, generated_message: str, commits: list[str]) -> None:

    for attempt in range(1, MAX_GATE_ATTEMPTS + 1):
        say(
            "Running the authoritative build and test gate on that commit. It "
            "reports each phase in this chat as it reaches it, and it takes as "
            "long as it takes."
        )
        run(log, "running the authoritative build and test gate", ["make", "check"], cwd=root)
        if worktree_is_clean(root):
            say("The gate passed and left this checkout clean.")
            return
        if attempt == MAX_GATE_ATTEMPTS:
            raise TurnFailure(
                "running the authoritative build and test gate",
                "make check",
                "the build keeps writing tracked files, so no clean commit ever "
                f"passed it: {', '.join(changed_paths(root))}",
            )
        say(
            "The build wrote tracked files. Committing exactly those and "
            "running the gate again on the result."
        )
        commits.append(commit_everything(log, root, "committing what the build wrote", generated_message))


def write_result(path: Path, document: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    document = dict(document)
    document["schema"] = RESULT_SCHEMA
    document["finished_at"] = datetime.now(timezone.utc).strftime(UTC_TIMESTAMP)
    atomic_file.write_text(path, json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")

#!/usr/bin/env python3
"""Bounded failure excerpts, independent of a log's final tail.

    python3 scripts/test_failure_diagnostics.py OUTPUT_LOG [--job JOB]

Reads a snapshot of a completed or still-growing log. This is evidence only:
no test is run, no verdict is inferred, and no acceptance proof is written.
Extracts Rust test panics, compiler/Clippy/C++ errors, Python test failures,
the last failing `make` step with its preceding diagnostic lines and report
paths, and empty Rust test selections labelled separately from executed test
failures, collapsing duplicate excerpts. The gate uses the same incremental
reader while a job runs and at failure, with bounds sized for a parked chat's
wake. A failed ad-hoc job (`make focused`) feeds it the job's complete log
window by window, with bounds that admit every failure
(`sdscheduler_client.print_failed_job_evidence`).
"""

from __future__ import annotations

import argparse
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path
import os
import re

# Bounds apply to encoded output, not characters. Long assertion arrays keep
# both ends of each line, so trailing newlines and suffix differences survive.
LINE_BYTES = 640
DETAIL_HEAD_BYTES = 1024
DETAIL_TAIL_BYTES = 768
MAX_FAILURES = 8
MAX_EMPTY_TARGETS = 64
RECENT_MAKE_LINES = 10
SUMMARY_BYTES = 8 * 1024
WAKE_BUDGET_RESERVE = 256
READ_BYTES = 256 * 1024
BEGIN = "Failed test diagnostic: "
END = "End of failed test diagnostic."
TRUNCATED = "[diagnostics truncated; read the complete log]"
MAKE_FAILURE_PREFIX = "failing make step: "
EMPTY_SELECTION_LABEL = "empty Rust test selection (no tests executed)"
RUST_EMPTY_SELECTION = "The Rust job executed no test"
ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
RUST_RESULT = re.compile(r"^test (.+?) \.\.\. (FAILED|ok|ignored)(?:\b.*)?$")
# A result line `--nocapture` or another process's uncaptured output broke in
# two: its verdict follows on a later line of its own.
RUST_RESULT_START = re.compile(r"^test (.+?) \.\.\. (?!(?:FAILED|ok|ignored)\b)(.*)$")
RUST_VERDICT = re.compile(r"^(FAILED|ok|ignored)$")
RUST_BLOCK = re.compile(r"^---- (.+?) (?:stdout|stderr) ----$")
PYTHON_BLOCK = re.compile(r"^(?:FAIL|ERROR): (.+)$")
RUSTC_ERROR = re.compile(r"^error(?:\[(E\d+)\])?: (.+)$")
CARGO_RUNNING = re.compile(r"^\s*Running (.+?)(?:\s+\(.+\))?$")
CARGO_TEST_FAILED_RERUN = re.compile(r"^test failed, to rerun pass `(.+)`$")
CARGO_TARGETS_FAILED = re.compile(r"^\d+ targets? failed:?$")
CARGO_BUILD_PROGRESS = re.compile(
    r"^\s*(?:Compiling|Checking|Finished|Fresh|Dirty|Updating|Locking|Doc-tests)\b"
)
MAKE_ERROR = re.compile(r"^make(?:\[\d+\])?: \*\*\* (.+)$")
MAKE_DIRECTORY = re.compile(r"^make(?:\[\d+\])?: (?:Entering|Leaving) directory\b")
RUSTFMT_DIFF = re.compile(r"^Diff in (.+?) at line (\d+):$")
CPP_ERROR = re.compile(r"^(.+?:\d+(?::\d+)?): (?:fatal )?error: (.+)$")
CPP_FAIL = re.compile(r"^\[FAIL\] (.+)$")
RUSTC_SUMMARY_ERRORS = (
    "could not compile ",
    "aborting due to ",
    "test failed",
    "build failed",
    "process didn't exit successfully",
)


def clip(text: str, budget: int) -> str:
    raw = text.encode("utf-8", "replace")
    if len(raw) <= budget:
        return text
    marker = b" ... [line truncated] ... "
    half = (budget - len(marker)) // 2
    return (raw[:half].decode("utf-8", "ignore") + marker.decode()
            + raw[-half:].decode("utf-8", "ignore"))


@dataclass
class Failure:
    name: str
    python: bool = False
    compiler: bool = False
    anchored: bool = False
    from_broken_result: bool = False
    head: list[str] = field(default_factory=list)
    tail: deque[str] = field(default_factory=deque)
    head_bytes: int = 0
    tail_bytes: int = 0
    truncated: bool = False
    occurrences: int = 1

    def append(self, line: str, shortened: bool) -> None:
        # Native Rust failures may print a large diagnostic preamble before
        # their panic. Keep the location and cause ahead of that preamble.
        if not self.python and not self.anchored and ("panicked at " in line or line.startswith("The test")):
            self.truncated |= bool(self.head or self.tail)
            self.head.clear()
            self.tail.clear()
            self.head_bytes = self.tail_bytes = 0
            self.anchored = True
        self.truncated |= shortened
        size = len(line.encode("utf-8")) + 1
        if self.head_bytes + size <= DETAIL_HEAD_BYTES and not self.tail:
            self.head.append(line)
            self.head_bytes += size
        else:
            self.tail.append(line)
            self.tail_bytes += size
            while self.tail_bytes > DETAIL_TAIL_BYTES and self.tail:
                self.tail_bytes -= len(self.tail.popleft().encode("utf-8")) + 1
                self.truncated = True

    @classmethod
    def from_tail_lines(cls, name: str, items: list[tuple[str, bool]], budget: int) -> "Failure":
        """Keep the lines closest to a closing error within `budget` bytes, in order."""
        failure = cls(name)
        kept: list[str] = []
        used = 0
        for line, _shortened in reversed(items):
            size = len(line.encode("utf-8")) + 1
            if kept and used + size > budget:
                break
            kept.append(line)
            used += size
        kept.reverse()
        failure.head = kept
        failure.head_bytes = used
        return failure

    def _base_lines(self) -> list[str]:
        return self.head + ([TRUNCATED] if self.truncated else []) + list(self.tail)

    def lines(self) -> list[str]:
        lines = self._base_lines()
        if self.occurrences > 1:
            lines.append(f"(repeated {self.occurrences} times)")
        return lines

    def signature(self) -> tuple[str, tuple[str, ...]]:
        return self.name, tuple(self._base_lines())


class FailureLog:
    """Read only new bytes up to a pinned length (never chasing a growing writer), bounding memory
    even for one giant line. Live reads keep an unfinished trailing line pending; final snapshots
    include it.
    """

    def __init__(self, path: Path, *, max_failures: int = MAX_FAILURES):
        self.path = path
        self.max_failures = max_failures
        self.offset = 0
        self.identity: tuple[int, int] | None = None
        self.failures: list[Failure] = []
        self.active: Failure | None = None
        self.line_head = bytearray()
        self.line_tail = bytearray()
        self.line_bytes = 0
        self.omitted = 0
        self.unavailable: str | None = None
        self.broken_result: Failure | None = None
        self.awaiting_caused_by = False
        self.current_cargo_target: str | None = None
        self.pending_empty_selection: tuple[str, str | None] | None = None
        self.empty_selections: dict[str, int] = {}
        self.empty_selection_overflow = 0
        self.empty_selection_total = 0
        self.empty_selection_message: str | None = None
        self.skip_caused_by = False
        self.in_suppressed_targets_failed = False
        self.recent_lines: deque[tuple[str, bool]] = deque(maxlen=RECENT_MAKE_LINES)
        self.last_make_failure: Failure | None = None

    def start(self, name: str, *, python: bool = False, compiler: bool = False) -> None:
        self._close_active()
        self.active = Failure(clip(name, LINE_BYTES), python=python, compiler=compiler)

    def _close_active(self) -> None:
        self.awaiting_caused_by = False
        active = self.active
        if active is None:
            return
        self.active = None
        if not active.head and not active.tail:
            return
        signature = active.signature()
        for existing in self.failures:
            if existing is not active and existing.signature() == signature:
                existing.occurrences += active.occurrences
                if any(failure is active for failure in self.failures):
                    self.failures = [failure for failure in self.failures if failure is not active]
                return
        if not any(failure is active for failure in self.failures):
            if len(self.failures) < self.max_failures:
                self.failures.append(active)
            else:
                self.omitted += 1

    def _record_line(self, line: str, shortened: bool) -> None:
        assert self.active is not None
        self.active.append(line, shortened)
        if not self.active.from_broken_result:
            # A captured `---- name stdout ----` block supersedes stray output
            # collected before a split `FAILED` verdict for the same test.
            self.failures = [
                failure for failure in self.failures
                if not (failure is not self.active and failure.from_broken_result
                        and failure.name == self.active.name)
            ]
        if not any(self.active is failure for failure in self.failures):
            if len(self.failures) < self.max_failures:
                self.failures.append(self.active)

    def _promote_broken(self, failure: Failure) -> None:
        self._close_active()
        if failure.head or failure.tail:
            self.active = failure
            if len(self.failures) < self.max_failures:
                self.failures.append(self.active)
        else:
            self.active = Failure(failure.name)

    def _flush_pending_empty(self, target: str | None = None) -> None:
        if self.pending_empty_selection is None:
            return
        message, fallback = self.pending_empty_selection
        self.pending_empty_selection = None
        if self.empty_selection_message is None:
            self.empty_selection_message = message
        self.empty_selection_total += 1
        label = clip(target or fallback or "unspecified target", LINE_BYTES)
        if label in self.empty_selections:
            self.empty_selections[label] += 1
        elif len(self.empty_selections) < MAX_EMPTY_TARGETS:
            self.empty_selections[label] = 1
        else:
            self.empty_selection_overflow += 1

    def _remember_recent(self, line: str, shortened: bool) -> None:
        if not line.strip():
            return
        if line.startswith(("SEEDDESK_FOCUSED_SOURCE ", "Compiler cache evidence:",
                            "Dependency cache:", "test result:", "running ", "Ran ")):
            return
        if MAKE_DIRECTORY.match(line) or CARGO_RUNNING.match(line) or CARGO_BUILD_PROGRESS.match(line):
            return
        result = RUST_RESULT.match(line)
        if result and result[2] != "FAILED":
            return
        self.recent_lines.append((line, shortened))

    def accept(self, text: str, shortened: bool = False) -> None:
        line = ANSI.sub("", text.rstrip("\r\n"))
        if self.in_suppressed_targets_failed:
            if line.startswith((" ", "\t")) and "`" in line:
                return
            self.in_suppressed_targets_failed = False
        if self.skip_caused_by:
            if not line.strip() or line == "Caused by:":
                return
            if line.startswith((" ", "\t")) and "process didn't exit successfully:" in line:
                self.skip_caused_by = False
                return
            self.skip_caused_by = False
        if self.pending_empty_selection is not None:
            if not line.strip():
                return
            rustc_empty = RUSTC_ERROR.match(line)
            if rustc_empty and not rustc_empty[1]:
                rerun = CARGO_TEST_FAILED_RERUN.match(rustc_empty[2])
                if rerun:
                    self._flush_pending_empty(rerun[1])
                    self.skip_caused_by = True
                    return
                if rustc_empty[2].startswith("test failed"):
                    self._flush_pending_empty()
                    self.skip_caused_by = True
                    return
            self._flush_pending_empty()

        running_target = CARGO_RUNNING.match(line)
        if running_target:
            self._close_active()
            self.broken_result = None
            self.current_cargo_target = running_target[1].strip()
            return
        if line.startswith(RUST_EMPTY_SELECTION):
            self._close_active()
            self.broken_result = None
            self.pending_empty_selection = (line, self.current_cargo_target)
            return
        make_error = MAKE_ERROR.match(line)
        if make_error:
            self._close_active()
            self.broken_result = None
            items = [*self.recent_lines, (line, shortened)]
            self.last_make_failure = Failure.from_tail_lines(
                clip(MAKE_FAILURE_PREFIX + make_error[1], LINE_BYTES),
                items,
                DETAIL_HEAD_BYTES + DETAIL_TAIL_BYTES,
            )
            self.recent_lines.append((line, shortened))
            return

        result = RUST_RESULT.match(line)
        block = RUST_BLOCK.match(line)
        python = PYTHON_BLOCK.match(line)
        rustc = RUSTC_ERROR.match(line)
        rustfmt = RUSTFMT_DIFF.match(line)
        cpp_err = CPP_ERROR.match(line)
        cpp_fail = CPP_FAIL.match(line)
        broken = None if result else RUST_RESULT_START.match(line)
        verdict = RUST_VERDICT.match(line) if self.broken_result is not None else None
        pending_broken = self.broken_result
        if result or broken or block:
            self.broken_result = None
        if result:
            if (result[2] == "FAILED" and pending_broken is not None
                    and pending_broken.name == clip(result[1], LINE_BYTES)
                    and (pending_broken.head or pending_broken.tail)):
                self._promote_broken(pending_broken)
                self._remember_recent(line, shortened)
            else:
                self._close_active()
                if result[2] == "FAILED":
                    self.start(result[1])
                    self._remember_recent(line, shortened)
        elif broken:
            self._close_active()
            self.broken_result = Failure(clip(broken[1], LINE_BYTES), from_broken_result=True)
            if broken[2].strip():
                self.broken_result.append(broken[2], shortened)
                self._remember_recent(broken[2], shortened)
        elif verdict:
            pending, self.broken_result = self.broken_result, None
            assert pending is not None
            if verdict[1] == "FAILED":
                self._promote_broken(pending)
                self._remember_recent(line, shortened)
            else:
                self._close_active()
        elif block:
            self.start(block[1])
        elif python:
            self.start(python[1], python=True)
            self._remember_recent(line, shortened)
        elif rustc:
            targets_summary = not rustc[1] and CARGO_TARGETS_FAILED.match(rustc[2]) is not None
            summary_only = targets_summary or any(rustc[2].startswith(prefix) for prefix in RUSTC_SUMMARY_ERRORS)
            if targets_summary and (self.failures or self.empty_selections):
                self._close_active()
                self.in_suppressed_targets_failed = True
            elif summary_only and self.failures:
                self._close_active()
                if rustc[2].startswith("test failed"):
                    self.skip_caused_by = True
            else:
                label = f"rustc {rustc[1]}: {rustc[2]}" if rustc[1] else f"error: {rustc[2]}"
                self.start(label, compiler=True)
                self._record_line(line, shortened)
                self._remember_recent(line, shortened)
        elif rustfmt:
            self.start(f"rustfmt diff: {rustfmt[1]}:{rustfmt[2]}", compiler=True)
            self._record_line(line, shortened)
            self._remember_recent(line, shortened)
        elif cpp_fail:
            self.start(cpp_fail[1], compiler=True)
            self._record_line(line, shortened)
            self._close_active()
            self._remember_recent(line, shortened)
        elif cpp_err:
            self.start(f"{cpp_err[1]}: {cpp_err[2]}", compiler=True)
            self._record_line(line, shortened)
            self._remember_recent(line, shortened)
        elif line == "failures:" or line.startswith(("test result:", "Ran ", "running ", "Compiler cache evidence:", "Dependency cache:")):
            self._close_active()
            if not line.startswith("running "):
                self.broken_result = None
        elif self.active is not None:
            if self.active.compiler:
                if self.awaiting_caused_by:
                    if not line.strip():
                        pass
                    elif line == "Caused by:" or line.startswith("Caused by:"):
                        # Cargo separates `error: ...` from `Caused by:` with a blank line.
                        self.awaiting_caused_by = False
                        self._record_line(line, shortened)
                        self._remember_recent(line, shortened)
                    else:
                        self._close_active()
                        self._remember_recent(line, shortened)
                elif not line.strip():
                    self.awaiting_caused_by = True
                elif line.startswith(("warning:", "For more information about", "Some errors have detailed")):
                    self._close_active()
                else:
                    self._record_line(line, shortened)
                    self._remember_recent(line, shortened)
            elif self.active.python and (line.startswith("=" * 20) or line.startswith("FAILED (") or line == "OK"):
                self._close_active()
            elif line.strip() and not line.startswith("-" * 20):
                self._record_line(line, shortened)
                self._remember_recent(line, shortened)
        elif self.broken_result is not None:
            if line.strip() and not line.startswith("-" * 20):
                self.broken_result.append(line, shortened)
            self._remember_recent(line, shortened)
        else:
            self._remember_recent(line, shortened)

    @classmethod
    def from_text(cls, text: str, path: Path) -> "FailureLog":
        reader = cls(path)
        raw = text.encode("utf-8", "replace")
        parts = raw.split(b"\n")
        for part in parts[:-1]:
            reader.part(part)
            reader.end_line()
        if parts[-1]:
            reader.part(parts[-1])
            reader.end_line()
        reader.finish()
        return reader

    def part(self, raw: bytes) -> None:
        self.line_bytes += len(raw)
        room = LINE_BYTES // 2 - len(self.line_head)
        self.line_head.extend(raw[:max(0, room)])
        self.line_tail.extend(raw[max(0, room):])
        del self.line_tail[:max(0, len(self.line_tail) - LINE_BYTES // 2)]

    def end_line(self) -> None:
        shortened = self.line_bytes > LINE_BYTES
        if shortened:
            marker = b" ... [line truncated] ... "
            half = (LINE_BYTES - len(marker)) // 2
            raw = bytes(self.line_head[:half]) + marker + bytes(self.line_tail[-half:])
        else:
            raw = bytes(self.line_head) + bytes(self.line_tail)
        self.accept(raw.decode("utf-8", "replace"), shortened)
        self.line_head.clear()
        self.line_tail.clear()
        self.line_bytes = 0

    def read(self, *, final: bool = False) -> None:
        try:
            with self.path.open("rb") as stream:
                stat = os.fstat(stream.fileno())
                identity = (stat.st_dev, stat.st_ino)
                end = stream.seek(0, 2)
                if self.identity not in (None, identity) or end < self.offset:
                    # A replaced/truncated log is a new evidence source.
                    self.__init__(self.path, max_failures=self.max_failures)
                self.identity = identity
                stream.seek(self.offset)
                remaining = end - self.offset if final else min(end - self.offset, READ_BYTES)
                while remaining:
                    chunk = stream.read(min(remaining, 64 * 1024))
                    if not chunk:
                        break
                    self.offset += len(chunk)
                    remaining -= len(chunk)
                    self.feed(chunk)
                if final:
                    self.finish()
                self.unavailable = None
        except OSError as error:
            self.unavailable = str(error)

    def feed(self, chunk: bytes) -> None:
        """Accept the log's next bytes, wherever they split its lines."""
        parts = chunk.split(b"\n")
        for part in parts[:-1]:
            self.part(part)
            self.end_line()
        self.part(parts[-1])

    def finish(self) -> None:
        """End the log: an unfinished last line is a line too."""
        if self.line_bytes:
            self.end_line()
        self._close_active()
        self._flush_pending_empty()

    def _format_block(self, failure: Failure, job: str) -> str:
        return "\n".join([
            BEGIN + clip(failure.name, LINE_BYTES) + " [" + clip(job, 240) + "]",
            "Complete test log: " + str(self.path),
            *("    " + line for line in failure.lines()),
            END,
        ])

    def _empty_selection_failure(self) -> Failure | None:
        counts = dict(self.empty_selections)
        overflow = self.empty_selection_overflow
        total = self.empty_selection_total
        message = self.empty_selection_message
        if self.pending_empty_selection is not None:
            pending_message, fallback = self.pending_empty_selection
            if message is None:
                message = pending_message
            total += 1
            label = clip(fallback or "unspecified target", LINE_BYTES)
            if label in counts:
                counts[label] += 1
            elif len(counts) < MAX_EMPTY_TARGETS:
                counts[label] = 1
            else:
                overflow += 1
        if not total:
            return None
        failure = Failure(EMPTY_SELECTION_LABEL)
        failure.append(message or RUST_EMPTY_SELECTION, False)
        noun = "target" if len(counts) == 1 and overflow == 0 else "targets"
        failure.append(
            f"Note: no Rust tests ran in the listed {noun}; this is an empty selection, not an executed test failure.",
            False,
        )
        formatted = [f"{target} (x{count})" if count > 1 else target for target, count in counts.items()]
        if overflow:
            formatted.append(f"+{overflow} more")
        if len(counts) == 1 and overflow == 0 and total == 1:
            summary = f"Empty target: {formatted[0]}"
        else:
            distinct = len(counts) + overflow
            summary = f"Empty targets ({distinct} distinct, {total} total): " + ", ".join(formatted)
        failure.append(clip(summary, LINE_BYTES), len(summary.encode("utf-8")) > LINE_BYTES)
        return failure

    def blocks(self, job: str, *, summary_bytes: int = SUMMARY_BYTES) -> list[str]:
        blocks: list[str] = []
        used = 0
        omitted = self.omitted
        real_failures = [failure for failure in self.failures if failure.head or failure.tail]
        make_block = (
            self._format_block(self.last_make_failure, job)
            if self.last_make_failure is not None else None
        )
        empty_failure = self._empty_selection_failure()
        empty_block = self._format_block(empty_failure, job) if empty_failure is not None else None

        make_bytes = len(make_block.encode("utf-8")) if make_block is not None else 0
        # Keep the last failing make step inside the parked wake's 8 KiB budget
        # even when an ad-hoc caller passes a larger summary_bytes and earlier
        # Cargo errors exceed 8 KiB.
        wake_limit = min(summary_bytes, SUMMARY_BYTES)
        make_emitted = make_block is None
        real_budget = max(0, summary_bytes - make_bytes)
        before_make_budget = max(0, wake_limit - WAKE_BUDGET_RESERVE - make_bytes)

        for failure in real_failures:
            block = self._format_block(failure, job)
            size = len(block.encode("utf-8"))
            if not make_emitted and make_block is not None and used + size > before_make_budget:
                if used + make_bytes <= summary_bytes or not blocks:
                    blocks.append(make_block)
                    used += make_bytes
                    make_emitted = True
            limit = summary_bytes if make_emitted else real_budget
            if used + size > limit:
                omitted += 1
                continue
            used += size
            blocks.append(block)

        if not make_emitted and make_block is not None:
            if used + make_bytes <= summary_bytes or not blocks:
                blocks.append(make_block)
                used += make_bytes
            else:
                omitted += 1

        if empty_block is not None:
            empty_bytes = len(empty_block.encode("utf-8"))
            if used + empty_bytes <= summary_bytes or not blocks:
                blocks.append(empty_block)
                used += empty_bytes
            else:
                omitted += 1

        if omitted:
            blocks.append(f"{TRUNCATED}: {omitted} additional failure blocks; complete log: {self.path}")
        return blocks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--job", default="job")
    args = parser.parse_args()
    reader = FailureLog(args.log)
    reader.read(final=True)
    if reader.unavailable:
        print(f"Could not read {args.log}: {reader.unavailable}")
        return 1
    blocks = reader.blocks(args.job)
    print("\n".join(blocks) if blocks else f"No failure diagnostic observed in {args.log}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

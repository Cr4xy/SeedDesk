"""Bounded, content-free causal tracing for ordinary VM diagnostics."""

from __future__ import annotations

from collections import deque
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, replace
from enum import Enum
import dis
import hashlib
import json
import os
from pathlib import Path
import re
import threading
import time
from types import CodeType, FrameType
from typing import TYPE_CHECKING
import atomic_file

if TYPE_CHECKING:
    from .scenario_graph import VmExecutionPlan


MAX_ACTION_LEDGER_ENTRIES = 256
# Consecutive identical boundaries fold into one counted row and repeating cycles up to 16 runs fold
# into their first iteration so polling loops consume only one iteration's rows instead of evicting
# prior steps from the ring.
MAX_FOLDED_CYCLE_RUNS = 16
# One fixed slot of the on-disk progress ring. A folded row whose three
# identities are each at their 256-character bound encodes to about 1100 bytes.
PROGRESS_ROW_BYTES = 2048
MAX_FAILURE_SUMMARY_ACTIONS = 12
# Bounds protect against exceptions carrying huge payloads (e.g., full inventories) while normal
# checks fit in a few lines; any truncation must be explicitly noted.
MAX_FAILURE_SUMMARY_REPORT_LINES = 8
MAX_FAILURE_SUMMARY_REPORT_COLUMNS = 2000
MAX_FAILURE_DETAIL_BYTES = 64 * 1024
MAX_FAILURE_DETAIL_PART_BYTES = 8 * 1024
MAX_FAILURE_DETAIL_EXCEPTIONS = 16
MAX_FAILURE_DETAIL_NOTES = 64
TRACE_LEAF = "causal-trace.jsonl"
SUMMARY_LEAF = "failure-summary.txt"
DETAIL_LEAF = "failure-details.txt"
GUEST_KERNEL_LEAF = "kernel.txt"
# The provisioned image's kernel ticks this often; RCU counts in its ticks.
GUEST_KERNEL_HZ = 1000
GUEST_JOURNAL_LEAF = "journal-recent.txt"
MAX_GUEST_KERNEL_BYTES = 4 * 1024 * 1024
_RCU_STARVED = re.compile(r"rcu_\w+ kthread starved for (\d+) jiffies")
_JOURNAL_TIME = re.compile(r"^\w{3} +\d+ (\d\d):(\d\d):(\d\d(?:\.\d+)?) ")
_SERVICE_WATCHDOG = re.compile(r"seeddesk\.service: Watchdog timeout \(limit (\d+)s\)")
_FIXED_IDENTITY = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,255}\Z")
_FRAME_ID = re.compile(r"frame-[0-9]{4,}\Z")


def vm_failure_detail(error: BaseException, *, include_type: bool = True) -> str:
    """Retain declared error text and chaining, never traceback frames or locals."""
    omitted = "\n… further failure details omitted (byte limit reached)\n"
    remaining = MAX_FAILURE_DETAIL_BYTES - len(omitted.encode("utf-8"))
    parts: list[str] = []
    exhausted = False

    def append(label: str, value: object) -> bool:
        nonlocal remaining, exhausted
        try:
            text = str(value)
        except BaseException:
            text = "<failure text unavailable>"
        # Bound each declared message before joining it with labels. A large
        # primary message must leave room for the cleanup notes beneath it.
        encoded = text[:MAX_FAILURE_DETAIL_PART_BYTES + 1].encode("utf-8", "replace")
        if len(text) > MAX_FAILURE_DETAIL_PART_BYTES or len(encoded) > MAX_FAILURE_DETAIL_PART_BYTES:
            text = encoded[:MAX_FAILURE_DETAIL_PART_BYTES].decode("utf-8", "ignore")
            text += "\n… this failure text was truncated"
        else:
            text = encoded.decode("utf-8")
        encoded = (label + text + "\n").encode("utf-8")
        if len(encoded) > remaining:
            parts.append(encoded[:remaining].decode("utf-8", "ignore"))
            exhausted = True
            return False
        parts.append(encoded.decode("utf-8"))
        remaining -= len(encoded)
        return True

    seen: set[int] = set()
    current: BaseException | None = error
    relationship = ""
    for index in range(MAX_FAILURE_DETAIL_EXCEPTIONS):
        if current is None:
            break
        if id(current) in seen:
            append("", "… exception chain cycle omitted")
            break
        seen.add(id(current))
        kind = type(current).__name__[:256]
        label = relationship + (kind + ": " if include_type or index > 0 else "")
        if not append(label, current):
            break
        notes = getattr(current, "__notes__", ())
        if isinstance(notes, (list, tuple)):
            for note in notes[:MAX_FAILURE_DETAIL_NOTES]:
                if not append("Note: ", note if isinstance(note, str) else "<invalid failure note>"):
                    break
            if not exhausted and len(notes) > MAX_FAILURE_DETAIL_NOTES:
                append("", "… further failure notes omitted (note limit reached)")
        elif notes is not None:
            append("Note: ", "<failure notes unavailable>")
        if exhausted:
            break
        if current.__cause__ is not None:
            current = current.__cause__
            relationship = "Caused by: "
        elif not current.__suppress_context__:
            current = current.__context__
            relationship = "During handling of: "
        else:
            current = None
    else:
        if current is not None:
            append("", "… further exception chain omitted (depth limit reached)")
    if exhausted:
        parts.append(omitted)
    return "".join(parts)


class ActionKind(str, Enum):
    CASE = "case"
    HELPER = "helper"
    QMP_SEND = "qmp_send"
    INPUT_ACKNOWLEDGEMENT = "input_acknowledgement"
    JOURNAL_OBSERVATION = "journal_observation"
    STATE_OBSERVATION = "state_observation"
    DEADLINE = "deadline"
    CANCELLATION = "cancellation"
    ARTIFACT_FRAME = "artifact_frame"


class ActionOutcome(str, Enum):
    COMPLETED = "completed"
    ACKNOWLEDGED = "acknowledged"
    OBSERVED = "observed"
    MATCHED = "matched"
    READY = "ready"
    ELAPSED = "elapsed"
    REFUSED = "refused"
    UNAVAILABLE = "unavailable"
    DEADLINE = "deadline"
    CANCELLED = "cancelled"
    FAILED = "failed"


class ActionDeadline(RuntimeError):
    """An observation reached its deadline without matching its predicate."""


@dataclass(frozen=True)
class ActionIdentity:
    case_id: str
    helper_id: str
    call_site_id: str

    def __post_init__(self) -> None:
        if any(
            not isinstance(value, str) or not _FIXED_IDENTITY.fullmatch(value)
            for value in (self.case_id, self.helper_id, self.call_site_id)
        ):
            raise ValueError("action identities must be fixed content-free tokens")


_DEFAULT_IDENTITY = ActionIdentity("runner", "runner", "runner")
_ACTIVE_LEDGER: ContextVar[ActionLedger | None] = ContextVar(
    "seeddesk_vm_action_ledger", default=None
)
_ACTIVE_IDENTITY: ContextVar[ActionIdentity] = ContextVar(
    "seeddesk_vm_action_identity", default=_DEFAULT_IDENTITY
)
_PROGRESS_PHASE: ContextVar[str | None] = ContextVar("seeddesk_vm_progress_phase", default=None)
_PROGRESS_CURRENT: ContextVar["_Progress | None"] = ContextVar("seeddesk_vm_progress_current", default=None)
# Observation cadence only: this never changes a wait, sleep or deadline.
PROGRESS_INTERVAL_SECONDS = 30.0


class _Progress:
    """Sparse ordinary-log evidence, independent of the finite causal ring."""

    def __init__(self, label, *, kind, clock, expires):
        self.enabled = active_ledger() is not None
        self.label = label if type(label) is str and _FIXED_IDENTITY.fullmatch(label) else "unlabelled"
        self.kind = kind
        self.clock = clock
        self.expires = expires
        self.identity = active_identity()
        self.phase = _PROGRESS_PHASE.get()
        self.sample = None
        self.started = 0.0
        if self.enabled:
            try:
                self.started = clock()
            except Exception:
                self.enabled = False
        self.next_report = self.started + PROGRESS_INTERVAL_SECONDS
        self.budget = None if expires is None else max(0.0, expires - self.started)

    def emit(self, event, error=None, *, now=None):
        if not self.enabled:
            return
        try:
            now = self.clock() if now is None else now
            record = dict(kind=self.kind, event=event, label=self.label, phase=self.phase,
                          case=self.identity.case_id, call_site=self.identity.call_site_id,
                          elapsed_s=round(max(0.0, now - self.started), 3),
                          budget_s=None if self.budget is None else round(self.budget, 3),
                          remaining_s=None if self.expires is None else round(max(0.0, self.expires - now), 3),
                          deadline_monotonic_s=self.expires)
            if self.sample is not None:
                record["observed"] = self.sample
            if error is not None:
                # Exception text can contain commands, paths or guest content.
                record["error_type"] = type(error).__name__[:128]
            print("VM progress " + json.dumps(record, ensure_ascii=True, separators=(",", ":")), flush=True)
        except Exception:
            # Broken diagnostic output must not change a result or mask its cause.
            pass

    def waiting(self):
        if self.enabled:
            try:
                now = self.clock()
            except Exception:
                return
            if now >= self.next_report:
                self.next_report = now + PROGRESS_INTERVAL_SECONDS
                self.emit("waiting", now=now)


def progress_sample(label, project):
    """Cache a bounded projection of an existing read; never request evidence."""
    progress = _PROGRESS_CURRENT.get()
    if progress is None or not progress.enabled:
        return
    try:
        if type(label) is not str or not _FIXED_IDENTITY.fullmatch(label):
            return
        values = project()
        if type(values) is not dict or len(values) > 24:
            return
        if any(type(key) is not str or not _FIXED_IDENTITY.fullmatch(key)
               or not (type(value) is bool or type(value) is int and -(1 << 63) <= value < 1 << 64)
               for key, value in values.items()):
            return
        first = progress.sample is None
        progress.sample = {"label": label, "values": values}
        if first:
            progress.emit("observed")
    except Exception:
        # A diagnostic projection cannot replace the original predicate/error.
        pass


@contextmanager
def progress_boundary(label, *, kind="phase", clock=time.monotonic, expires=None):
    """Report fixed source labels and existing bounds; never inspect payloads."""
    progress = _Progress(label, kind=kind, clock=clock, expires=expires)
    token = _PROGRESS_PHASE.set(progress.label) if kind == "phase" else None
    current = _PROGRESS_CURRENT.set(progress)
    progress.emit("begin")
    try:
        yield progress
    except BaseException as error:
        progress.emit("error", error)
        raise
    else:
        progress.emit("end")
    finally:
        _PROGRESS_CURRENT.reset(current)
        if token is not None:
            _PROGRESS_PHASE.reset(token)


@dataclass(frozen=True)
class ActionRecord:
    """One ring row representing a boundary or folded loop: `sequence`, `started_ms`, and
    `elapsed_ms` record the first boundary, `last_*` the latest, and `longest_elapsed_ms` the max so
    folding never hides a hung iteration.
    """

    sequence: int
    started_ms: int
    elapsed_ms: int
    case_id: str
    helper_id: str
    call_site_id: str
    action: ActionKind
    outcome: ActionOutcome
    count: int
    last_sequence: int
    last_started_ms: int
    last_elapsed_ms: int
    longest_elapsed_ms: int
    frame_id: str | None = None

    @property
    def key(self) -> tuple[object, ...]:
        return (self.case_id, self.helper_id, self.call_site_id,
                self.action, self.outcome, self.frame_id)

    @property
    def finished_ms(self) -> int:
        return self.last_started_ms + self.last_elapsed_ms

    def folded(self, other: ActionRecord) -> ActionRecord:
        latest = other if other.last_sequence > self.last_sequence else self
        return replace(
            self,
            count=self.count + other.count,
            last_sequence=latest.last_sequence,
            last_started_ms=latest.last_started_ms,
            last_elapsed_ms=latest.last_elapsed_ms,
            longest_elapsed_ms=max(self.longest_elapsed_ms, other.longest_elapsed_ms),
        )

    def dictionary(self) -> dict[str, object]:
        value: dict[str, object] = {
            "sequence": self.sequence,
            "started_ms": self.started_ms,
            "elapsed_ms": self.elapsed_ms,
            "case_id": self.case_id,
            "helper_id": self.helper_id,
            "call_site_id": self.call_site_id,
            "action": self.action.value,
            "outcome": self.outcome.value,
        }
        if self.count > 1:
            value.update(
                count=self.count,
                last_sequence=self.last_sequence,
                last_started_ms=self.last_started_ms,
                last_elapsed_ms=self.last_elapsed_ms,
                longest_elapsed_ms=self.longest_elapsed_ms,
            )
        if self.frame_id is not None:
            value["frame_id"] = self.frame_id
        return value

    def summary_line(self) -> str:
        frame = f" {self.frame_id}" if self.frame_id is not None else ""
        line = (f"  +{self.started_ms:06d}ms {self.elapsed_ms:05d}ms "
                f"{self.action.value}/{self.outcome.value}{frame} {self.call_site_id}")
        if self.count > 1:
            line += (f" ×{self.count} through +{self.last_started_ms:06d}ms, "
                     f"longest {self.longest_elapsed_ms}ms")
        return line


@dataclass
class ActionObservation:
    outcome: ActionOutcome


class FixedCallSites:
    """Derive one content-free identity shared by the light observer and tracing."""

    def __init__(self) -> None:
        self._offsets: dict[object, tuple[int, ...]] = {}
        self._lock = threading.Lock()

    @staticmethod
    def code_name(code: object) -> str:
        name = str(getattr(code, "co_qualname", getattr(code, "co_name", "call")))
        name = re.sub(r"[^A-Za-z0-9_.-]+", "_", name).strip("._")
        if not name or len(name) > 160:
            digest = hashlib.sha256(name.encode("utf-8")).hexdigest()[:16]
            return f"callable.{digest}"
        return name

    def identity(self, frame: FrameType, purpose: str) -> str:
        return self.identity_at(frame.f_code, frame.f_lasti, purpose)

    def identity_at(self, code: CodeType, position: int, purpose: str) -> str:
        with self._lock:
            offsets = self._offsets.get(code)
            if offsets is None:
                offsets = tuple(
                    instruction.offset
                    for instruction in dis.get_instructions(code)
                    if instruction.opname in {"CALL", "CALL_FUNCTION_EX"}
                )
                self._offsets[code] = offsets
        ordinal = next(
            (
                index
                for index, offset in reversed(tuple(enumerate(offsets, start=1)))
                if offset <= position
            ),
            0,
        )
        return f"{self.code_name(code)}.{purpose}.call_{ordinal}"


def _retained(records: tuple[ActionRecord, ...]) -> str:
    boundaries = sum(record.count for record in records)
    return f"{boundaries} retained action boundaries in {len(records)} rows"


def _repetition(record: ActionRecord) -> str:
    if record.count == 1:
        return ""
    return f", {record.count} times since +{record.started_ms}ms"


class ActionLedger:
    """One bounded in-memory ledger; only a failing run writes it to disk."""

    def __init__(
        self,
        *,
        limit: int = MAX_ACTION_LEDGER_ENTRIES,
        clock: Callable[[], float] = time.monotonic,
        progress: Path | None = None,
    ) -> None:
        if limit <= 0 or limit > MAX_ACTION_LEDGER_ENTRIES:
            raise ValueError(
                f"action ledger limit must be within 1..{MAX_ACTION_LEDGER_ENTRIES}"
            )
        self.limit = limit
        self.clock = clock
        self.started = clock()
        # Rows in the order their first boundary was retained.
        self._records: deque[ActionRecord] = deque()
        self._sequence = 0
        # Rows ever kept, less those a cycle fold merged away: the newest
        # row's ordinal, which names its slot in the progress ring.
        self._rows = 0
        # Boundaries, not rows, pushed out of the ring.
        self._omitted = 0
        # The latest runs of one repeated boundary, oldest first: each run's
        # key, the first sequence of the row counting it, and its own first
        # sequence. Two copies of the longest foldable cycle are enough.
        self._runs: deque[tuple[tuple[object, ...], int, int]] = deque(
            maxlen=2 * MAX_FOLDED_CYCLE_RUNS
        )
        self._frame_sequence = 0
        self._marked_failure: ActionRecord | None = None
        self._lock = threading.Lock()
        self.progress = progress

    def now(self) -> float:
        return self.clock()

    def retain(
        self,
        started: float,
        identity: ActionIdentity,
        action: ActionKind,
        outcome: ActionOutcome,
        frame_id: str | None,
    ) -> None:
        if not isinstance(action, ActionKind) or not isinstance(
            outcome, ActionOutcome
        ):
            raise ValueError("action ledger entries require fixed action outcomes")
        if frame_id is not None and not _FRAME_ID.fullmatch(frame_id):
            raise ValueError("action frame identities must be fixed ordinals")
        finished = self.clock()
        with self._lock:
            self._sequence += 1
            started_ms = max(0, round((started - self.started) * 1000))
            elapsed_ms = max(0, round((finished - started) * 1000))
            record = ActionRecord(
                sequence=self._sequence,
                started_ms=started_ms,
                elapsed_ms=elapsed_ms,
                case_id=identity.case_id,
                helper_id=identity.helper_id,
                call_site_id=identity.call_site_id,
                action=action,
                outcome=outcome,
                count=1,
                last_sequence=self._sequence,
                last_started_ms=started_ms,
                last_elapsed_ms=elapsed_ms,
                longest_elapsed_ms=elapsed_ms,
                frame_id=frame_id,
            )
            rewritten, vacated = self._fold(record)
            if self.progress is not None:
                self._write_progress(rewritten, vacated)

    def _fold(self, record: ActionRecord) -> tuple[list[int], list[int]]:
        """Fold `record` into its loop's row or append a new row; returns `(changed_row_indices,
        vacated_progress_slots)`.
        """
        runs = self._runs
        key = record.key
        if runs and runs[-1][0] == key:
            index = self._index(runs[-1][1])
            if index is not None:
                self._records[index] = self._records[index].folded(record)
                return [index], []
            runs.pop()
        else:
            keys = [run[0] for run in runs]
            keys.append(key)
            total = len(keys)
            for period in range(2, min(MAX_FOLDED_CYCLE_RUNS, total // 2) + 1):
                if (keys[total - 1 - period] == key
                        and keys[total - 2 * period:total - period] == keys[total - period:]):
                    folded = self._fold_cycle(period, record)
                    if folded is not None:
                        return folded
        if len(self._records) == self.limit:
            self._omitted += self._records.popleft().count
        self._records.append(record)
        self._rows += 1
        runs.append((key, record.sequence, record.sequence))
        return [len(self._records) - 1], []

    def _fold_cycle(
        self, period: int, record: ActionRecord
    ) -> tuple[list[int], list[int]] | None:
        """Merge the second copy of a `period`-run cycle into the first copy's rows at matching
        positions so subsequent iterations count there, and fold `record`; aborts if any needed row
        was evicted or non-cycle rows intervened.
        """
        runs = self._runs
        held = len(runs)
        second = held + 1 - period
        second_started = runs[second][2]
        merges: dict[int, int] = {}
        for offset in range(period - 1):
            later = runs[second + offset][1]
            earlier = runs[second - period + offset][1]
            if later == earlier:
                continue
            if later < second_started or merges.setdefault(later, earlier) != earlier:
                return None
        target = runs[held - period][1]
        if any(self._index(sequence) is None for sequence in (target, *merges, *merges.values())):
            return None
        # Rows the second copy started are the newest rows, and nothing
        # outside the cycle started a row since, so they are the ring's tail.
        held_rows = len(self._records)
        if sorted(merges) != [self._records[index].sequence
                              for index in range(held_rows - len(merges), held_rows)]:
            return None
        removed = [self._records.pop() for _ in merges]
        vacated = [(self._rows - offset - 1) % self.limit for offset in range(len(removed))]
        self._rows -= len(removed)
        for row in removed:
            index = self._index(merges[row.sequence])
            assert index is not None
            self._records[index] = self._records[index].folded(row)
        for position, (key, row_sequence, run_started) in enumerate(runs):
            if row_sequence in merges:
                runs[position] = (key, merges[row_sequence], run_started)
        index = self._index(target)
        assert index is not None
        self._records[index] = self._records[index].folded(record)
        runs.append((record.key, target, record.sequence))
        changed = {index, *(self._index(sequence) for sequence in merges.values())}
        return sorted(position for position in changed if position is not None), vacated

    def _index(self, row_sequence: int) -> int | None:
        # Folds reach only the newest rows, so the search starts there.
        for index in range(len(self._records) - 1, -1, -1):
            sequence = self._records[index].sequence
            if sequence == row_sequence:
                return index
            if sequence < row_sequence:
                return None
        return None

    def _write_progress(self, rewritten: list[int], vacated: list[int]) -> None:
        # Fixed-size slot ring survives abrupt exit without growing-file rewrites or per-step
        # fsyncs: each slot holds one self-contained JSON row rewritten in place on folds, wraps by
        # sequence, and is cleared to spaces when vacated by a cycle fold.
        oldest = self._rows - len(self._records) + 1
        writes = [((oldest + index - 1) % self.limit, json.dumps(
            self._records[index].dictionary(), sort_keys=True).encode()) for index in rewritten]
        writes.extend((slot, b"") for slot in vacated)
        if any(len(encoded) >= PROGRESS_ROW_BYTES for _, encoded in writes):
            raise ValueError("causal progress row exceeds its fixed bound")
        descriptor = os.open(self.progress, os.O_WRONLY | os.O_CREAT | os.O_CLOEXEC, 0o600)
        try:
            for slot, encoded in writes:
                os.pwrite(descriptor, encoded + b" " * (PROGRESS_ROW_BYTES - 1 - len(encoded)) + b"\n",
                          slot * PROGRESS_ROW_BYTES)
        finally:
            os.close(descriptor)

    def next_frame_identity(self) -> str:
        with self._lock:
            self._frame_sequence += 1
            return f"frame-{self._frame_sequence:04d}"

    def snapshot(self) -> tuple[tuple[ActionRecord, ...], int]:
        """The rows in the order their first boundary came, and how many
        boundaries left the ring."""
        with self._lock:
            return tuple(self._records), self._omitted

    @staticmethod
    def _select_failure_boundary(
        records: tuple[ActionRecord, ...],
    ) -> ActionRecord | None:
        adverse = {
            ActionOutcome.REFUSED,
            ActionOutcome.UNAVAILABLE,
            ActionOutcome.DEADLINE,
            ActionOutcome.CANCELLED,
            ActionOutcome.FAILED,
        }
        # Rows of a folded cycle stand in the order of their first boundary,
        # not their latest, so recency is read from the latest.
        latest_first = sorted(records, key=lambda record: record.last_sequence, reverse=True)
        for record in latest_first:
            if record.outcome in adverse and record.action not in {
                ActionKind.CASE,
                ActionKind.HELPER,
            }:
                return record
        for action in (ActionKind.HELPER, ActionKind.CASE):
            boundary = next(
                (
                    record
                    for record in latest_first
                    if record.outcome in adverse and record.action is action
                ),
                None,
            )
            if boundary is not None:
                return boundary
        return latest_first[0] if latest_first else None

    def mark_failure_boundary(self) -> None:
        """Freeze the causal boundary before collecting follow-up evidence."""
        records, _ = self.snapshot()
        boundary = self._select_failure_boundary(records)
        with self._lock:
            self._marked_failure = boundary

    def _failure_boundary(
        self, records: tuple[ActionRecord, ...]
    ) -> ActionRecord | None:
        with self._lock:
            marked = self._marked_failure
        return marked or self._select_failure_boundary(records)

    def compact_failure_line(self) -> str:
        records, omitted = self.snapshot()
        boundary = self._failure_boundary(records)
        if boundary is None:
            detail = "no action boundary was retained"
        else:
            detail = (
                f"{boundary.action.value}/{boundary.outcome.value} at +"
                f"{boundary.finished_ms}ms in {boundary.call_site_id}"
                + _repetition(boundary)
            )
        omitted_detail = f", {omitted} older omitted" if omitted else ""
        return (
            f"causal trace: {detail} ({_retained(records)}{omitted_detail}); "
            f"see {SUMMARY_LEAF} beside the rich VM artifacts"
        )

    def write_failure(
        self,
        directory: Path,
        plan: VmExecutionPlan,
        error: BaseException | None = None,
    ) -> None:
        records, omitted = self.snapshot()
        boundary = self._failure_boundary(records)
        header = {
            "type": "header",
            "schema": 2,
            # Rows; `retained` and `omitted` count boundaries.
            "capacity": self.limit,
            "retained": sum(record.count for record in records),
            "omitted": omitted,
            "mode": plan.mode,
            "selected_case": plan.selected_case,
            "planned_cases": list(plan.case_ids),
            "declared_fixtures": [fixture.value for fixture in plan.fixtures],
            "declared_side_effects": [effect.value for effect in plan.side_effects],
            "declared_artifacts": [artifact.value for artifact in plan.artifacts],
            "declared_cleanup": [cleanup.value for cleanup in plan.cleanup],
            "failure_boundary": (
                None if boundary is None else boundary.dictionary()
            ),
        }
        with atomic_file.replacing(directory / TRACE_LEAF, "w", encoding="utf-8") as output:
            output.write(json.dumps(header, sort_keys=True, separators=(",", ":")))
            output.write("\n")
            for record in records:
                value = {"type": "action", **record.dictionary()}
                output.write(json.dumps(value, sort_keys=True, separators=(",", ":")))
                output.write("\n")

        lines = [
            "VM failure summary",
            f"Mode: {plan.mode}",
            "Selection: "
            + (plan.selected_case or "complete mode")
            + f"; executed {' -> '.join(plan.case_ids)}",
            f"Ledger: {_retained(records)}; {omitted} older omitted."
            + (" A row marked ×N counts N boundaries one loop repeated: its leading "
               "times are the first one's, and it names when the last one started "
               "and how long the longest one took."
               if any(record.count > 1 for record in records) else ""),
        ]
        freeze = guest_freeze_finding(directory)
        if freeze is not None:
            lines.append(freeze)
        if boundary is not None:
            lines.append(
                "Last causal boundary: "
                f"+{boundary.finished_ms}ms "
                f"{boundary.action.value}/{boundary.outcome.value} "
                f"at {boundary.call_site_id}{_repetition(boundary)}."
            )
        lines.append("Recent actions:")
        for record in records[-MAX_FAILURE_SUMMARY_ACTIONS:]:
            lines.append(record.summary_line())
        # Retain the failure sentence here alongside the causal boundary: the boundary tells where
        # it failed but not why, and gate stdout is not preserved in artifacts used hours later for
        # flake attribution.
        lines.append("What the run reported:")
        if error is None:
            lines.append("  the runner recorded no failure text for this boundary")
        else:
            detail = vm_failure_detail(error)
            atomic_file.write_text(directory / DETAIL_LEAF, detail, encoding="utf-8")
            reported = detail.splitlines() or [""]
            for line in reported[:MAX_FAILURE_SUMMARY_REPORT_LINES]:
                lines.append(f"  {line[:MAX_FAILURE_SUMMARY_REPORT_COLUMNS]}")
            if len(reported) > MAX_FAILURE_SUMMARY_REPORT_LINES:
                lines.append(
                    f"  … {len(reported) - MAX_FAILURE_SUMMARY_REPORT_LINES} "
                    "further line(s) omitted"
                )
            lines.append(f"Bounded exception messages, notes and causes are in {DETAIL_LEAF}.")
        lines.extend(
            (
                "Rich evidence remains alongside this summary: journal and observer "
                "streams, service and process state, transport metrics, coredumps, "
                "and retained display frames where the mode provides them.",
                f"The complete machine-readable action ledger is {TRACE_LEAF}.",
            )
        )
        atomic_file.write_text(directory / SUMMARY_LEAF, "\n".join(lines) + "\n", encoding="utf-8")


def guest_freeze_finding(directory: Path) -> str | None:
    """Detect host vCPU freezes: guest clocks advance while paused so resume triggers systemd
    service watchdogs and misleading control-socket resets (seen when 5 guests aborted during a
    3-min host journald disk hang); runnable RCU kthread starvation exposes the host stall.
    """
    consequence = (
        "Every guest clock kept running meanwhile, so the service watchdog, "
        "deadlines and timers inside the guest expired on resume. Read the "
        "host's I/O and CPU pressure at that moment, and whether other guests "
        "failed in the same second, before reading SeedDesk"
    )
    kernel = _bounded_text(directory / GUEST_KERNEL_LEAF)
    starved = [int(match.group(1)) for match in _RCU_STARVED.finditer(kernel)]
    if starved:
        return (
            "Host condition: the host did not run this guest's CPUs for about "
            f"{max(starved) / GUEST_KERNEL_HZ:.0f} s (guest kernel: RCU kthread "
            f"starved for {max(starved)} jiffies). {consequence}; see "
            f"{GUEST_KERNEL_LEAF}."
        )
    # Idle kernels have no RCU grace period to starve, leaving only a journal silence >= watchdog
    # limit; because an idle QEMU-observed guest with a hung broker looks identical, report the
    # ambiguity rather than blaming the host, and allow the silence to end slightly before the
    # watchdog line.
    previous: float | None = None
    silences: list[tuple[float, float]] = []
    for line in _bounded_text(directory / GUEST_JOURNAL_LEAF).splitlines():
        stamp = _JOURNAL_TIME.match(line)
        if stamp is None:
            continue
        hours, minutes, seconds = stamp.groups()
        moment = int(hours) * 3600 + int(minutes) * 60 + float(seconds)
        if previous is not None:
            # Records may be a moment out of order; only midnight wraps.
            if moment - previous < -43200:
                moment += 86400
            if moment <= previous:
                moment = previous
            else:
                silences.append((moment, moment - previous))
        previous = moment
        watchdog = _SERVICE_WATCHDOG.search(line)
        if watchdog is not None:
            limit = int(watchdog.group(1))
            silence = max(
                (length for ended, length in silences if moment - ended <= limit),
                default=0.0,
            )
            if silence >= limit:
                return (
                    "Host condition or hung broker: the guest recorded nothing "
                    f"at all for {silence:.0f} s before its systemd aborted "
                    "SeedDesk for a missed service watchdog (limit "
                    f"{watchdog.group(1)} s). If other guests lost their broker "
                    "in the same second, or the host's I/O pressure stood high "
                    "then, the host had stopped running this guest and every "
                    "guest clock expired at once on resume; otherwise read the "
                    f"core dump for where SeedDesk hung. See {GUEST_JOURNAL_LEAF}."
                )
    return None


def _bounded_text(path: Path) -> str:
    try:
        with path.open("rb") as stream:
            return stream.read(MAX_GUEST_KERNEL_BYTES).decode("utf-8", "replace")
    except OSError:
        return ""


def active_ledger() -> ActionLedger | None:
    return _ACTIVE_LEDGER.get()


def active_identity() -> ActionIdentity:
    return _ACTIVE_IDENTITY.get()


@contextmanager
def activate_ledger(ledger: ActionLedger) -> Iterator[None]:
    token = _ACTIVE_LEDGER.set(ledger)
    try:
        yield
    finally:
        _ACTIVE_LEDGER.reset(token)


@contextmanager
def fixed_identity(identity: ActionIdentity) -> Iterator[None]:
    token = _ACTIVE_IDENTITY.set(identity)
    try:
        yield
    finally:
        _ACTIVE_IDENTITY.reset(token)


def _cancelled(error: BaseException) -> bool:
    return (
        isinstance(error, (KeyboardInterrupt, GeneratorExit))
        or type(error).__name__ == "LayerTermination"
    )


@contextmanager
def action_boundary(
    action: ActionKind,
    *,
    default_outcome: ActionOutcome = ActionOutcome.COMPLETED,
    frame_id: str | None = None,
) -> Iterator[ActionObservation]:
    ledger = active_ledger()
    observation = ActionObservation(default_outcome)
    if ledger is None:
        yield observation
        return
    started = ledger.now()
    identity = _ACTIVE_IDENTITY.get()
    try:
        yield observation
    except BaseException as error:
        ledger.retain(
            started,
            identity,
            action,
            (ActionOutcome.CANCELLED if _cancelled(error) else
             ActionOutcome.DEADLINE if isinstance(error, ActionDeadline) else ActionOutcome.FAILED),
            frame_id,
        )
        raise
    else:
        ledger.retain(started, identity, action, observation.outcome, frame_id)


@contextmanager
def case_boundary(mode: str, case_id: str) -> Iterator[None]:
    identity = ActionIdentity(
        f"{mode}.{case_id}",
        f"case.{mode}.{case_id}",
        f"case.{mode}.{case_id}",
    )
    with fixed_identity(identity), action_boundary(ActionKind.CASE), progress_boundary(identity.helper_id):
        yield


@contextmanager
def helper_boundary(helper_id: str, call_site_id: str) -> Iterator[None]:
    current = _ACTIVE_IDENTITY.get()
    identity = ActionIdentity(current.case_id, helper_id, call_site_id)
    with fixed_identity(identity), action_boundary(ActionKind.HELPER):
        yield


@contextmanager
def runner_boundary(identity: str) -> Iterator[None]:
    fixed = ActionIdentity("runner", f"runner.{identity}", f"runner.{identity}")
    with fixed_identity(fixed):
        yield


def next_frame_identity() -> str | None:
    ledger = active_ledger()
    return None if ledger is None else ledger.next_frame_identity()

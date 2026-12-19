"""
Attaches wait-frame notes so shared-deadline timeouts report the enclosing wait and last check
refusal instead of the final sub-second transport command.
Evidence may include guest content and must go only into exception notes (failure artifacts), never
the progress log.
"""
from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
import math
import time
from types import CodeType

from .causal_trace import FixedCallSites, active_identity

WAIT_NOTE_PREFIX = "while waiting"
# A failure deep inside nested waits gains one note per wait. The summary
# shows only the failure's first few lines, so the innermost waits and the
# outermost one are kept and the ones between them are said to be omitted.
MAX_WAIT_NOTES = 4
WAIT_NOTES_OMITTED = "… further enclosing waits omitted"
MAX_DESCRIPTION_CHARACTERS = 256
MAX_EVIDENCE_CHARACTERS = 512
_NO_HELPER = "runner"
_UNSET = object()
_SITES = FixedCallSites()
_INNERMOST: ContextVar[WaitFrame | None] = ContextVar("seeddesk_vm_innermost_wait", default=None)


class WaitFrame:

    __slots__ = ("budget", "started", "description", "family", "site", "helper",
                 "_clock", "_code", "_position", "_evidence", "_named", "_parent", "_reset")

    def __init__(self, budget: float, started: float, clock: Callable[[], float], *,
                 description: str | None = None, family: str | None = None,
                 site: str | None = None, code: CodeType | None = None, position: int = -1) -> None:
        self.budget = budget
        self.started = started
        self.description = description
        self.family = family
        self.site = site
        self.helper: str | None = None
        self._clock = clock
        self._code = code
        self._position = position
        self._evidence: object = _UNSET
        self._named: BaseException | None = None
        self._parent: WaitFrame | None = None
        self._reset = None

    @property
    def elapsed(self) -> float:
        return self._clock() - self.started

    @property
    def evidence(self) -> object:
        return None if self._evidence is _UNSET else self._evidence

    @evidence.setter
    def evidence(self, value: object) -> None:
        self._evidence = value

    @property
    def has_evidence(self) -> bool:
        return self._evidence is not _UNSET

    def forget_evidence(self) -> None:
        self._evidence = _UNSET

    def named(self, error: BaseException) -> BaseException:
        """Return `error`, whose own text already names this wait and its evidence."""
        self._named = error
        return error

    def _open(self) -> None:
        self.helper = active_identity().call_site_id
        self._parent = _INNERMOST.get()
        self._reset = _INNERMOST.set(self)

    def _close(self, error: BaseException | None) -> None:
        try:
            _INNERMOST.reset(self._reset)
        except (RuntimeError, ValueError):
            # Left in a context other than the one it was entered in; the
            # frame it enclosed is still the right innermost one there.
            _INNERMOST.set(self._parent)
        self._parent = None
        if isinstance(error, Exception) and error is not self._named:
            _annotate(error, self)

    def note(self) -> str:
        try:
            elapsed = max(0.0, self._clock() - self.started)
        except Exception:
            elapsed = math.nan
        details = [f"{self.family} wait" if self.family else "wait"]
        if math.isfinite(self.budget) and math.isfinite(elapsed):
            details.append(f"{elapsed:.4g} s of its {self.budget:.4g} s budget")
        elif math.isfinite(elapsed):
            details.append(f"after {elapsed:.4g} s")
        location = self.site
        if location is None and self._code is not None:
            location = _SITES.identity_at(self._code, self._position, "wait")
        if location:
            details.append(f"at {location}")
        if self.helper and self.helper not in (_NO_HELPER, location):
            details.append(f"in {self.helper}")
        head = WAIT_NOTE_PREFIX
        if self.description:
            head += " for " + _bounded(self.description, MAX_DESCRIPTION_CHARACTERS)
        text = f"{head} ({', '.join(details)})"
        if self.has_evidence:
            text += "; last evidence: " + _bounded(self._evidence, MAX_EVIDENCE_CHARACTERS)
        return text


def _bounded(value: object, limit: int) -> str:
    try:
        text = str(value)
    except Exception:
        return "<unavailable>"
    return text if len(text) <= limit else text[:limit] + "…"


def _annotate(error: Exception, frame: WaitFrame) -> None:
    try:
        note = frame.note()
        notes = getattr(error, "__notes__", None)
        waits = ([index for index, text in enumerate(notes)
                  if isinstance(text, str) and text.startswith(WAIT_NOTE_PREFIX)]
                 if isinstance(notes, list) else [])
        if len(waits) < MAX_WAIT_NOTES:
            error.add_note(note)
            return
        # Notes arrive innermost first, so this one encloses every other.
        # Replace the outermost so far, which is now merely between them.
        assert notes is not None
        notes[waits[-1]] = note
        if WAIT_NOTES_OMITTED not in notes:
            notes.insert(waits[-1], WAIT_NOTES_OMITTED)
    except Exception:
        # Naming the wait must never replace or hide the failure it describes.
        pass


def wait_evidence(value: object) -> None:
    frame = _INNERMOST.get()
    if frame is not None:
        frame.evidence = value


@contextmanager
def waiting_for(description: str, *, family: str | None = None,
                deadline=None) -> Iterator[WaitFrame]:
    """Name a loop that waits within an existing deadline but measures no margin."""
    clock = deadline.clock.monotonic if deadline is not None else time.monotonic
    budget = deadline.remaining if deadline is not None else math.inf
    frame = WaitFrame(budget, clock(), clock, description=description, family=family)
    frame._open()
    try:
        yield frame
    except BaseException as error:
        frame._close(error)
        raise
    frame._close(None)

"""
Deterministic virtual-time guest stand-in for testing +/-1ms deadline boundary interleavings and
timeout flakes without VM load.
ScriptedClock advances only on waits or charged guest calls, while Timeline tracks facts becoming
true at virtual times.
"""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Iterable, Iterator, Sequence
import subprocess
import types
from unittest import mock

from vm_acceptance.configuration import Clock
import host_pressure

# One virtual ms (0.001s) separating just-inside vs just-outside the deadline: finer than any
# harness poll interval, so helpers reach it only by spending their full budget rather than
# polling-grid luck.
EPSILON = 0.001


class ScriptedClock:

    def __init__(self, now: float = 0.0) -> None:
        self.now = float(now)
        self.sleeps: list[float] = []

    def monotonic(self) -> float:
        return self.now

    def monotonic_ns(self) -> int:
        return int(self.now * 1e9)

    def time(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        if seconds < 0:
            raise AssertionError(f"a bounded wait asked to sleep {seconds} seconds")
        self.sleeps.append(float(seconds))
        self.now += float(seconds)

    def charge(self, call: str, seconds: float) -> None:
        """Virtual time a guest call (e.g. 1280x800 screendump, SSH round trip, bounded generation
        inventory) consumes from the caller's budget so schedules can model a single look outliving
        its wait.
        """
        if seconds < 0:
            raise ValueError(f"the guest call {call!r} cannot cost negative time")
        self.now += float(seconds)

    def timing(self) -> Clock:
        return Clock(self.monotonic, self.sleep)

    def stand_in(self) -> types.SimpleNamespace:
        return types.SimpleNamespace(
            monotonic=self.monotonic,
            monotonic_ns=self.monotonic_ns,
            sleep=self.sleep,
            time=self.time,
        )

    @contextmanager
    def drives(
        self, *modules: types.ModuleType, dilation: float = 1.0
    ) -> Iterator[ScriptedClock]:
        """
        Pin this clock and host-pressure dilation on harness modules so schedules test exact budgets
        rather than live machine load (see scripts/host_pressure.py).
        Setting dilation > 1 models a loaded host where waits and bounded inner calls stretch by
        different amounts.
        """
        with ExitStack() as stack:
            # The multiplier lives in one place now: `Deadline` and `dilated`
            # both read `host_pressure.dilation()`, which reads this constant.
            # Pinning it is what states the loaded host a schedule runs on.
            stack.enter_context(
                mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", float(dilation))
            )
            for module in modules:
                if hasattr(module, "time"):
                    stack.enter_context(
                        mock.patch.object(module, "time", self.stand_in())
                    )
            yield self


class Timeline:
    """Monotonic levels (journal records, drawn frames, settled providers) that stay true once
    arrived at their declared virtual times.
    """

    def __init__(self, clock: ScriptedClock) -> None:
        self.clock = clock
        self._arrivals: dict[str, tuple[float, ...]] = {}

    def declare(self, fact: str, arrivals: Iterable[float]) -> None:
        self._arrivals[fact] = tuple(sorted(float(at) for at in arrivals))

    def arrivals(self, fact: str) -> tuple[float, ...]:
        return self._arrivals.get(fact, ())

    def count_at(self, fact: str, when: float) -> int:
        return sum(1 for at in self.arrivals(fact) if at <= when)

    def visible_at(self, fact: str, when: float) -> bool:
        """
        Check whether fact existed at when (when the observation was taken) rather than after its
        transport/capture cost.
        Prevents slow operations (screendump write/readback, SSH round trip) from smuggling later
        arrivals into an earlier look.
        """
        return self.count_at(fact, when) > 0


@dataclass
class BoundedService:
    """
    Models requests (like semantic UI inventory) where a timed-out reader leaves the broker
    collection pending and subsequent callers get busy-refused until it finishes, which must not be
    misread as a product failure.
    Each entry in services is the uninterrupted cost of a successive call (repeating the last
    entry).
    """

    clock: ScriptedClock
    bound: float
    services: Sequence[float]
    busy: str
    answer: Callable[[float], str] = lambda taken_at: ""
    killed_status: int = 124
    calls: int = 0
    serviced: int = 0
    outstanding_until: float | None = None
    refusals: int = 0
    kills: int = 0

    def _service(self) -> float:
        """What this call would cost. A refusal consumes no service entry."""
        index = min(self.serviced, len(self.services) - 1)
        self.serviced += 1
        return float(self.services[index])

    def call(self) -> tuple[str, str, int]:
        self.calls += 1
        taken_at = self.clock.now
        if self.outstanding_until is not None:
            if self.clock.now < self.outstanding_until:
                self.refusals += 1
                return "", self.busy, 1
            self.outstanding_until = None
        service = self._service()
        if service > self.bound:
            # The caller's own `timeout` kills it with no answer at all, and
            # the request it left behind is answered `service - bound` later.
            self.kills += 1
            self.clock.charge("bounded call killed at its own bound", self.bound)
            self.outstanding_until = self.clock.now + (service - self.bound)
            return "", "", self.killed_status
        self.clock.charge("bounded call answered", service)
        return self.answer(taken_at), "", 0


@dataclass(frozen=True)
class Judgement:

    observation: object
    verdict: bool
    taken_at: float
    judged_at: float


class ScriptedGuest:
    """Guest whose answers depend on virtual time; answer(guest, command) returns (stdout, stderr,
    returncode) or None for silent success and may inspect timeline or charge clock.
    """

    def __init__(
        self,
        clock: ScriptedClock,
        timeline: Timeline,
        *,
        work: Path | None = None,
        answer: Callable[[ScriptedGuest, str], tuple[str, str, int] | None] | None = None,
        hmp_cost: float = 0.0,
        ssh_cost: float = 0.0,
    ) -> None:
        self.clock = clock
        self.timeline = timeline
        self.work = work or Path("/tmp/test-seeddesk-scripted-guest")
        self.held_keys: set[str] = set()
        self.calls: list[str] = []
        self.judgements: list[Judgement] = []
        self.taken: dict[str, float] = {}
        self.started_at = clock.now
        self.hmp_cost = hmp_cost
        self.ssh_cost = ssh_cost
        self._answer = answer


    def observe(self, description: str, cost: float = 0.0) -> float:
        self.calls.append(description)
        self.started_at = self.clock.now
        self.clock.charge(description, cost)
        return self.started_at

    def hmp(self, command: str) -> float:
        taken = self.observe(command, self.hmp_cost)
        self.taken[command.rsplit(" ", 1)[-1]] = taken
        return taken

    def ssh(
        self, command: str, check: bool = True, **_: object
    ) -> subprocess.CompletedProcess[str]:
        self.observe(command, self.ssh_cost)
        answered = self._answer(self, command) if self._answer is not None else None
        stdout, stderr, returncode = answered if answered is not None else ("", "", 0)
        if check and returncode != 0:
            raise RuntimeError(
                f"the scripted guest refused {command!r}: {stderr or stdout!r}"
            )
        return subprocess.CompletedProcess(command, returncode, stdout, stderr)


    def judge(self, observation: object, verdict: bool) -> bool:
        """Record and return a predicate verdict for an observation; all contracts route predicates
        here so unjudged samples can be detected as discarded evidence.
        """
        self.judgements.append(
            Judgement(observation, bool(verdict), self.started_at, self.clock.now)
        )
        return bool(verdict)

    def saw(self, fact: str, observation: str | Path | None = None) -> bool:
        """Check whether fact held when an observation was taken: named observations (e.g.
        screendump paths) use request time in taken, while None uses the last call's started_at.
        """
        when = self.started_at
        if observation is not None:
            when = self.taken.get(str(observation), when)
        return self.timeline.visible_at(fact, when)


@dataclass(frozen=True)
class Schedule:
    """Adversarial timing schedule whose arrivals and siblings callbacks take the helper's deadline
    so one schedule scales across arbitrary wait budgets.
    """

    name: str
    story: str
    arrivals: Callable[[float], tuple[float, ...]]
    siblings: Callable[[float], tuple[float, ...]] = lambda deadline: ()
    # Two observers armed before the same single arrival, run one after the
    # other. Neither may starve the other or consume the evidence.
    observers: int = 1
    # The guest's own call bound is exceeded and the answer arrives later,
    # refusing whoever asks next until it does.
    outlives_its_bound: bool = False


SCHEDULES: tuple[Schedule, ...] = (
    Schedule(
        "just_inside",
        "the awaited event arrives one virtual millisecond inside the deadline",
        arrivals=lambda deadline: (deadline - EPSILON,),
    ),
    Schedule(
        "just_outside",
        "the awaited event arrives one virtual millisecond outside the deadline",
        arrivals=lambda deadline: (deadline + EPSILON,),
    ),
    Schedule(
        "out_of_order",
        "a sibling event the helper must not accept arrives first",
        arrivals=lambda deadline: (deadline * 0.5,),
        siblings=lambda deadline: (deadline * 0.25,),
    ),
    Schedule(
        "duplicated",
        "the awaited event arrives twice, a millisecond apart",
        arrivals=lambda deadline: (deadline * 0.5, deadline * 0.5 + EPSILON),
    ),
    Schedule(
        "never",
        "the awaited event never arrives at all",
        arrivals=lambda deadline: (),
    ),
    Schedule(
        "already_arrived",
        "the observer is armed after the event has already happened",
        arrivals=lambda deadline: (-1.0,),
    ),
    Schedule(
        "racing_observers",
        "two observers are armed before one arrival and run one after the other",
        arrivals=lambda deadline: (deadline * 0.5,),
        observers=2,
    ),
    Schedule(
        "late_answer",
        "one guest call exceeds its own bound and its answer arrives afterwards",
        arrivals=lambda deadline: (deadline * 0.25,),
        outlives_its_bound=True,
    ),
)


@dataclass(frozen=True)
class HelperContract:
    """Contract for a shared wait helper: run(guest, deadline) returns a result checked by matched,
    or raises boundary containing named_in_failure fragments identifying what was waited for.
    """

    helper: str
    postcondition: str
    prepare: Callable[[Schedule, float], "ScriptedGuest"]
    run: Callable[["ScriptedGuest", float], object]
    matched: Callable[["Qualification", object], bool]
    # Predicate confirming a non-raising helper explicitly reported no match; None means the helper
    # lacks an unmatched return value, so returning without matching is a contract defect.
    unmatched: Callable[["Qualification", object], bool] | None = None
    boundary: tuple[type[BaseException], ...] = (RuntimeError,)
    named_in_failure: tuple[str, ...] = ()
    # Allowed tolerance both past and short of the deadline; helpers clamping sleep to remaining
    # budget should use 0.0 because the caller owns the full bound and final look.
    overshoot: float = 0.0


@dataclass
class Qualification:

    schedule: Schedule
    guest: ScriptedGuest
    deadline: float
    returned: object = None
    failure: BaseException | None = None
    judgements: list[Judgement] = field(default_factory=list)
    started: float = 0.0
    elapsed: float = 0.0


def scripted_guest(
    schedule: Schedule,
    deadline: float,
    *,
    fact: str = "awaited",
    sibling: str = "sibling",
    clock: ScriptedClock | None = None,
    **guest_arguments: object,
) -> ScriptedGuest:
    clock = clock or ScriptedClock()
    timeline = Timeline(clock)
    timeline.declare(fact, schedule.arrivals(deadline))
    timeline.declare(sibling, schedule.siblings(deadline))
    return ScriptedGuest(clock, timeline, **guest_arguments)  # type: ignore[arg-type]


def qualify(contract: HelperContract, schedule: Schedule, deadline: float) -> list[Qualification]:
    """Run contract across schedule.observers sharing one guest, clock, and timeline so each
    observer starts where the previous left the clock rather than running independently.
    """
    guest = contract.prepare(schedule, deadline)
    runs: list[Qualification] = []
    for _ in range(schedule.observers):
        first = len(guest.judgements)
        started = guest.clock.now
        run = Qualification(
            schedule=schedule, guest=guest, deadline=deadline, started=started
        )
        try:
            run.returned = contract.run(guest, deadline)
        except BaseException as failure:
            run.failure = failure
        run.judgements = guest.judgements[first:]
        run.elapsed = guest.clock.now - started
        runs.append(run)
    return runs


def violations(contract: HelperContract, run: Qualification) -> list[str]:
    """Validate the 5 shipped wait-contract invariants: observe >= 1x even at zero budget, return
    only judged-true matches, never discard a matching observation, report timeouts explicitly
    (boundary exception naming target/evidence or explicit unmatched return), and spend the full
    budget without overshooting.
    """
    broken: list[str] = []
    verdicts = [judgement.verdict for judgement in run.judgements]
    matched = run.failure is None and contract.matched(run, run.returned)

    if not run.judgements:
        broken.append("took no observation at all")

    if matched and verdicts[-1:] != [True]:
        broken.append(
            "reported a match whose last judged observation was not a match"
        )
    if any(verdicts) and not matched:
        broken.append(
            f"judged {sum(verdicts)} observation(s) true and still reported no match"
        )

    if not matched:
        if run.failure is not None:
            if not isinstance(run.failure, contract.boundary):
                broken.append(
                    f"failed with {type(run.failure).__name__} rather than at its own "
                    f"boundary ({'/'.join(kind.__name__ for kind in contract.boundary)})"
                )
            else:
                message = str(run.failure)
                missing = [
                    fragment
                    for fragment in contract.named_in_failure
                    if fragment not in message
                ]
                if missing:
                    broken.append(f"failed without naming {missing!r} in {message!r}")
        elif contract.unmatched is None:
            broken.append(
                f"returned {run.returned!r} rather than failing at its own boundary, "
                "having established nothing"
            )
        elif not contract.unmatched(run, run.returned):
            broken.append(
                f"returned {run.returned!r}, which states neither a match nor a deadline"
            )

    if run.elapsed > run.deadline + contract.overshoot + EPSILON / 2:
        broken.append(
            f"took {run.elapsed:g}s against a {run.deadline:g}s budget: what it "
            "waits for and what it calls inside itself both belong inside the "
            "bound its caller gave it"
        )
    if run.judgements:
        began = max(judgement.taken_at for judgement in run.judgements) - run.started
        finished = max(judgement.judged_at for judgement in run.judgements) - run.started
        if began > run.deadline + contract.overshoot + EPSILON / 2:
            broken.append(
                f"began a look {began:g}s in, past its own {run.deadline:g}s budget"
            )
        # A helper that gave up with budget still on the clock left the last
        # poll of it unspent, and an arrival inside that poll is exactly the
        # one a loaded machine produces.
        if not matched and finished < run.deadline - contract.overshoot - EPSILON / 2:
            broken.append(
                f"gave up with {run.deadline - finished:g}s of its own budget left, "
                f"after {len(run.judgements)} observation(s)"
            )
    return broken

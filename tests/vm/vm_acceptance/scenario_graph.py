from __future__ import annotations

from collections.abc import Callable, Iterator, Sequence
from contextlib import AbstractContextManager, nullcontext
from dataclasses import dataclass, replace
from enum import Enum
import inspect
import re

import job_trace
from .fixture_values import FixtureCodec, FixtureSpec, validate as validate_fixture_value
from .scenario_resources import ScenarioResources


_CASE_ID = re.compile(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*\Z")
VM_CASE_ID_MAX_BYTES = 64

# The identifier rule `scripts/app_catalog.py` states for a directory below
# `apps/`, restated here because a case declares its application prerequisites
# by that identifier and this package must not import the catalog to validate
# one.
_REPOSITORY_APP_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
VM_APPLICATION_ID_MAX_BYTES = 48


def valid_vm_case_id(value: object) -> bool:
    return (
        isinstance(value, str)
        and value.isascii()
        and len(value) <= VM_CASE_ID_MAX_BYTES
        and _CASE_ID.fullmatch(value) is not None
    )


def valid_vm_application_id(value: object) -> bool:
    return (
        isinstance(value, str)
        and value.isascii()
        and len(value) <= VM_APPLICATION_ID_MAX_BYTES
        and _REPOSITORY_APP_ID.fullmatch(value) is not None
    )


class VmFixture(str, Enum):

    DESKTOP_UID = "desktop_uid"
    DESKTOP_JOURNAL = "desktop_journal"
    DESKTOP_TERMINAL_BUS = "desktop_terminal_bus"
    DESKTOP_TERMINAL_PID = "desktop_terminal_pid"
    # Legacy value fixtures retain their codecs for synthetic graph contracts;
    # ordinary terminal chains carry the runner-issued continuity reference.
    DESKTOP_NATIVE_CONTINUITY = "desktop_native_continuity"
    DESKTOP_TERMINAL_CONTINUITY = "desktop_terminal_continuity"
    FULL_DARK = "full_dark"
    FULL_FRAME = "full_frame"
    FULL_LIFECYCLE_LOG = "full_lifecycle_log"
    FULL_NORMAL_APPLICATIONS = "full_normal_applications"
    FULL_NORMAL_CATALOG = "full_normal_catalog"
    FULL_OUTPUTS = "full_outputs"
    FULL_POINTER_BOUNDS = "full_pointer_bounds"
    FULL_TERMINAL_MAPPED = "full_terminal_mapped"
    FULL_TERMINAL_CONTINUITY = "full_terminal_continuity"
    FULL_TYPED = "full_typed"
    FULL_CRASH_INCIDENT_ID = "full_crash_incident_id"
    FULL_MUTATOR_EMPTY = "full_mutator_empty"
    FULL_MUTATOR_GUARDIAN_PID = "full_mutator_guardian_pid"
    FULL_MUTATOR_INITIAL = "full_mutator_initial"
    FULL_MUTATOR_LOG = "full_mutator_log"
    FULL_MUTATOR_PID = "full_mutator_pid"
    FULL_CLAUDE_IDENTITY = "full_claude_identity"
    FULL_CODEX_IDENTITY = "full_codex_identity"
    FULL_STREAM_LOG_AFTER_CONVERSATIONS = "full_stream_log_after_conversations"
    FULL_MUTATOR_CONVERSATION_EVIDENCE = "full_mutator_conversation_evidence"


class VmFixtureValidity(str, Enum):
    """Repetition replays snapshot-captured fixtures later; guest state restores with the snapshot,
    whereas host monotonic deadlines expire and runner-owned live resources or observation authority
    lack host-side snapshot restore.
    """

    SNAPSHOT_STABLE = "snapshot_stable"
    HOST_TIME_BOUND = "host_time_bound"
    RESOURCE_OWNED = "resource_owned"
    LIVE_EVIDENCE = "live_evidence"


# Every declared fixture's validity. A new fixture must be classified here,
# which is checked below at import: leaving it out would let the repetition
# driver replay a value it cannot honestly replay.
VM_FIXTURE_SPECS: dict[VmFixture, FixtureSpec] = {
    VmFixture.DESKTOP_UID: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.DESKTOP_JOURNAL: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.DESKTOP_TERMINAL_BUS: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.DESKTOP_TERMINAL_PID: FixtureSpec(FixtureCodec.GUEST_PID),
    VmFixture.DESKTOP_NATIVE_CONTINUITY: FixtureSpec(FixtureCodec.OWNED_NATIVE),
    VmFixture.DESKTOP_TERMINAL_CONTINUITY: FixtureSpec(FixtureCodec.OWNED_TERMINAL),
    VmFixture.FULL_DARK: FixtureSpec(FixtureCodec.COUNT),
    VmFixture.FULL_FRAME: FixtureSpec(FixtureCodec.FRAME),
    VmFixture.FULL_LIFECYCLE_LOG: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_NORMAL_APPLICATIONS: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_NORMAL_CATALOG: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_OUTPUTS: FixtureSpec(FixtureCodec.OUTPUTS),
    VmFixture.FULL_POINTER_BOUNDS: FixtureSpec(FixtureCodec.RECTANGLE),
    VmFixture.FULL_TERMINAL_MAPPED: FixtureSpec(FixtureCodec.BOOLEAN),
    VmFixture.FULL_TERMINAL_CONTINUITY: FixtureSpec(FixtureCodec.OWNED_TERMINAL),
    VmFixture.FULL_TYPED: FixtureSpec(FixtureCodec.FRAME),
    VmFixture.FULL_CRASH_INCIDENT_ID: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_MUTATOR_EMPTY: FixtureSpec(FixtureCodec.FRAME),
    VmFixture.FULL_MUTATOR_GUARDIAN_PID: FixtureSpec(FixtureCodec.GUEST_PID),
    VmFixture.FULL_MUTATOR_INITIAL: FixtureSpec(FixtureCodec.FRAME),
    VmFixture.FULL_MUTATOR_LOG: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_MUTATOR_PID: FixtureSpec(FixtureCodec.GUEST_PID),
    VmFixture.FULL_CLAUDE_IDENTITY: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_CODEX_IDENTITY: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_STREAM_LOG_AFTER_CONVERSATIONS: FixtureSpec(FixtureCodec.TEXT),
    VmFixture.FULL_MUTATOR_CONVERSATION_EVIDENCE: FixtureSpec(FixtureCodec.CONVERSATION_EVIDENCE),
}

VM_FIXTURE_VALIDITY = {
    fixture: (VmFixtureValidity.LIVE_EVIDENCE if spec.live_evidence else
              VmFixtureValidity.RESOURCE_OWNED if spec.resource_kind is not None else
              VmFixtureValidity.HOST_TIME_BOUND if spec.host_time_bound else VmFixtureValidity.SNAPSHOT_STABLE)
    for fixture, spec in VM_FIXTURE_SPECS.items()
}

_unclassified_fixtures = sorted(
    fixture.value for fixture in VmFixture if fixture not in VM_FIXTURE_VALIDITY
)
if _unclassified_fixtures:
    raise RuntimeError(
        "VM_FIXTURE_VALIDITY must classify every declared fixture; "
        f"{_unclassified_fixtures} are missing. A fixture holding a host "
        "monotonic deadline or any other value that expires is "
        "HOST_TIME_BOUND; runner-owned resources are RESOURCE_OWNED; "
        "borrowed live observations are LIVE_EVIDENCE; everything a guest "
        "snapshot restores is SNAPSHOT_STABLE."
    )
del _unclassified_fixtures


class VmRepetition(str, Enum):

    REPEATABLE = "repeatable"
    # The case must prove guest poweroff and QEMU exit. A repetition starts a
    # new paused QEMU process against the saved disk and memory snapshot.
    ENDS_THE_MACHINE = "ends_the_machine"


class VmSideEffect(str, Enum):

    SESSION = "session"
    INPUT = "input"
    APPLICATIONS = "applications"
    GUEST_FILES = "guest_files"
    PORTALS = "portals"
    MEDIA = "media"
    MUTATOR_CHATS = "mutator_chats"
    RELOAD = "reload"
    VT_STATE = "vt_state"
    POWER_STATE = "power_state"


class VmArtifact(str, Enum):

    FRAMES = "frames"
    JOURNAL = "journal"
    OBSERVER_STATE = "observer_state"
    PROCESS_STATE = "process_state"
    TRANSCRIPTS = "transcripts"
    MEDIA = "media"
    PERFORMANCE = "performance"


class VmCleanup(str, Enum):

    RUNNER_GUEST_TEARDOWN = "runner_guest_teardown"
    CASE_THEN_RUNNER_TEARDOWN = "case_then_runner_teardown"


class VmCaseKind(str, Enum):
    ACCEPTANCE = "acceptance"
    STRESS = "stress"


@dataclass(frozen=True)
class VmCheck:
    """One named assertion available to the central partial-capability policy."""

    check_id: str
    function: Callable[..., object]


@dataclass(frozen=True)
class VmCase:

    case_id: str
    function: Callable[..., object]
    depends_on: tuple[str, ...] = ()
    requires: tuple[VmFixture, ...] = ()
    provides: tuple[VmFixture, ...] = ()
    side_effects: tuple[VmSideEffect, ...] = ()
    artifacts: tuple[VmArtifact, ...] = ()
    cleanup: VmCleanup = VmCleanup.RUNNER_GUEST_TEARDOWN
    kind: VmCaseKind = VmCaseKind.ACCEPTANCE
    repetition: VmRepetition = VmRepetition.REPEATABLE
    #: Repository apps under apps/ started by this case so selection compiles only those payloads;
    #: None forces full-catalog fallback rather than guessing.
    applications: tuple[str, ...] | None = None
    #: A declared ordinary scenario receives restricted capabilities instead
    #: of the VM owner. Remaining case bodies are migrated by their operations.
    resources: ScenarioResources | None = None
    checks: tuple[VmCheck, ...] = ()
    #: Allowed graphics fixture sizes. Existing cases retain their two-output
    #: machine unless a prerequisite explicitly admits both supported sizes.
    graphics_outputs: tuple[int, ...] = (1, 2)

    def invoke(self, guest: object, *arguments: object, _fixture_pool=None) -> object:
        """Keep ordinary acceptance and snapshot repetition on one boundary."""
        resource_edges = any(VM_FIXTURE_SPECS[value].resource_kind is not None
                             for value in (*self.requires, *self.provides))
        if resource_edges and (_fixture_pool is None or self.resources is None):
            raise RuntimeError("resource fixtures require an ordinary case inside its declared runner plan")
        if self.resources is None:
            result = self.function(guest, *arguments)
            if _fixture_pool is not None:
                _fixture_pool.accept_plain(self, result)
            return result
        from .scenario_boundary import require_ordinary_scenario
        from .scenario_runtime import scenario_context
        require_ordinary_scenario(self.function)
        with scenario_context(guest, self.resources, fixture_pool=_fixture_pool,
                              fixture_case=self, fixture_arguments=arguments) as context:
            result = self.function(context, *arguments)
            if _fixture_pool is not None:
                _fixture_pool.accept_result(self, result)
            return result

    def returned_fixtures(self, result):
        """Validate the whole value set before any resource can leave its case."""
        if not self.provides:
            if result is not None:
                raise RuntimeError(f"VM case {self.case_id} returned undeclared fixtures")
            return {}
        if len(self.provides) == 1:
            results = (result,)
        elif not isinstance(result, tuple) or len(result) != len(self.provides):
            raise RuntimeError(f"VM case {self.case_id} did not return its {len(self.provides)} declared fixtures")
        else:
            results = result
        values = {}
        for fixture, value in zip(self.provides, results):
            try:
                validate_fixture_value(VM_FIXTURE_SPECS[fixture].codec, value)
            except TypeError as error:
                raise RuntimeError(f"VM case {self.case_id} fixture {fixture.value}: {error}") from error
            values[fixture] = value
        return values


@dataclass(frozen=True)
class VmExecutionPlan:

    mode: str
    #: What reports name the selection by: `None` for the whole mode, the one
    #: selected case, or several selected cases joined by `+`.
    selected_case: str | None
    cases: tuple[VmCase, ...]
    fixtures: tuple[VmFixture, ...]
    side_effects: tuple[VmSideEffect, ...]
    artifacts: tuple[VmArtifact, ...]
    cleanup: tuple[VmCleanup, ...]
    applications: tuple[str, ...] | None = None
    #: The cases this invocation selected, in declared order; empty for the
    #: whole mode. `cases` is their prerequisite closure.
    selected_cases: tuple[str, ...] = ()

    @property
    def case_ids(self) -> tuple[str, ...]:
        return tuple(case.case_id for case in self.cases)

    @property
    def graphics_output_count(self) -> int:
        """Resolves one compatible output count before guest acquisition so registry inspection
        stays usable even when a whole-mode selection mixes incompatible machines; execution must
        never silently split into extra boots.
        """
        allowed = {1, 2}
        for case in self.cases:
            allowed.intersection_update(case.graphics_outputs)
        if not allowed:
            required = ", ".join(f"{case.case_id}={case.graphics_outputs}" for case in self.cases)
            raise ValueError("incompatible graphics output requirements: " + required)
        return 1 if 1 in allowed else 2


@dataclass(frozen=True)
class VmRepetitionPlan:

    mode: str
    target: VmCase
    prerequisites: VmExecutionPlan
    complete: VmExecutionPlan

    @property
    def case_id(self) -> str:
        return self.target.case_id

    @property
    def prerequisite_ids(self) -> tuple[str, ...]:
        return self.prerequisites.case_ids


def declared_applications(cases: tuple[VmCase, ...]) -> tuple[str, ...] | None:
    """Returns None if any case omits applications so callers prepare the complete catalog instead
    of silently omitting payloads; repetition splits call this too so prerequisite subsets never
    inherit a larger plan's answer.
    """
    if not all(case.applications is not None for case in cases):
        return None
    return tuple(
        sorted(
            {
                application
                for case in cases
                for application in case.applications or ()
            }
        )
    )


def vm_case_identity(mode: str, case_id: str) -> str:
    """How `scripts/check_identity.py` names one declared VM case."""

    return f"vm:{mode}/{case_id}"


def resource_lifetime_violation(cases: Sequence[VmCase]) -> str | None:
    """Continuity resources stay in RunFixturePool custody from producer to last consumer without
    reopening, so every intermediate case (including a selected case's fixture-prerequisite closure)
    must declare ordinary scenario resources.
    """

    producer: dict[VmFixture, int] = {}
    last_use: dict[VmFixture, int] = {}
    for index, case in enumerate(cases):
        for fixture in case.provides:
            if VM_FIXTURE_SPECS[fixture].resource_kind is None:
                continue
            if fixture in producer:
                return "continuity has two declared producers"
            producer[fixture] = index
            last_use[fixture] = index
        for fixture in case.requires:
            if VM_FIXTURE_SPECS[fixture].resource_kind is None:
                continue
            if fixture not in producer:
                return "continuity consumer precedes its declared producer"
            last_use[fixture] = index
    for fixture, first in producer.items():
        span = cases[first:last_use[fixture] + 1]
        if any(case.resources is None for case in span):
            return "a continuity lifetime crosses a case without ordinary resource ownership"
    return None


CaseScope = Callable[[VmCase], AbstractContextManager[None]]
CaseOutcome = Callable[[str, str, str | None], None]


@dataclass(frozen=True)
class VmScenarioGraph:

    mode: str
    cases: tuple[VmCase, ...]

    def __post_init__(self) -> None:
        if not _CASE_ID.fullmatch(self.mode):
            raise ValueError(f"invalid VM mode identity {self.mode!r}")
        if not self.cases:
            raise ValueError(f"VM mode {self.mode} declares no cases")
        if all(case.kind == VmCaseKind.STRESS for case in self.cases):
            raise ValueError(f"VM mode {self.mode} declares no acceptance cases")

        cases_by_id: dict[str, VmCase] = {}
        fixture_provider: dict[VmFixture, str] = {}
        for case in self.cases:
            if (type(case.graphics_outputs) is not tuple or not case.graphics_outputs
                    or any(type(count) is not int or count not in (1, 2) for count in case.graphics_outputs)
                    or case.graphics_outputs != tuple(sorted(set(case.graphics_outputs)))):
                raise ValueError(f"VM case {case.case_id} has invalid graphics output requirements")
            if not isinstance(case.kind, VmCaseKind):
                raise ValueError(f"VM case {case.case_id} has an untyped kind")
            if case.resources is not None and type(case.resources) is not ScenarioResources:
                raise ValueError(f"VM case {case.case_id} has an untyped capability set")
            if case.resources is None and any(
                    isinstance(fixture, VmFixture) and VM_FIXTURE_SPECS[fixture].resource_kind is not None
                    for fixture in (*case.requires, *case.provides)):
                raise ValueError(f"VM case {case.case_id} needs ordinary resources for continuity fixtures")
            if (type(case.checks) is not tuple
                    or any(type(check) is not VmCheck or not valid_vm_case_id(check.check_id)
                           or not callable(check.function) for check in case.checks)
                    or len({check.check_id for check in case.checks}) != len(case.checks)):
                raise ValueError(f"VM case {self.mode}/{case.case_id} has invalid named checks")
            if not callable(case.function):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has no callable phase"
                )
            if not valid_vm_case_id(case.case_id):
                raise ValueError(
                    f"VM mode {self.mode} has invalid case identity {case.case_id!r}"
                )
            if case.case_id in cases_by_id:
                raise ValueError(
                    f"VM mode {self.mode} declares case {case.case_id} twice"
                )
            unknown_dependencies = set(case.depends_on) - cases_by_id.keys()
            if unknown_dependencies:
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} depends on later or unknown "
                    f"cases {sorted(unknown_dependencies)!r}"
                )
            if len(case.depends_on) != len(set(case.depends_on)):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} repeats a dependency"
                )
            if len(case.requires) != len(set(case.requires)):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} repeats a required fixture"
                )
            if len(case.provides) != len(set(case.provides)):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} repeats a provided fixture"
                )
            if any(
                not isinstance(fixture, VmFixture)
                for fixture in (*case.requires, *case.provides)
            ):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has an untyped fixture"
                )
            for fixture in case.provides:
                if fixture in fixture_provider:
                    raise ValueError(
                        f"VM fixture {fixture.value} is provided by both "
                        f"{fixture_provider[fixture]} and {case.case_id}"
                    )
                fixture_provider[fixture] = case.case_id
            if len(case.side_effects) != len(set(case.side_effects)):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} repeats a side effect"
                )
            if len(case.artifacts) != len(set(case.artifacts)):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} repeats an artifact class"
                )
            if any(
                not isinstance(effect, VmSideEffect) for effect in case.side_effects
            ):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has an untyped side effect"
                )
            if any(
                not isinstance(artifact, VmArtifact) for artifact in case.artifacts
            ):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has an untyped artifact"
                )
            if not isinstance(case.cleanup, VmCleanup):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has no typed cleanup owner"
                )
            if not isinstance(case.repetition, VmRepetition):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} has an untyped "
                    "repetition declaration"
                )
            if case.applications is not None:
                if not isinstance(case.applications, tuple) or any(
                    not valid_vm_application_id(application)
                    for application in case.applications
                ):
                    raise ValueError(
                        f"VM case {self.mode}/{case.case_id} declares an application "
                        "identifier no directory below apps/ could carry"
                    )
                if list(case.applications) != sorted(set(case.applications)):
                    raise ValueError(
                        f"VM case {self.mode}/{case.case_id} must declare its "
                        "applications once each, in order"
                    )

            parameters = tuple(inspect.signature(case.function).parameters.values())
            if any(
                parameter.kind
                not in (
                    inspect.Parameter.POSITIONAL_ONLY,
                    inspect.Parameter.POSITIONAL_OR_KEYWORD,
                )
                or parameter.default is not inspect.Parameter.empty
                for parameter in parameters
            ):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} must have only required "
                    "positional guest and fixture parameters"
                )
            if len(parameters) != 1 + len(case.requires):
                raise ValueError(
                    f"VM case {self.mode}/{case.case_id} declares "
                    f"{len(case.requires)} fixture inputs but its function accepts "
                    f"{max(0, len(parameters) - 1)}"
                )
            cases_by_id[case.case_id] = case

        for case in self.cases:
            closed_dependencies = self._dependency_ids(case.case_id, cases_by_id)
            if case.kind == VmCaseKind.ACCEPTANCE and any(
                cases_by_id[dependency].kind == VmCaseKind.STRESS
                for dependency in closed_dependencies
            ):
                raise ValueError(
                    f"VM acceptance case {case.case_id} depends on an opt-in stress case"
                )
            for fixture in case.requires:
                provider = fixture_provider.get(fixture)
                if provider is None:
                    raise ValueError(
                        f"VM case {self.mode}/{case.case_id} requires unprovided "
                        f"fixture {fixture.value}"
                    )
                if provider not in closed_dependencies:
                    raise ValueError(
                        f"VM case {self.mode}/{case.case_id} requires fixture "
                        f"{fixture.value} without depending on provider {provider}"
                    )

    @staticmethod
    def _dependency_ids(
        case_id: str, cases_by_id: dict[str, VmCase]
    ) -> set[str]:
        closed: set[str] = set()

        def visit(identity: str) -> None:
            for dependency in cases_by_id[identity].depends_on:
                if dependency not in closed:
                    closed.add(dependency)
                    visit(dependency)

        visit(case_id)
        return closed

    def case(self, case_id: str) -> VmCase:
        if not valid_vm_case_id(case_id):
            raise ValueError(
                "a VM diagnostic case must use at most 64 lowercase letters, "
                "digits, and single internal hyphens"
            )
        for case in self.cases:
            if case.case_id == case_id:
                return case
        choices = ", ".join(case.case_id for case in self.cases)
        raise ValueError(
            f"VM mode {self.mode} has no diagnostic case {case_id!r}; "
            f"choose one of: {choices}"
        )

    def plan(self, selected_case: str | Sequence[str] | None = None) -> VmExecutionPlan:
        """Returns the prerequisite closure in declared graph order (or whole mode when None),
        running shared prerequisites once across one guest.
        """

        if selected_case is None:
            targets: tuple[str, ...] = ()
        elif isinstance(selected_case, str):
            targets = (selected_case,)
        else:
            targets = tuple(selected_case)
            if not targets:
                raise ValueError(f"VM mode {self.mode} was asked for an empty case selection")
            if len(set(targets)) != len(targets):
                raise ValueError(f"VM mode {self.mode} was asked to select one case twice")
        if not targets:
            selected = tuple(case for case in self.cases if case.kind == VmCaseKind.ACCEPTANCE)
        else:
            cases_by_id = {case.case_id: case for case in self.cases}
            included: set[str] = set()
            for identity in targets:
                target = self.case(identity)
                included |= self._dependency_ids(target.case_id, cases_by_id)
                included.add(target.case_id)
            selected = tuple(
                case for case in self.cases if case.case_id in included
            )
        ordered_targets = tuple(case.case_id for case in self.cases if case.case_id in targets)

        def unique(values: Iterator[Enum]) -> tuple:
            return tuple(dict.fromkeys(values))

        return VmExecutionPlan(
            mode=self.mode,
            selected_case="+".join(ordered_targets) if ordered_targets else None,
            selected_cases=ordered_targets,
            cases=selected,
            fixtures=unique(
                fixture for case in selected for fixture in case.provides
            ),
            side_effects=unique(
                effect for case in selected for effect in case.side_effects
            ),
            artifacts=unique(
                artifact for case in selected for artifact in case.artifacts
            ),
            cleanup=unique(case.cleanup for case in selected),
            applications=declared_applications(selected),
        )

    def repetition_plan(self, selected_case: str) -> VmRepetitionPlan:
        """Splits a case into a one-time prerequisite run (snapshotted before the target's side
        effects) and the repeated target; refuses unrepeatable cases by name and reason rather than
        repeating unsoundly.
        """

        complete = self.plan(selected_case)
        resources = [fixture.value for case in complete.cases
                     for fixture in (*case.requires, *case.provides)
                     if VM_FIXTURE_SPECS[fixture].resource_kind is not None]
        if resources:
            raise ValueError(
                f"VM case {self.mode}/{selected_case} resource-bearing repetition requires "
                "its snapshot ownership transaction: " + ", ".join(dict.fromkeys(resources)))
        live = [fixture.value for case in complete.cases
                for fixture in (*case.requires, *case.provides)
                if VM_FIXTURE_SPECS[fixture].live_evidence]
        if live:
            raise ValueError(
                f"VM case {self.mode}/{selected_case} carries live observation evidence "
                "which a guest snapshot cannot restore: " + ", ".join(dict.fromkeys(live)))
        target = complete.cases[-1]
        if target.case_id != selected_case:
            raise RuntimeError(
                f"VM mode {self.mode} planned {complete.case_ids} for "
                f"{selected_case}, which is not its last case"
            )
        expired = [
            fixture.value
            for fixture in target.requires
            if VM_FIXTURE_VALIDITY[fixture] is not VmFixtureValidity.SNAPSHOT_STABLE
        ]
        if expired:
            raise ValueError(
                f"VM case {self.mode}/{selected_case} requires {expired}, "
                "whose values expire with host wall time rather than being "
                "restored with the guest. Repeating the case would hand every "
                "repetition after the first a deadline that has already "
                "passed."
            )
        prerequisites = replace(
            complete,
            cases=complete.cases[:-1],
            fixtures=tuple(
                fixture
                for case in complete.cases[:-1]
                for fixture in case.provides
            ),
            side_effects=tuple(
                dict.fromkeys(
                    effect
                    for case in complete.cases[:-1]
                    for effect in case.side_effects
                )
            ),
            artifacts=tuple(
                dict.fromkeys(
                    artifact
                    for case in complete.cases[:-1]
                    for artifact in case.artifacts
                )
            ),
            cleanup=tuple(
                dict.fromkeys(case.cleanup for case in complete.cases[:-1])
            ),
            applications=declared_applications(complete.cases[:-1]),
        )
        return VmRepetitionPlan(
            mode=self.mode,
            target=target,
            prerequisites=prerequisites,
            complete=complete,
        )

    def execute(
        self,
        guest: object,
        plan: VmExecutionPlan,
        case_scope: CaseScope | None = None,
        *,
        case_outcome: CaseOutcome | None = None,
        case_started: Callable[[str], None] | None = None,
    ) -> dict[VmFixture, object]:
        if plan.mode != self.mode:
            raise ValueError(
                f"VM execution plan for {plan.mode} cannot run as {self.mode}"
            )
        selection = plan.selected_cases or (
            (plan.selected_case,) if plan.selected_case is not None else None
        )
        declared = self.plan(selection).cases
        selected_ids = set(plan.case_ids)
        if plan.cases != tuple(case for case in declared if case.case_id in selected_ids):
            raise ValueError("VM execution must preserve the declared case order")
        from .continuity_pool import RunFixturePool
        if any(VM_FIXTURE_SPECS[fixture].resource_kind is not None
               for case in plan.cases for fixture in (*case.requires, *case.provides)):
            if plan.cases != declared:
                raise ValueError("resource execution requires the exact declared plan closure")
        values: dict[VmFixture, object] = {}
        job_trace.plan([f"{self.mode}: {case.case_id}" for case in plan.cases])
        import test_capabilities
        from gate_test_progress import TestObserver

        policy = test_capabilities.load()
        cases = plan.cases
        capabilities = {}
        if any(entry["runner"] == "vm" and entry["mode"] == self.mode
               and any(case.case_id == entry["case"] for case in cases) for entry in policy.skips):
            from .guest_recipes import selected_guest_recipe

            capabilities = selected_guest_recipe().capabilities
            observer = TestObserver()
            try:
                if case_outcome is not None:
                    for case in cases:
                        decision = policy.decision("vm", capabilities,
                                                   mode=self.mode, case=case.case_id)
                        if decision:
                            case_outcome(case.case_id, "skipped", decision["reason"])
                cases = test_capabilities.vm_selection(cases, self.mode, capabilities,
                                                       policy=policy, observer=observer)
            finally:
                # The graph's ordinary spans still belong to this same trace.
                import os
                os.environ.update(observer.environment)
        scope = case_scope or (lambda _case: nullcontext())
        with RunFixturePool(guest, replace(plan, cases=cases)) as fixture_pool:
            for case in cases:
                if case_started is not None:
                    case_started(case.case_id)
                fixture_pool.enter_case_scope(case)
                try:
                    arguments = [values[fixture] for fixture in case.requires]
                    with job_trace.span(f"{self.mode}: {case.case_id}", kind="vm",
                                            check=vm_case_identity(self.mode, case.case_id)), scope(case):
                        with test_capabilities.vm_check_scope(self.mode, case, capabilities, policy=policy):
                            result = case.invoke(guest, *arguments, _fixture_pool=fixture_pool)
                        values.update(case.returned_fixtures(result))
                except BaseException as failure:
                    fixture_pool.abort_scope(case, failure)
                    if case_outcome is not None:
                        from .core import HostUnavailable
                        import host_storage
                        outcome = ("host-unavailable" if isinstance(failure, HostUnavailable) or host_storage.storage_error(failure)
                                   else "failed" if isinstance(failure, Exception) else "interrupted")
                        case_outcome(case.case_id, outcome, str(failure))
                    raise
                if case_outcome is not None:
                    case_outcome(case.case_id, "passed", None)
        return values

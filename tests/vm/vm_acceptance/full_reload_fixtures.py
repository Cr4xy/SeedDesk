"""Data contracts for reload-VT tests; ordinary code receives no Guest, shell, monitor, journal
follower, screendump, or input transport. Declared physical experiments complete only on observed
outcome (journal, VT, cursor), never bare input acknowledgment.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


class ReloadPhase(Enum):
    """Which committed generation ``Super+W`` is asked to activate."""

    #: The app-only candidate whose only changed bytes are one repository app.
    APP = "app"
    #: The canonical bundle, returned to after a software preview was activated.
    CANONICAL = "canonical"


class RejectTarget(Enum):
    """Which artifact a reload is tampered in so the broker must refuse it."""

    #: Mutated content-addressed app bundle in the staged generation; tampered desktop binary and
    #: other broker-refused candidates (leaving generation and clients standing) are tested in
    #: headless reload.rs.
    MUTATOR_BUNDLE = "mutator-bundle"


class VtRoundTrip(Enum):

    #: A single ``chvt`` away and back through the privileged controller.
    EXTERNAL = "external"
    #: A rapid ``chvt`` away and back that observes the foreign VT under a trap.
    RAPID = "rapid"


class ReloadVtExperiment(Enum):

    COMMIT_RELOAD = "commit a staged generation with Super+W and see it activate"
    REJECT_RELOAD = "commit a tampered generation with Super+W and see it refused"
    TYPE_RELOAD_MARKER = "type a marker into the preserved terminal after a hot reload"
    BEGIN_REMOTE_INPUT = "approve the input endpoint whose real VT revocation is tested"
    BEGIN_SCREENCAST = "approve a screencast of the desktop with the person's own pointer"
    POSITION_POINTER = "move the emulated pointer into the stable area below the terminal"
    LEAVE_AND_RESUME_VT = "hand VT9 to the host session and resume SeedDesk on it"
    EXTERNAL_VT_ROUNDTRIP = "drive an externally initiated chvt round trip and resume on VT9"


@dataclass(frozen=True)
class ReloadVtSession:

    allocation: str


@dataclass(frozen=True)
class CommitReload:

    session: ReloadVtSession
    phase: ReloadPhase


@dataclass(frozen=True)
class RejectReload:

    session: ReloadVtSession
    target: RejectTarget


@dataclass(frozen=True)
class TypeReloadMarker:

    session: ReloadVtSession


@dataclass(frozen=True)
class BeginRemoteInput:
    """Approve one public remote input session before the external VT departure."""

    session: ReloadVtSession
    lifetime_seconds: float


@dataclass(frozen=True)
class BeginScreencast:
    """Request and pointer-approve the screencast picker, then hold the stream open in the fixture
    owner to verify reload continuity.
    """

    session: ReloadVtSession


@dataclass(frozen=True)
class PositionPointer:
    """Place the complete cursor below the terminal and read its drawn hotspot."""

    session: ReloadVtSession
    #: The FULL_TYPED reference frame naming the primary scanout geometry.
    reference: object


@dataclass(frozen=True)
class LeaveAndResumeVt:
    """Hand VT9 to the host session with the display chord, then resume on VT9."""

    session: ReloadVtSession


@dataclass(frozen=True)
class ExternalVtRoundTrip:
    """Drive one externally initiated ``chvt`` round trip and resume on VT9."""

    session: ReloadVtSession
    kind: VtRoundTrip


class ReloadVtFixtures(Protocol):
    """No command strings, arbitrary paths, journal text, frames or input transport."""

    def prepare(self, terminal: WindowRef, *, deadline: Deadline) -> ReloadVtSession: ...

    def stage_app_candidate(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def require_app_only_reload(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def stream_continued(self, session: ReloadVtSession, *,
                         require_no_portal_ui: bool = False, deadline: Deadline) -> None: ...

    def close_screencast(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def publish_preview(self, session: ReloadVtSession, normal_applications: str,
                        normal_catalog: str, *, deadline: Deadline) -> None: ...

    def activate_preview(self, session: ReloadVtSession, normal_catalog: str,
                        *, deadline: Deadline) -> None: ...

    def confirm_preview(self, session: ReloadVtSession, normal_catalog: str,
                       *, deadline: Deadline) -> None: ...

    def require_preview_worker(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def require_canonical_worker(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def tamper_bundle(self, session: ReloadVtSession, target: RejectTarget,
                     normal_applications: str, *, deadline: Deadline) -> None: ...

    def require_reject_survived(self, session: ReloadVtSession, target: RejectTarget,
                              *, deadline: Deadline) -> None: ...

    def require_vt_lifecycle_logged(self, session: ReloadVtSession, *, deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...

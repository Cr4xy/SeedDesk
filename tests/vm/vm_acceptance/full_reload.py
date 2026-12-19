"""
Full-mode VT, session, and generation-reload phase; bundle rejection semantics run in
src/compositor/headless/reload.rs.
Covers controller staging/publication/activation/confirmation, approved screencast continuity across
reloads, and VT9 with libseat/chvt under generous stall-only context.deadline bounds.
"""
from __future__ import annotations

from .full_reload_fixtures import (
    BeginRemoteInput, BeginScreencast, CommitReload, ExternalVtRoundTrip, LeaveAndResumeVt, PositionPointer,
    RejectReload, ReloadPhase, ReloadVtExperiment, RejectTarget, TypeReloadMarker, VtRoundTrip,
)
from .operation_executor import ScenarioContext


def full_reload_and_vt_phase(
    context: ScenarioContext, frame, lifecycle_log, normal_applications, normal_catalog, typed,
    terminal_ref,
):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline
    preparation = deadline(30)
    terminal = context.continuity.window(terminal_ref, deadline=preparation)
    session = fixtures.prepare(terminal, deadline=preparation)

    def commit(phase):
        experiments.run(ReloadVtExperiment.COMMIT_RELOAD, CommitReload(session, phase),
                        deadline=deadline(60))

    def reject(target):
        experiments.run(ReloadVtExperiment.REJECT_RELOAD, RejectReload(session, target),
                        deadline=deadline(60))

    def stream_continued(*, require_no_portal_ui=False):
        # The same original bound covers arming, one terminal command and the
        # resulting capture; buffered delivery cannot stand in for new pixels.
        bound = deadline(60)
        experiments.run(ReloadVtExperiment.TYPE_RELOAD_MARKER, TypeReloadMarker(session),
                        deadline=bound)
        fixtures.stream_continued(session, require_no_portal_ui=require_no_portal_ui,
                                  deadline=bound)

    fixtures.stage_app_candidate(session, deadline=deadline(30))
    commit(ReloadPhase.APP)
    fixtures.require_app_only_reload(session, deadline=deadline(30))
    experiments.run(ReloadVtExperiment.TYPE_RELOAD_MARKER, TypeReloadMarker(session),
                    deadline=deadline(30))

    experiments.run(ReloadVtExperiment.BEGIN_SCREENCAST, BeginScreencast(session),
                    deadline=deadline(60))
    fixtures.publish_preview(session, normal_applications, normal_catalog, deadline=deadline(45))
    fixtures.activate_preview(session, normal_catalog, deadline=deadline(45))
    stream_continued()
    fixtures.confirm_preview(session, normal_catalog, deadline=deadline(45))
    fixtures.require_preview_worker(session, deadline=deadline(30))
    commit(ReloadPhase.CANONICAL)
    fixtures.require_canonical_worker(session, deadline=deadline(30))
    stream_continued()

    fixtures.tamper_bundle(session, RejectTarget.MUTATOR_BUNDLE, normal_applications,
                           deadline=deadline(30))
    reject(RejectTarget.MUTATOR_BUNDLE)
    fixtures.require_reject_survived(session, RejectTarget.MUTATOR_BUNDLE, deadline=deadline(30))
    stream_continued(require_no_portal_ui=True)
    fixtures.close_screencast(session, deadline=deadline(30))

    experiments.run(ReloadVtExperiment.POSITION_POINTER, PositionPointer(session, typed),
                    deadline=deadline(45))
    experiments.run(ReloadVtExperiment.LEAVE_AND_RESUME_VT, LeaveAndResumeVt(session),
                    deadline=deadline(90))
    fixtures.require_vt_lifecycle_logged(session, deadline=deadline(30))

    remote_start = deadline(60)
    # The owned helper spans these two existing operation budgets; it must not
    # expire at the end of approval while the VT experiment still owns it.
    lifetime = remote_start.remaining + deadline(90).remaining
    experiments.run(ReloadVtExperiment.BEGIN_REMOTE_INPUT, BeginRemoteInput(session, lifetime),
                    deadline=remote_start)

    experiments.run(ReloadVtExperiment.EXTERNAL_VT_ROUNDTRIP,
                    ExternalVtRoundTrip(session, VtRoundTrip.EXTERNAL), deadline=deadline(90))
    experiments.run(ReloadVtExperiment.EXTERNAL_VT_ROUNDTRIP,
                    ExternalVtRoundTrip(session, VtRoundTrip.RAPID), deadline=deadline(90))

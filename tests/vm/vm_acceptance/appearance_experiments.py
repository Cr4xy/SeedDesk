from dataclasses import dataclass

from .appearance_fixtures import AppearanceExperiment, LockAppearance, ReloadAppearance
from .journal import journal_event_count, journal_events, journal_snapshot, wait_for_journal
from .keyboard import press_key
from .operation import operation_scope
from .reload_refusal import guest_io_stall_microseconds, repeat_starved_refusals
from .terminal import unlock_session_if_needed
from .visual import ppm_color_count, ppm_summary, settle_frame
from .visual_constants import LOCK_CURTAIN_COLOR


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_appearance_experiments(guest, backend):
    def lock(parameters, *, deadline):
        backend.assert_saved(parameters.saved, deadline)
        with operation_scope(deadline, guest=guest):
            press_key(guest, "meta_l-l")
            settle_frame(guest, "appearance-independent-lock", lambda frame:
                ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2) > ppm_summary(frame)[0] * 0.9,
                deadline_seconds=deadline.remaining)

    def pam_unlock(parameters, *, deadline):
        backend.assert_saved(parameters.saved, deadline)
        with operation_scope(deadline, guest=guest):
            # This helper first captures and requires the actual lock curtain,
            # then retains its original 45-second prompt and 30-second scanout waits.
            if not unlock_session_if_needed(guest, "appearance-independent-lock"):
                raise RuntimeError("the chosen lock background prevented ordinary PAM unlock")

    def reload(parameters, *, deadline):
        backend.resolve_reload(parameters.candidate)

        def press_reload():
            # The broker says which of the two ended the reload, activation or
            # refusal, and a refusal ends the wait at once with its words.
            before = journal_snapshot(guest)
            activated = journal_event_count(before, "desktop_generation_activated")
            refused = journal_event_count(before, "desktop_reload_failed")
            press_key(guest, "meta_l-w")
            log, completed = wait_for_journal(guest, before, lambda log:
                journal_event_count(log, "desktop_generation_activated") > activated
                or journal_event_count(log, "desktop_reload_failed") > refused, deadline.remaining)
            if not completed:
                raise RuntimeError("the owned Appearance generation did not activate")
            if journal_event_count(log, "desktop_generation_activated") > activated:
                return None
            failures = journal_events(log, "desktop_reload_failed")
            if not failures:
                return "the broker recorded a refused reload this harness could not read"
            return failures[-1].get("error", "the broker named no cause")

        with operation_scope(deadline, guest=guest):
            repeat_starved_refusals(
                press_reload, lambda: guest_io_stall_microseconds(guest),
                lambda: deadline.check("Appearance generation reload"),
                "the owned Appearance generation")

    return {
        AppearanceExperiment.PRIVACY_LOCK: ExperimentBinding(LockAppearance, lock),
        AppearanceExperiment.PAM_UNLOCK: ExperimentBinding(LockAppearance, pam_unlock),
        AppearanceExperiment.RELOAD: ExperimentBinding(ReloadAppearance, reload),
    }

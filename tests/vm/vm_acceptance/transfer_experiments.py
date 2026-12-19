from dataclasses import dataclass

from .application_focus import focus_owned_window

from .journal import journal_event_count, journal_events, journal_snapshot, wait_for_journal
from .keyboard import press_key, switch_display_vt
from .operation import operation_scope
from .reload_refusal import guest_io_stall_microseconds, repeat_starved_refusals
from .transfer_fixtures import TransferExperiment, TransferFocus, TransferReload, TransferSetup, TransferUnplug
from .visual import ppm_color_count, settle_frame
from .visual_constants import MENU_BAR_COLOR


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_transfer_experiments(guest, backend):
    def display(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            switch_display_vt(guest, 'ctrl-alt-f9')
            settle_frame(guest, 'transfer-session', lambda frame:
                         ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
                         deadline_seconds=deadline.remaining)
        backend.display_observed(parameters.session)

    def focus(parameters, *, deadline):
        instance = backend.owned_window(parameters.session, parameters.window, deadline)
        focus_owned_window(guest, instance, deadline=deadline)

    def attach(parameters, *, deadline):
        return backend.attach(parameters.session, deadline=deadline)

    def unplug(parameters, *, deadline):
        backend.unplug(parameters.device, deadline=deadline)

    def reload(parameters, *, deadline):
        backend.prepare_reload(parameters.session, deadline)
        def press_reload():
            before = journal_snapshot(guest)
            activated = journal_event_count(before, 'desktop_generation_activated')
            refused = journal_event_count(before, 'desktop_reload_failed')
            press_key(guest, 'meta_l-w')
            log, completed = wait_for_journal(guest, before, lambda value:
                journal_event_count(value, 'desktop_generation_activated') > activated
                or journal_event_count(value, 'desktop_reload_failed') > refused, deadline.remaining)
            if not completed:
                raise RuntimeError('the staged transfer desktop reload has no terminal broker result')
            if journal_event_count(log, 'desktop_generation_activated') > activated:
                return None
            failures = journal_events(log, 'desktop_reload_failed')
            return failures[-1].get('error', 'the broker named no cause') if failures else 'unreadable broker refusal'
        with operation_scope(deadline, guest=guest):
            # The shared helper repeats only a positively recorded, precommit
            # starvation refusal. Unknown delivery or a stuck attempt is fatal.
            repeat_starved_refusals(press_reload, lambda: guest_io_stall_microseconds(guest),
                                   lambda: deadline.check('the transfer desktop reload'),
                                   'the owned transfer desktop generation')
        backend.assert_retained(parameters.mount, deadline)

    return {TransferExperiment.DISPLAY: ExperimentBinding(TransferSetup, display),
            TransferExperiment.FOCUS: ExperimentBinding(TransferFocus, focus),
            TransferExperiment.ATTACH: ExperimentBinding(TransferSetup, attach),
            TransferExperiment.UNPLUG: ExperimentBinding(TransferUnplug, unplug),
            TransferExperiment.RELOAD: ExperimentBinding(TransferReload, reload)}

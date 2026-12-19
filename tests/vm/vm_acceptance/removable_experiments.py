from dataclasses import dataclass

from .keyboard import switch_display_vt
from .operation import operation_scope
from .removable_fixtures import AttachMedia, DisplayMedia, MediaExperiment, UnplugMedia
from .visual import ppm_color_count, settle_frame
from .visual_constants import MENU_BAR_COLOR


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_removable_experiments(guest, backend):
    def display(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            switch_display_vt(guest, 'ctrl-alt-f9')
            settle_frame(guest, 'removable-session', lambda frame:
                         ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
                         deadline_seconds=deadline.remaining)
            backend.display_observed(parameters.session)

    def attach(parameters, *, deadline):
        return backend.attach_usb(parameters.session, deadline=deadline)

    def unplug(parameters, *, deadline):
        backend.unplug_usb(parameters.media, deadline=deadline)

    return {MediaExperiment.DISPLAY_VT_RELEASE: ExperimentBinding(DisplayMedia, display),
            MediaExperiment.ATTACH_USB: ExperimentBinding(AttachMedia, attach),
            MediaExperiment.UNPLUG_USB: ExperimentBinding(UnplugMedia, unplug)}

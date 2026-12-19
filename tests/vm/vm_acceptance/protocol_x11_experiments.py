from __future__ import annotations
from .operation import operation_scope
from .protocol_clients import (
    verify_the_managed_x_server_is_the_one_seeddesk_built,
    verify_the_x_server_runs_in_its_sandbox,
)
from .xwayland import verify_the_clipboard_crosses_display_servers, verify_x11_file_drag_and_drop
from .full_protocols_fixtures import ProtocolExperiment, ProtocolStep
from .experiment_binding import ExperimentBinding


def bind_protocol_x11_experiments(guest, backend):
    def x11_application(parameters, *, deadline):
        backend.verify_x11_application(deadline=deadline)

    def only_verify(verify):
        def handler(parameters, *, deadline):
            with operation_scope(deadline, guest=guest):
                verify(guest)
        return handler

    def clipboard(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            verify_the_clipboard_crosses_display_servers(
                guest, started_before=backend.terminal_launch_baseline(), deadline=deadline)

    return {
        ProtocolExperiment.X11_APPLICATION: ExperimentBinding(ProtocolStep, x11_application),
        ProtocolExperiment.MANAGED_X_SERVER: ExperimentBinding(ProtocolStep, only_verify(verify_the_managed_x_server_is_the_one_seeddesk_built)),
        ProtocolExperiment.X_SERVER_SANDBOX: ExperimentBinding(ProtocolStep, only_verify(verify_the_x_server_runs_in_its_sandbox)),
        ProtocolExperiment.CLIPBOARD_CROSSES_DISPLAY_SERVERS: ExperimentBinding(ProtocolStep, clipboard),
        ProtocolExperiment.X11_DRAG_AND_DROP: ExperimentBinding(ProtocolStep, only_verify(verify_x11_file_drag_and_drop)),
        ProtocolExperiment.GTK_COLOR_CHOOSER: ExperimentBinding(ProtocolStep, lambda parameters, *, deadline: backend.verify_gtk_color_chooser(deadline=deadline)),
    }

from __future__ import annotations
from .operation import operation_scope
from .portals import application_bus_address
from .capture_portals import verify_application_capture_portals
from .full_protocols_fixtures import ProtocolExperiment, ProtocolStep
from .experiment_binding import ExperimentBinding


def bind_protocol_capture_experiments(guest, backend):
    def capture_portals(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            desktop_uid = guest.ssh("id -u seedtest").stdout.strip()
            terminal_bus = application_bus_address(guest, "/app-seedterm( |$)")
            verify_application_capture_portals(guest, desktop_uid, terminal_bus)

    return {
        ProtocolExperiment.CAPTURE_PORTALS: ExperimentBinding(ProtocolStep, capture_portals),
    }

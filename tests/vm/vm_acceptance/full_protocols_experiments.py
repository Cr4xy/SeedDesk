"""Compatibility composition of the focused experiment tables."""
from .experiment_binding import ExperimentBinding
from .protocol_terminal_experiments import bind_protocol_terminal_experiments
from .protocol_scene_experiments import bind_protocol_scene_experiments
from .protocol_capture_experiments import bind_protocol_capture_experiments
from .protocol_x11_experiments import bind_protocol_x11_experiments
from .protocol_scene_experiments import verify_virtual_desktop_scanout


def bind_protocols_experiments(guest, backend):
    return {
        **bind_protocol_terminal_experiments(guest, backend),
        **bind_protocol_scene_experiments(guest, backend),
        **bind_protocol_capture_experiments(guest, backend),
        **bind_protocol_x11_experiments(guest, backend),
    }

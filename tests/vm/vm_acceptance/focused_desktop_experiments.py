"""Compatibility composition of the focused experiment tables."""
from .experiment_binding import ExperimentBinding
from .desktop_shell_experiments import bind_desktop_shell_experiments
from .desktop_terminal_experiments import bind_desktop_terminal_experiments
from .desktop_services_experiments import bind_desktop_services_experiments
from .desktop_accounts_experiments import bind_desktop_accounts_experiments
from .desktop_reload_experiments import bind_desktop_reload_experiments
from .desktop_services_experiments import (
    _has_hardware_vulkan_device, polkit_prompt_drawn, verify_session_polkit_authentication,
)


def bind_focused_desktop_experiments(guest, backend):
    return {
        **bind_desktop_shell_experiments(guest, backend),
        **bind_desktop_terminal_experiments(guest, backend),
        **bind_desktop_services_experiments(guest, backend),
        **bind_desktop_accounts_experiments(guest, backend),
        **bind_desktop_reload_experiments(guest, backend),
    }

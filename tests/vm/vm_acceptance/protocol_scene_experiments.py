from __future__ import annotations
import json
from .core import require
from .network_attribution import verify_application_network_activity_is_attributed
from .keyboard import press_key
from .operation import operation_scope
from .shell_session import (
    verify_application_context_menu, verify_a_window_can_stand_across_two_screens,
    verify_a_window_stands_on_the_rectangle_it_was_given,
    verify_every_process_of_a_launch_names_the_application_it_belongs_to,
    verify_the_focused_window_wears_a_border,
)
from .visual import active_desktop_number, settle_frame
from .visual_constants import SECOND_DISPLAY_DEVICE, SEEDTERM_APPLICATION_ID
from .protocol_clients import (
    verify_a_client_can_hold_the_pointer, verify_touch_devices_reach_a_client,
)
from .full_protocols_fixtures import ProtocolExperiment, ProtocolStep
from .experiment_binding import ExperimentBinding

def verify_virtual_desktop_scanout(guest, initial_observation, *, deadline):
    """Tests physical two-output bar scanout across virtual desktops and restores the original
    terminal needed by later steps; delayed launch, per-desktop visibility, focus, and closure
    policy run in headless tests.
    """

    def observe():
        return json.loads(guest.ssh("/opt/seeddesk/seeddeskctl observe-desktop").stdout)

    def terminals(observation):
        return [
            window
            for window in observation.get("windows", [])
            if window.get("application_id") == SEEDTERM_APPLICATION_ID
            and window.get("mapped") is True
        ]

    original = terminals(initial_observation)
    require(
        initial_observation.get("windows_complete") is True
        and initial_observation.get("session_id")
        and len(original) == 1
        and original[0].get("shown") is True
        and original[0].get("focused") is True
        and isinstance(original[0].get("launch_serial"), int),
        f"desktop 1 did not begin with one visible focused terminal: {original!r}",
        "start the virtual-desktop check from the terminal already established by the full scenario",
        "/opt/seeddesk/seeddeskctl observe-desktop",
    )
    original_window = int(original[0]["id"])

    press_key(guest, "meta_l-f2")
    desktop_two = settle_frame(
        guest, "virtual-desktop-two-empty", lambda frame: active_desktop_number(frame) == 2,
        interval=0.1, deadline_seconds=deadline.remaining)
    # Each display switches its own desktop: the key switches the first one,
    # which holds the keyboard, and the second keeps showing desktop 1.
    desktop_two_second = settle_frame(
        guest, "virtual-desktop-other-display-unchanged",
        lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE, interval=0.1, deadline_seconds=deadline.remaining)
    require(
        active_desktop_number(desktop_two) == 2
        and active_desktop_number(desktop_two_second) == 1,
        "desktop 2 did not replace desktop 1 on the monitor holding the keyboard alone",
        "name the desktop each monitor's bar shows, switching only the current monitor",
        f"open {desktop_two} and {desktop_two_second}",
    )

    press_key(guest, "meta_l-f1")
    restored_one = settle_frame(
        guest, "virtual-desktop-one-final", lambda frame: active_desktop_number(frame) == 1,
        interval=0.1, deadline_seconds=deadline.remaining)
    restored_one_second = settle_frame(
        guest, "virtual-desktop-one-final-second", lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE, interval=0.1, deadline_seconds=deadline.remaining)
    final = observe()
    final_original = [
        window for window in terminals(final) if window.get("id") == original_window
    ]
    require(
        final.get("windows_complete") is True
        and final.get("session_id") == initial_observation["session_id"]
        and active_desktop_number(restored_one) == 1
        and active_desktop_number(restored_one_second) == 1
        and len(final_original) == 1
        and final_original[0].get("launch_serial") == original[0]["launch_serial"]
        and final_original[0].get("shown") is True
        and final_original[0].get("focused") is True,
        "returning from desktop 2 did not restore the original focused terminal and desktop 1 on both monitors: "
        f"{terminals(final)!r}",
        "show desktop 1 on every monitor with the original terminal ready for the next step",
        f"open {restored_one} and {restored_one_second}; /opt/seeddesk/seeddeskctl observe-desktop",
    )

def bind_protocol_scene_experiments(guest, backend):
    def only_verify(verify):
        def handler(parameters, *, deadline):
            with operation_scope(deadline, guest=guest):
                verify(guest)
        return handler

    def virtual_desktop_scanout(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            verify_virtual_desktop_scanout(
                guest, backend.initial_observation(), deadline=bound)

    def network_attribution(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            backend.focus_network_terminal(deadline=bound)
            verify_application_network_activity_is_attributed(guest)
            backend.close_network_observer(deadline=bound)

    return {
        ProtocolExperiment.CONTEXT_MENU: ExperimentBinding(ProtocolStep, only_verify(verify_application_context_menu)),
        ProtocolExperiment.TOUCH_INPUT: ExperimentBinding(ProtocolStep, only_verify(verify_touch_devices_reach_a_client)),
        ProtocolExperiment.HOLD_POINTER: ExperimentBinding(ProtocolStep, only_verify(verify_a_client_can_hold_the_pointer)),
        ProtocolExperiment.NETWORK_ATTRIBUTION: ExperimentBinding(ProtocolStep, network_attribution),
        ProtocolExperiment.LAUNCH_PROCESS_NAMES: ExperimentBinding(ProtocolStep, only_verify(verify_every_process_of_a_launch_names_the_application_it_belongs_to)),
        ProtocolExperiment.WINDOW_RECTANGLE: ExperimentBinding(ProtocolStep, only_verify(verify_a_window_stands_on_the_rectangle_it_was_given)),
        ProtocolExperiment.FOCUSED_BORDER: ExperimentBinding(ProtocolStep, only_verify(verify_the_focused_window_wears_a_border)),
        ProtocolExperiment.TWO_SCREENS: ExperimentBinding(ProtocolStep, only_verify(verify_a_window_can_stand_across_two_screens)),
        ProtocolExperiment.VIRTUAL_DESKTOP_SCANOUT: ExperimentBinding(ProtocolStep, virtual_desktop_scanout),
    }

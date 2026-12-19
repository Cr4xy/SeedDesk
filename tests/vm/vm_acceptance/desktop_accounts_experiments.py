from __future__ import annotations
from .guest_recipes import selected_guest_recipe
from .interactive import press_control
from .semantic_operations import Selector
from .focused_desktop_fixtures import AccountLogOut
from .keyboard import press_key, type_text
from .operation import operation_scope
from .focused_desktop_fixtures import (
    AccountLock, DisplayManagerReturn, DisplayManagerLogout, FocusedDesktopExperiment,
)
from .experiment_binding import ExperimentBinding


def bind_desktop_accounts_experiments(guest, backend):
    def account_log_out(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            press_key(guest, "meta_l")
            press_control(guest, Selector("seeddesk-desktop", "button", "Log out"),
                complete=lambda node, inventory: any(
                    item.get("label") == "Log out confirmation panel"
                    for source in inventory.get("sources", [])
                    if source.get("application_id") == "seeddesk-desktop"
                    for item in source.get("nodes", [])))
            # The confirmed panel defaults to Cancel. Choose its adjacent
            # logout action once; the fixture then observes complete teardown.
            press_key(guest, "right")
            press_key(guest, "ret")

    def account_lock(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            if parameters.locked:
                press_key(guest, "meta_l-l")
                backend.scratch["account_broker_owner"].require_locked(True, deadline=deadline)
            else:
                backend._bridge.ensure_unlocked(deadline=deadline)
                backend.scratch["account_broker_owner"].require_locked(False, deadline=deadline)

    def display_manager_return(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            owner = backend.scratch["account_broker_owner"]
            press_key(guest, "meta_l-l")
            owner.require_locked(True, deadline=deadline)
            guest.ssh('gdbus call --system --dest org.freedesktop.DisplayManager --object-path /org/freedesktop/DisplayManager/Seat0 --method org.freedesktop.DisplayManager.Seat.SwitchToGreeter')
            owner.await_greeter(deadline=deadline)
            owner.await_password(deadline=deadline)
            owner.capture_greeter('greeter-before-authentication', deadline=deadline)
            # GTK's focused password field and LightDM's selected PAM account
            # have both been observed before sending any authentication input.
            type_text(guest, selected_guest_recipe().password)
            press_key(guest, "ret")
            owner.capture_greeter('greeter-after-input', deadline=deadline)
            owner.returned_unlocked(deadline=deadline)

    def display_manager_logout(parameters, *, deadline):
        from .session_logout import open_start_session_confirmation
        with operation_scope(deadline, guest=guest):
            open_start_session_confirmation(guest, "display-manager-log-out", "Log out")
            press_key(guest, "right")
            press_key(guest, "ret")
            backend.scratch["account_broker_owner"].logout(deadline=deadline)

    return {
        FocusedDesktopExperiment.ACCOUNT_LOG_OUT: ExperimentBinding(AccountLogOut, account_log_out),
        FocusedDesktopExperiment.ACCOUNT_LOCK: ExperimentBinding(AccountLock, account_lock),
        FocusedDesktopExperiment.DISPLAY_MANAGER_RETURN: ExperimentBinding(DisplayManagerReturn, display_manager_return),
        FocusedDesktopExperiment.DISPLAY_MANAGER_LOGOUT: ExperimentBinding(DisplayManagerLogout, display_manager_logout),
    }

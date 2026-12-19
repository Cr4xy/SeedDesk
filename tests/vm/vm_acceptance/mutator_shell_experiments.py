"""Input-bearing experiments for the Mutator shell scenario (run under the experiment grant, which
FIXTURE refuses); each interleaves input with observation using the enclosing operation deadline and
waits for exact launch, menu row, or process retirement.
"""
from __future__ import annotations

from dataclasses import dataclass
import re
import shlex

from .causal_wait import ConditionExpired, await_condition
from .configuration import CODEX_CHAT_MODEL
from .core import require
from .keyboard import press_key
from .journal import journal_event_count, journal_snapshot
from .mutator_chat import (
    start_chat_with_model,
)
from .mutator_process import (
    mutator_guardian_pids,
)
from .mutator_ui import open_the_mutator_window
from .operation import operation_scope
from .pointer import (
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
    steer_pointer,
)
from .shell_window import verify_bar_tab_menu
from .visual import (
    color_bounds,
    cursor_tip,
    frames_differ_beyond_the_caret_and_clock,
    ppm_color_count,
    ppm_image,
    settle_frame,
)
from .visual_constants import (
    MENU_BAR_HEIGHT,
    MUTATOR_MAPPED_PATTERN,
    MUTATOR_UNMAPPED_PATTERN,
    NOTIFICATION_CARD_COLOR,
    NOTIFICATION_CENTER_COLOR,
    NOTIFICATION_SELECTED_COLOR,
    NOTIFICATION_UNREAD_COLOR,
)
from .mutator_shell_fixtures import (
    CrashSurvival,
    DismissCrashNotification,
    ExerciseWindowControls,
    MutatorLaunch,
    MutatorShellExperiment,
    OpenWindow,
    StartCodexChat,
    SurviveACrash,
)


MUTATOR_PROCESS_FAILED_PATTERN = (
    r'"event":"application_process_failed"[^\n]*"application_id":"mutator"'
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def _mutator_shell_open_window(guest, backend, parameters, *, deadline):
    with operation_scope(deadline, guest=guest):
        baseline = backend.launch_baseline(deadline=deadline)
        _log, guardian_pid, mutator_frontend = open_the_mutator_window(guest)
        launch = MutatorLaunch(guardian_pid=guardian_pid, frontend_pid=int(mutator_frontend))
        backend.retain_survivor(baseline, launch, deadline=deadline)
    return launch


def _mutator_shell_window_controls(guest, backend, parameters, *, deadline):
    """Tests only real-client window-menu round-trips via the bar place;
    maximize/minimize/ladder/Alt+F4/pinning and title-bar drag/double-click are intentionally left
    to headless tests (`windows.rs`, `clients.rs`, `pinned.rs`,
    `the_title_bar_asks_to_be_maximized_on_a_double_click_and_moved_only_once_a_press_travels`).
    """
    with operation_scope(deadline, guest=guest):
        controls_log = journal_snapshot(guest)
        entry_frame = guest.work / "window-controls-entry.ppm"
        guest.hmp(f"screendump {entry_frame}")
        screen_width, screen_height, _ = ppm_image(entry_frame)
        # Saves the initial pointer position so it can be restored before returning: subsequent
        # checks move it across the screen and later tests approach the surviving window down that
        # column.
        entry_pointer = cursor_tip(entry_frame, (0, 0, screen_width - 1, screen_height - 1))
        controls_log = verify_bar_tab_menu(guest, controls_log, backend=backend, deadline=deadline)

        if entry_pointer:
            steer_pointer(
                guest,
                "window-controls-pointer-returned",
                (0, 0, screen_width - 1, screen_height - 1),
                entry_pointer,
            )


KILL_MUTATOR_GUARDIAN = r'''
import os, signal, sys
from pathlib import Path
pid, ticks = map(int, sys.argv[1:])
descriptor = os.pidfd_open(pid)
try:
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    if int(fields[19]) != ticks or fields[0] in {"Z", "X", "x"}:
        raise RuntimeError("the retained guardian birth is no longer live")
    signal.pidfd_send_signal(descriptor, signal.SIGKILL)
finally:
    os.close(descriptor)
'''


def _mutator_shell_survive_crash(guest, backend, parameters, *, deadline):
    surviving_mutators = mutator_guardian_pids(guest)
    require(
        len(surviving_mutators) == 1,
        "the crash-survival check did not start from exactly one long-lived Mutator process",
        "keep the single earlier Mutator running before opening the disposable crash-test window",
        "pgrep -af mutator",
    )
    with operation_scope(deadline, guest=guest) as bound:
        crash_log = journal_snapshot(guest)
        mutator_mapped_before_crash = len(re.findall(MUTATOR_MAPPED_PATTERN, crash_log))
        mutator_unmapped_before_crash = len(re.findall(MUTATOR_UNMAPPED_PATTERN, crash_log))
        mutator_failures_before_crash = len(re.findall(MUTATOR_PROCESS_FAILED_PATTERN, crash_log))
        shutdowns_before_crash = crash_log.count("SeedDesk stopped")
        reactivated_before_open = crash_log.count("mutator_window_configure activated=true")
        keyboard_enter_before_open = crash_log.count("mutator_keyboard_focus focused=true")
        deactivated_before_open = crash_log.count("mutator_window_configure activated=false")
        keyboard_leave_before_open = crash_log.count("mutator_keyboard_focus focused=false")
        owned = backend.reserve_disposable(deadline=deadline)
        owned.dispatching()
        press_key(guest, "meta_l-a")
        target = backend.await_keyboard_on_arrival(owned.await_instance(deadline=deadline),
                                               deadline=deadline)
        target_guardian = backend.require_disposable(target, deadline=deadline)

        def second_window_ready(_state):
            crash_log = journal_snapshot(guest, synchronized=False)
            crash_targets = mutator_guardian_pids(guest) - surviving_mutators
            return (
                crash_targets == {str(target_guardian.pid)}
                and len(re.findall(MUTATOR_MAPPED_PATTERN, crash_log)) > mutator_mapped_before_crash
                and crash_log.count("mutator_window_configure activated=true") > reactivated_before_open
                and crash_log.count("mutator_keyboard_focus focused=true") > keyboard_enter_before_open
                and crash_log.count("mutator_window_configure activated=false") > deactivated_before_open
                and crash_log.count("mutator_keyboard_focus focused=false") > keyboard_leave_before_open
            )

        try:
            await_condition(
                lambda: None,
                second_window_ready,
                boundary="the crash-test Mutator mapping and taking focus",
                seconds=bound.remaining,
                interval=0.1,
            )
        except ConditionExpired:
            pass
        crash_log = journal_snapshot(guest, synchronized=False)
        crash_targets = mutator_guardian_pids(guest) - surviving_mutators
        require(
            crash_targets == {str(target_guardian.pid)}
            and len(re.findall(MUTATOR_MAPPED_PATTERN, crash_log)) > mutator_mapped_before_crash
            and crash_log.count("mutator_window_configure activated=true") > reactivated_before_open
            and crash_log.count("mutator_keyboard_focus focused=true") > keyboard_enter_before_open
            and crash_log.count("mutator_window_configure activated=false") > deactivated_before_open
            and crash_log.count("mutator_keyboard_focus focused=false") > keyboard_leave_before_open,
            "Super+A did not map the crash-test Mutator and hand it activation and keyboard focus",
            "complete the focus handoff to the second Mutator window before injecting the crash",
            "journalctl -t seeddesk -o cat; pgrep -af mutator",
        )
        # The completed handoff above pins these baselines after the second
        # window's own focus lines, so a later increment can only come from the
        # survivor being refocused.
        reactivated_before_kill = crash_log.count("mutator_window_configure activated=true")
        keyboard_enter_before_kill = crash_log.count("mutator_keyboard_focus focused=true")
        crash_notification_before = guest.work / "application-crash-notification-before.ppm"
        guest.hmp(f"screendump {crash_notification_before}")
        _, crash_screen_height, _ = ppm_image(crash_notification_before)
        card_before = ppm_color_count(crash_notification_before, NOTIFICATION_CARD_COLOR, tolerance=2)
        selected_before = ppm_color_count(crash_notification_before, NOTIFICATION_SELECTED_COLOR, tolerance=2)
        unread_before = ppm_color_count(crash_notification_before, NOTIFICATION_UNREAD_COLOR, tolerance=2)
        center_before = ppm_color_count(crash_notification_before, NOTIFICATION_CENTER_COLOR, tolerance=2)
        crash_log = backend.prepare_crash(target, deadline=deadline)
        exact_unmapped_before_kill = journal_event_count(
            crash_log, "application_unmapped", application_id="mutator", window=str(target.window))
        guest.ssh("sudo -n python3 -c " + shlex.quote(KILL_MUTATOR_GUARDIAN)
                  + f" {target_guardian.pid} {target_guardian.start_ticks}")

        def survivor_alive(_state):
            crash_log = journal_snapshot(guest, synchronized=False)
            session_alive = (
                guest.ssh("/opt/seeddesk/account-session active", check=False).returncode == 0
            )
            long_lived_alive = (mutator_guardian_pids(guest) == surviving_mutators
                               and backend.require_survivor(deadline=deadline, focused=True))
            return (
                session_alive
                and long_lived_alive
                and len(re.findall(MUTATOR_PROCESS_FAILED_PATTERN, crash_log)) > mutator_failures_before_crash
                and len(re.findall(MUTATOR_UNMAPPED_PATTERN, crash_log)) > mutator_unmapped_before_crash
                and journal_event_count(crash_log, "application_unmapped", application_id="mutator",
                                        window=str(target.window)) > exact_unmapped_before_kill
                and crash_log.count("mutator_window_configure activated=true") > reactivated_before_kill
                and crash_log.count("mutator_keyboard_focus focused=true") > keyboard_enter_before_kill
            )

        try:
            await_condition(
                lambda: None,
                survivor_alive,
                boundary="the session and surviving Mutator staying alive and refocused",
                seconds=bound.remaining,
                interval=0.1,
            )
        except ConditionExpired:
            pass
        backend.await_disposable_retired(target, deadline=deadline)
        crash_log = journal_snapshot(guest, synchronized=False)
        session_alive_after_crash = (
            guest.ssh("/opt/seeddesk/account-session active", check=False).returncode == 0
        )
        long_lived_mutator_alive = (mutator_guardian_pids(guest) == surviving_mutators
                                   and backend.require_survivor(deadline=deadline, focused=True))
        require(
            session_alive_after_crash
            and long_lived_mutator_alive
            and crash_log.count("SeedDesk stopped") == shutdowns_before_crash
            and len(re.findall(MUTATOR_PROCESS_FAILED_PATTERN, crash_log)) > mutator_failures_before_crash
            and len(re.findall(MUTATOR_UNMAPPED_PATTERN, crash_log)) > mutator_unmapped_before_crash
            and journal_event_count(crash_log, "application_unmapped", application_id="mutator",
                                    window=str(target.window)) > exact_unmapped_before_kill
            and crash_log.count("mutator_window_configure activated=true") > reactivated_before_kill
            and crash_log.count("mutator_keyboard_focus focused=true") > keyboard_enter_before_kill,
            "killing one Mutator window did not leave the session and the surviving Mutator alive and focused",
            "report the failed application process and keep the compositor and every other client running",
            "journalctl -t seeddesk -o cat; systemctl status seeddesk-login@seedtest.service; pgrep -af mutator",
        )
    return CrashSurvival(
        notification_before=crash_notification_before,
        screen_height=crash_screen_height,
        card_before=card_before,
        selected_before=selected_before,
        unread_before=unread_before,
        center_before=center_before,
    )


def _mutator_shell_dismiss_notification(guest, parameters, *, deadline):
    survival = parameters.survival
    crash_screen_height = survival.screen_height
    card_before = survival.card_before
    selected_before = survival.selected_before
    unread_before = survival.unread_before
    center_before = survival.center_before
    with operation_scope(deadline, guest=guest) as bound:
        # Verifies the never-expiring, non-focusing crash popup and dismisses it via notification
        # history so its shell surface does not cover the header's Point-at control or steal
        # top-down pointer corrections in later checks.
        crash_notification_popup = settle_frame(
            guest,
            "application-crash-notification-popup",
            lambda frame: ppm_color_count(frame, NOTIFICATION_CARD_COLOR, tolerance=2)
            > card_before + 5_000
            and ppm_color_count(frame, NOTIFICATION_UNREAD_COLOR, tolerance=2) > unread_before + 20,
            interval=0.2,
            deadline_seconds=bound.remaining,
        )
        require(
            ppm_color_count(crash_notification_popup, NOTIFICATION_CARD_COLOR, tolerance=2)
            > card_before + 5_000
            and ppm_color_count(crash_notification_popup, NOTIFICATION_UNREAD_COLOR, tolerance=2)
            > unread_before + 20,
            "the failed application produced no visible persistent investigation notice",
            "show one notification when its dormant crash investigation is prepared",
            f"open {survival.notification_before}; open {crash_notification_popup}",
        )
        # Reads the notification-center color baseline post-crash rather than from the pre-kill
        # frame, because the disposable second Mutator previously occluded part of the survivor
        # whose surface also shares that color.
        center_after_crash = ppm_color_count(
            crash_notification_popup, NOTIFICATION_CENTER_COLOR, tolerance=2)
        crash_unread = color_bounds(
            crash_notification_popup,
            NOTIFICATION_UNREAD_COLOR,
            top=crash_screen_height - MENU_BAR_HEIGHT,
        )
        require(
            crash_unread is not None,
            "the application crash notice produced no unread bar indication",
            "mark the prepared crash investigation unread in the notification button",
            f"open {crash_notification_popup}",
        )
        outputs, pointer_bounds = guest_pointer_space(guest)
        place_pointer_with_relative_mouse(
            guest,
            desktop_point(
                outputs,
                0,
                (
                    (crash_unread[0] + crash_unread[2]) // 2,
                    (crash_unread[1] + crash_unread[3]) // 2,
                ),
            ),
            pointer_bounds,
        )
        click_left_after_guest_acknowledges(guest, deadline_seconds=bound.remaining)
        crash_notification_center = settle_frame(
            guest,
            "application-crash-notification-center",
            lambda frame: ppm_color_count(frame, NOTIFICATION_SELECTED_COLOR, tolerance=2)
            > selected_before + 5_000
            and ppm_color_count(frame, NOTIFICATION_CENTER_COLOR, tolerance=2) > center_before + 20_000,
            interval=0.2,
            deadline_seconds=bound.remaining,
        )
        require(
            ppm_color_count(crash_notification_center, NOTIFICATION_SELECTED_COLOR, tolerance=2)
            > selected_before + 5_000
            and ppm_color_count(crash_notification_center, NOTIFICATION_CENTER_COLOR, tolerance=2)
            > center_before + 20_000,
            "the crash notice could not be opened in notification history",
            "route the unread notification button to the newest crash investigation row",
            f"open {crash_notification_popup}; open {crash_notification_center}",
        )
        press_key(guest, "delete")
        crash_notification_dismissed = settle_frame(
            guest,
            "application-crash-notification-dismissed",
            lambda frame: ppm_color_count(frame, NOTIFICATION_SELECTED_COLOR, tolerance=2)
            <= selected_before + 20,
            interval=0.2,
            deadline_seconds=bound.remaining,
        )
        require(
            ppm_color_count(crash_notification_dismissed, NOTIFICATION_SELECTED_COLOR, tolerance=2)
            <= selected_before + 20,
            "Delete did not dismiss the automatic crash notice from history",
            "let the person retire a persistent crash notice after its investigation exists",
            f"open {crash_notification_center}; open {crash_notification_dismissed}",
        )
        press_key(guest, "esc")
        crash_notification_closed = settle_frame(
            guest,
            "application-crash-notification-center-closed",
            lambda frame: ppm_color_count(frame, NOTIFICATION_CENTER_COLOR, tolerance=2)
            <= center_after_crash + 2_000,
            interval=0.2,
            deadline_seconds=bound.remaining,
        )
        require(
            ppm_color_count(crash_notification_closed, NOTIFICATION_CENTER_COLOR, tolerance=2)
            <= center_after_crash + 2_000,
            "Escape did not close notification history after dismissing the crash notice",
            "close the notification center without disturbing the surviving Mutator",
            f"open {crash_notification_dismissed}; open {crash_notification_closed}",
        )


def _mutator_shell_start_chat(guest, parameters, *, deadline):
    empty = parameters.empty
    with operation_scope(deadline, guest=guest):
        mutator_log = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
        start_chat_with_model(guest, mutator_log, CODEX_CHAT_MODEL, 1)
        mutator_initial = settle_frame(
            guest,
            "mutator-initial",
            lambda frame: frames_differ_beyond_the_caret_and_clock(frame, empty),
        )
    return mutator_initial


def bind_mutator_shell_experiments(guest, backend):
    def open_window(parameters, *, deadline):
        return _mutator_shell_open_window(guest, backend, parameters, deadline=deadline)

    def window_controls(parameters, *, deadline):
        return _mutator_shell_window_controls(guest, backend, parameters, deadline=deadline)

    def survive_crash(parameters, *, deadline):
        return _mutator_shell_survive_crash(guest, backend, parameters, deadline=deadline)

    def dismiss_notification(parameters, *, deadline):
        return _mutator_shell_dismiss_notification(guest, parameters, deadline=deadline)

    def start_chat(parameters, *, deadline):
        return _mutator_shell_start_chat(guest, parameters, deadline=deadline)

    return {
        MutatorShellExperiment.OPEN_WINDOW: ExperimentBinding(OpenWindow, open_window),
        MutatorShellExperiment.EXERCISE_WINDOW_CONTROLS: ExperimentBinding(
            ExerciseWindowControls, window_controls
        ),
        MutatorShellExperiment.SURVIVE_A_CRASH: ExperimentBinding(SurviveACrash, survive_crash),
        MutatorShellExperiment.DISMISS_CRASH_NOTIFICATION: ExperimentBinding(
            DismissCrashNotification, dismiss_notification
        ),
        MutatorShellExperiment.START_CODEX_CHAT: ExperimentBinding(StartCodexChat, start_chat),
    }

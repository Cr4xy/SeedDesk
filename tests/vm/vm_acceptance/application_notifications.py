from __future__ import annotations

import shlex
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .keyboard import press_key
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_left,
    desktop_point,
    guest_pointer_space,
    move_mouse_relative,
    place_pointer_with_relative_mouse,
)

from .visual import color_bounds, focused_bar_button, ppm_color_count, ppm_image, settle_frame
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MENU_BAR_HEIGHT,
    NOTIFICATION_CARD_COLOR,
    NOTIFICATION_CENTER_COLOR,
    NOTIFICATION_SELECTED_COLOR,
    NOTIFICATION_UNREAD_COLOR,
)


def verify_standard_application_notifications(guest: Guest, desktop_uid: str) -> None:
    """Send a standard freedesktop Notify call from a short-lived client that disconnects
    immediately (like notify-send), exercising D-Bus activation, shell model, scanout, and history
    until timeout or dismissal.
    """
    # Keep the pointer out of the window strip so the focused chip is measured
    # in the same resting shape before and after the bell is used.
    clamp_pointer_into_the_primary_corner(guest, None, settle=0)
    move_mouse_relative(guest, 30, 30)
    opening = guest.work / "notification-before.ppm"
    guest.hmp(f"screendump {opening}")
    width, height, _ = ppm_image(opening)
    focused_before = focused_bar_button(opening)
    card_before = ppm_color_count(opening, NOTIFICATION_CARD_COLOR, tolerance=2)
    selected_before = ppm_color_count(
        opening, NOTIFICATION_SELECTED_COLOR, tolerance=2
    )
    unread_before = ppm_color_count(opening, NOTIFICATION_UNREAD_COLOR, tolerance=2)
    center_before = ppm_color_count(opening, NOTIFICATION_CENTER_COLOR, tolerance=2)
    require(
        focused_before is not None,
        "the terminal had no focused bar button before the notification flow",
        "draw the focused application's bar button before testing focus preservation",
        f"open {opening}",
    )

    bus_directory = f"/run/user/{desktop_uid}/seeddesk/bus"
    sockets = guest.ssh(f"sudo ls {bus_directory}", check=False).stdout.split()
    call = (
        "call org.freedesktop.Notifications /org/freedesktop/Notifications"
        " org.freedesktop.Notifications Notify susssasa{sv}i"
        " 'SeedDesk VM' 0 '' 'Standard notification'"
        " 'Delivered by an ordinary D-Bus client' 0 0 0"
    )
    answers = {}
    failures = {}
    for bus_socket in sockets:
        address = f"unix:path={bus_directory}/{bus_socket}"
        sent = guest.ssh(
            f"sudo -u seedtest busctl --address={shlex.quote(address)} {call}",
            check=False,
        )
        if sent.returncode == 0:
            answers[bus_socket] = sent.stdout.split()
            break
        failures[bus_socket] = sent.stderr.strip()
    require(
        len(answers) == 1
        and next(iter(answers.values()))[:1] == ["u"]
        and len(next(iter(answers.values()))) == 2
        and next(iter(answers.values()))[1].isdigit(),
        f"the standard Notify call was answered {answers!r}; failures were {failures!r}",
        "activate org.freedesktop.Notifications on every launched application's private bus",
        f"sudo -u seedtest busctl --address=unix:path={bus_directory}/<socket> {call}; "
        f"ls -l /run/user/{desktop_uid}/seeddesk/accepted-services/services",
    )

    popup = settle_frame(
        guest,
        "notification-popup",
        lambda frame: ppm_color_count(
            frame, NOTIFICATION_CARD_COLOR, tolerance=2
        )
        > card_before + 5_000
        and ppm_color_count(frame, NOTIFICATION_UNREAD_COLOR, tolerance=2)
        > unread_before + 20,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    card_after = ppm_color_count(popup, NOTIFICATION_CARD_COLOR, tolerance=2)
    unread_after = ppm_color_count(popup, NOTIFICATION_UNREAD_COLOR, tolerance=2)
    require(
        card_after > card_before + 5_000 and unread_after > unread_before + 20,
        "the standard notification produced no readable popup and unread bar indication",
        "carry Notify from the private bus into the generation's popup and bar model",
        f"open {opening}; open {popup}; journalctl -t seeddesk -o cat",
    )
    unread = color_bounds(
        popup,
        NOTIFICATION_UNREAD_COLOR,
        top=height - MENU_BAR_HEIGHT,
    )
    require(
        unread is not None,
        "the unread indication could not be located on the bar",
        "draw the unread dot as a solid mark inside the notification bar button",
        f"open {popup}",
    )
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest,
        desktop_point(
            outputs,
            0,
            ((unread[0] + unread[2]) // 2, (unread[1] + unread[3]) // 2),
        ),
        pointer_bounds,
    )
    click_left(guest)
    center = settle_frame(
        guest,
        "notification-center",
        lambda frame: ppm_color_count(
            frame, NOTIFICATION_SELECTED_COLOR, tolerance=2
        )
        > selected_before + 5_000
        and ppm_color_count(frame, NOTIFICATION_CENTER_COLOR, tolerance=2)
        > center_before + 20_000,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(center, NOTIFICATION_SELECTED_COLOR, tolerance=2)
        > selected_before + 5_000
        and ppm_color_count(center, NOTIFICATION_CENTER_COLOR, tolerance=2)
        > center_before + 20_000
        and ppm_color_count(center, NOTIFICATION_UNREAD_COLOR, tolerance=2)
        <= unread_before + 20,
        "pressing the notification bar button did not move the unread item into the center",
        "open the newest-first notification center from its bar control and mark it read",
        f"open {popup}; open {center}",
    )
    require(
        focused_bar_button(center) == focused_before,
        "showing a popup or opening its center stole keyboard focus from the terminal",
        "keep notification surfaces in the shell without changing the focused canonical window",
        f"open {opening}; open {center}",
    )

    # Delete exercises the selected row's individual dismissal and keeps this
    # test's never-expiring notification from affecting later full-VM checks.
    press_key(guest, "delete")
    dismissed = settle_frame(
        guest,
        "notification-dismissed",
        lambda frame: ppm_color_count(
            frame, NOTIFICATION_SELECTED_COLOR, tolerance=2
        )
        <= selected_before + 20,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(dismissed, NOTIFICATION_SELECTED_COLOR, tolerance=2)
        <= selected_before + 20,
        "Delete did not dismiss the selected notification from history",
        "route notification-center keyboard dismissal to the owning service and model",
        f"open {center}; open {dismissed}",
    )
    press_key(guest, "esc")
    closed = settle_frame(
        guest,
        "notification-center-closed",
        lambda frame: ppm_color_count(
            frame, NOTIFICATION_CENTER_COLOR, tolerance=2
        )
        <= center_before + 2_000,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(closed, NOTIFICATION_CENTER_COLOR, tolerance=2)
        <= center_before + 2_000
        and focused_bar_button(closed) == focused_before,
        "Escape did not close the center cleanly with application focus intact",
        "close notification history without changing the focused canonical window",
        f"open {opening}; open {closed}",
    )

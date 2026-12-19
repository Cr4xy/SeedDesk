from __future__ import annotations

from pathlib import Path
import shlex
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .configuration import (
    HOST_DESKTOP_TTY,
)
from .core import require
from .keyboard import press_key, switch_display_vt
from .launch import launch_command
from .pointer import click_left_after_guest_acknowledges, steer_pointer
from .visual import ppm_color_count, ppm_image, settle_frame
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    DESKTOP_STATE_PATH,
    MENU_BAR_COLOR,
    MENU_PANEL_COLOR,
    MENU_PANEL_DRAWN,
    SESSION_DIRECTIVE_LOG,
    SESSION_FOOTER_RIGHT_OFFSETS,
    SESSION_SYSTEMCTL_REAL,
    SESSION_SYSTEMCTL_SHIM,
    SHUTDOWN_PANEL_COLOR,
)


def open_start_session_confirmation(guest: Guest, name: str, action: str) -> Path:
    require(
        action in SESSION_FOOTER_RIGHT_OFFSETS,
        f"the VM check does not know the Start footer position for {action!r}",
        "keep its footer geometry paired with the generation's declared session buttons",
        "inspect menu_footer_buttons in the desktop generation",
    )
    press_key(guest, "meta_l")
    opened = settle_frame(
        guest,
        f"{name}-menu",
        lambda frame: ppm_color_count(frame, MENU_PANEL_COLOR, tolerance=2)
        > MENU_PANEL_DRAWN,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    width, height, _ = ppm_image(opened)
    # At the default 100% scale used by this dedicated session, the Start
    # panel is 540 logical pixels wide and ends immediately above the 34-pixel
    # bar. Each target is the measured centre of the action's own footer button.
    target = (
        min(540, width) - SESSION_FOOTER_RIGHT_OFFSETS[action],
        height - 55,
    )
    action_slug = action.lower().replace(" ", "-")
    steer_pointer(
        guest,
        f"{name}-{action_slug}-button",
        (0, 0, width - 1, height - 1),
        target,
        tolerance=4,
    )
    # Hold each click edge until guest kernel ack because an 80 ms pulse can vanish in a loaded
    # emulated USB stream even after movement arrives.
    # Wait on the confirmation frame afterwards since neither kernel delivery nor a fixed sleep
    # proves compositor presentation.
    click_left_after_guest_acknowledges(guest)
    confirmation = settle_frame(
        guest,
        f"{name}-confirmation",
        lambda frame: ppm_color_count(frame, SHUTDOWN_PANEL_COLOR, tolerance=2)
        > 40_000,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(confirmation, SHUTDOWN_PANEL_COLOR, tolerance=2) > 40_000,
        f"{action} drew no courteous confirmation",
        "route the ordinary session control through the shared confirmation",
        f"open {confirmation}",
    )
    return confirmation


def install_session_directive_recorder(guest: Guest) -> None:
    """Record reboot/poweroff without replacing ordinary systemctl behavior."""
    shim = (
        "#!/bin/sh\n"
        "case \"${1-}\" in\n"
        "    poweroff|reboot)\n"
        f"        printf '%s\\n' \"$1\" >> {SESSION_DIRECTIVE_LOG}\n"  # atomic-write: exempt accumulating log read only after the session has ended
        "        exit 0\n"
        "        ;;\n"
        "    *)\n"
        f"        exec {SESSION_SYSTEMCTL_REAL} \"$@\"\n"
        "        ;;\n"
        "esac\n"
    )
    installed = guest.ssh(
        f"sudo install -m 0755 /usr/bin/systemctl {SESSION_SYSTEMCTL_REAL}; "
        f"printf %s {shlex.quote(shim)} | sudo tee {SESSION_SYSTEMCTL_SHIM} "
        "> /dev/null; "
        f"sudo chmod 0755 {SESSION_SYSTEMCTL_SHIM}; "
        f"sudo truncate -s 0 {SESSION_DIRECTIVE_LOG}; "
        f"sudo mount --bind {SESSION_SYSTEMCTL_SHIM} /usr/bin/systemctl; "
        "systemctl --version > /dev/null",
        check=False,
    )
    require(
        installed.returncode == 0,
        f"the focused session-action recorder could not be installed: {installed.stderr}",
        "preserve ordinary systemctl through the copied executable and bind only its two terminal verbs",
        f"mount | grep /usr/bin/systemctl; ls -l {SESSION_SYSTEMCTL_REAL} {SESSION_SYSTEMCTL_SHIM}",
    )


def session_directives(guest: Guest) -> list[str]:
    return guest.ssh(
        f"cat {SESSION_DIRECTIVE_LOG} 2>/dev/null || true",
        check=False,
    ).stdout.splitlines()


def verify_log_out_ends_only_the_seeddesk_session(guest: Guest) -> None:
    """
    Verify real-machine logout stops only the SeedDesk service with no machine-facing `systemctl`
    verb and returns the console to the host desktop.
    Confirmation/cancel, inhibitors, grace-period Wait/Log out anyway, and Super+Escape are tested
    on a controlled clock in `src/compositor/headless/shutdown.rs`.
    """
    install_session_directive_recorder(guest)
    guest.ssh(f"rm -f {DESKTOP_STATE_PATH}")
    launched = guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl",
            "/opt/seeddesk/seeddesk",
            "/opt/seeddesk/seeddesk-desktop",
            guest.application_ids,
        ),
        check=False,
    )
    require(
        launched.returncode == 0 and "Account SeedDesk runs requested build" in launched.stdout,
        f"the log-out session did not become ready: {launched.stdout} {launched.stderr}",
        "inspect the retained candidate session and controller journal",
        "journalctl -t seeddesk -o cat; systemctl status seeddesk-login@seedtest.service",
    )
    switch_display_vt(guest, "ctrl-alt-f9")
    up = settle_frame(
        guest,
        "log-out-session",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5_000,
        interval=0.3,
        deadline_seconds=30.0,
    )
    require(
        ppm_color_count(up, MENU_BAR_COLOR, tolerance=2) > 5_000,
        "the log-out session drew no Start bar",
        "start the desktop before exercising its Log out",
        f"open {up}; journalctl -t seeddesk -o cat",
    )
    journal_before = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout
    open_start_session_confirmation(guest, "log-out", "Log out")
    press_key(guest, "right")
    press_key(guest, "ret")
    # Fence SSH reconnection on the account login ending and the selected
    # graphical session becoming active again.
    ended = guest.ssh_ending_session("true", check=False)
    journal_after = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout
    service_state = guest.ssh(
        "/opt/seeddesk/account-session show --property=ActiveState --value"
    ).stdout.strip()
    active_vt = guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip()
    require(
        ended.returncode == 0
        and service_state == "inactive"
        and journal_after.count('"event":"session_end_requested"')
        > journal_before.count('"event":"session_end_requested"')
        and session_directives(guest) == []
        and active_vt == HOST_DESKTOP_TTY,
        "Log out performed a machine action or failed to end only the SeedDesk "
        f"session (service={service_state!r}, VT={active_vt!r})",
        "map its exact terminal directive to compositor-session teardown, never reboot or poweroff",
        f"cat {SESSION_DIRECTIVE_LOG}; journalctl -t seeddesk -o cat",
    )
    cleaned = guest.ssh(
        "sudo umount /usr/bin/systemctl; "
        f"sudo rm -f {SESSION_SYSTEMCTL_REAL} {SESSION_SYSTEMCTL_SHIM} "
        f"{SESSION_DIRECTIVE_LOG}; "
        "systemctl --version > /dev/null",
        check=False,
    )
    require(
        cleaned.returncode == 0,
        "the focused session-action recorder did not restore the guest's systemctl",
        "unmount the one disposable executable shim after the exact actions are proven",
        "mount | grep /usr/bin/systemctl; systemctl --version",
    )

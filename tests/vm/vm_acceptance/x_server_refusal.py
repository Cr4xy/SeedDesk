"""A managed X server that is not the pinned one costs X11 and nothing else."""

from __future__ import annotations

import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds
from .configuration import HOST_DESKTOP_ACTIVE_COMMAND, X_SERVER_DECOY_MARKER, X_SERVER_VERSION
from .core import require
from .journal import wait_for_journal
from .launch import launch_command
from .terminal import launch_seedterm_from_desktop_menu
from .visual import ppm_color_count
from .visual_constants import FAULT_VT_RETURN_TIMEOUT, MENU_BAR_COLOR, TRUSTED_CONTROLLER_PATH
from .wayland import require_no_system_x_server_ran


def verify_an_unusable_managed_x_server_refuses_x11(guest: Guest) -> None:
    """A managed X server that is not the pinned one costs X11 and nothing else.

    Two refusals are proved, because they protect different things. The
    controller refuses to launch at all when the artifact it was handed is not
    an executable file — before it has touched the running session, so a
    mistyped path costs a message rather than a desktop. And the broker, handed
    an installed executable that turns out not to be the pinned X server,
    refuses to start any X server from it and says exactly why.

    What must survive that second refusal is everything else: the desktop comes
    up, an application still launches and draws, and the session runs. What
    must not happen is the one thing that would look like success — reaching
    for a machine-supplied X server instead. There is no such fallback, so an
    application that asked for a display is told why it has none.

    Every journal assertion here counts against a baseline taken first. The
    session journal accumulates across relaunches, so a record this run left
    behind earlier would otherwise satisfy a check about what happens now.
    """
    def journal() -> str:
        return guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout

    before = journal()
    live_before = guest.ssh(
        "/opt/seeddesk/account-session active", check=False
    ).returncode
    missing = guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl",
            "/opt/seeddesk/seeddesk",
            "/opt/seeddesk/seeddesk-desktop",
            guest.application_ids,
            xwayland="/opt/seeddesk/no-such-x-server",
        ),
        check=False,
    )
    require(
        missing.returncode != 0
        and "X server artifact" in (missing.stdout + missing.stderr),
        f"a launch naming no X server was not refused: {missing.stdout!r} {missing.stderr!r}",
        "verify the X server artifact with the other release artifacts, before the launch "
        "transaction touches the running session",
        "seeddeskctl launch --xwayland /nonexistent ...",
    )
    require(
        guest.ssh("/opt/seeddesk/account-session active", check=False).returncode
        == live_before,
        "refusing a launch over its X server artifact disturbed the running session",
        "verify every release artifact before the launch transaction begins",
        "systemctl status seeddesk-login@seedtest.service",
    )

    # The refusal above intentionally targeted a live session to prove no launch transaction began;
    # the next launch must succeed, and the controller refuses to start one unless the selected
    # parallel graphical session is active, so we stop the running desktop first.
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
    with bounded_wait(MarginKind.SESSION_STATE,
                      event_seconds(FAULT_VT_RETURN_TIMEOUT, "the return to the selected graphical session")) as wait:
        while not wait.expired:
            if guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode == 0:
                wait.matched = True
                break
            time.sleep(0.25)
    require(
        guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode
        == 0,
        "the session did not return to its selected graphical session, so the launch that proves the broker's own "
        "refusal could not be started at all",
        "inspect the controller's stop path and its VT restoration",
        "cat /sys/class/tty/tty0/active; journalctl -t seeddesk -o cat",
    )

    # Models a truncated, replaced, or stale X server binary: the controller accepts `/bin/true` as
    # a root-owned executable, while the broker refuses it for failing to report the pinned release.
    guest.ssh("sudo install -m 0755 /bin/true /opt/seeddesk/not-an-x-server")
    guest.ssh(f"sudo rm -f {X_SERVER_DECOY_MARKER}")
    unusable = guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl",
            "/opt/seeddesk/seeddesk",
            "/opt/seeddesk/seeddesk-desktop",
            guest.application_ids,
            xwayland="/opt/seeddesk/not-an-x-server",
        )
    )
    require(
        "Account SeedDesk runs requested build" in unusable.stdout,
        "a desktop whose X server is unusable did not come up at all",
        "keep the session, the desktop, and every Wayland application unaffected by an "
        "unusable X server; only X11 is lost",
        "journalctl -t seeddesk -o cat",
    )
    refusals = before.count('"event":"xwayland_unavailable"')
    log, said = wait_for_journal(
        guest,
        before,
        lambda text: text.count('"event":"xwayland_unavailable"') > refusals,
        20.0,
    )
    require(
        said,
        "the broker refused its X server without recording why",
        "name the diagnosis when the managed X server cannot be used",
        "journalctl -t seeddesk -o cat | grep xwayland_unavailable",
    )
    require(
        f"not the pinned release {X_SERVER_VERSION}" in log,
        "the recorded refusal does not say what was wrong with the installed X server",
        "state the release the installed server reported against the pinned one",
        "journalctl -t seeddesk -o cat | grep xwayland_unavailable",
    )

    # Ask for an X display and prove the refusal reaches the application rather
    # than a fallback server.
    start_failures = log.count('"event":"xwayland_start_failed"')
    launches = log.count('"event":"application_mapped"')
    launch_seedterm_from_desktop_menu(guest)
    log, refused_launch = wait_for_journal(
        guest,
        log,
        lambda text: text.count('"event":"xwayland_start_failed"') > start_failures,
        25.0,
    )
    require(
        refused_launch,
        "an application declaring an X display was not refused one on a desktop with no "
        "usable X server",
        "refuse the display with the recorded diagnosis instead of starting a server",
        "journalctl -t seeddesk -o cat | grep -e xwayland -e application_launch",
    )
    require(
        "no usable managed X server" in log,
        "the refusal handed to the application does not name the reason",
        "carry the installation diagnosis into the refusal an application is given",
        "journalctl -t seeddesk -o cat | grep xwayland_start_failed",
    )
    require(
        guest.ssh("pgrep -x Xwayland", check=False).returncode != 0,
        "an X server is running on a desktop that refused to start one",
        "start no X server at all when the managed one cannot be used",
        "pgrep -a -x Xwayland",
    )
    require_no_system_x_server_ran(guest, "the managed X server was unusable")

    # The desktop itself is unaffected: the application it refused a display
    # still opens, and the shell keeps drawing.
    log, mapped = wait_for_journal(
        guest,
        log,
        lambda text: text.count('"event":"application_mapped"') > launches,
        25.0,
    )
    require(
        mapped,
        "no application window appeared at all on a desktop whose X server is unusable",
        "start an application that asked for a display without one rather than not at all",
        "journalctl -t seeddesk -o cat | grep -e application_mapped -e application_launch_failed",
    )
    probe = guest.work / "x-server-refused-desktop.ppm"
    guest.hmp(f"screendump {probe}")
    require(
        ppm_color_count(probe, MENU_BAR_COLOR, tolerance=2) > 5000,
        "the desktop stopped drawing after its X server was refused",
        "keep the desktop and its shell running when X11 is unavailable",
        f"open {probe}",
    )

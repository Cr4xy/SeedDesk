from __future__ import annotations

from pathlib import Path
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .core import require
from .journal import (
    journal_event_count,
    journal_events,
    journal_snapshot,
    wait_for_journal,
)
from .interactive import semantic_ui_inventory
from .pointer import (
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
    send_pointer_motion,
)

from .shell_session import verify_the_lock_screen_holds_the_session_shut
from .terminal import (
    launch_seedterm_from_desktop_menu,
    submit_terminal_command,
)
from .visual import (
    frames_differ_beyond_the_caret_and_clock,
    ppm_color_count,
    ppm_box_color_count,
    ppm_image,
    settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    LOCK_CURTAIN_COLOR,
    MENU_BAR_HEIGHT,
    PORTAL_INDICATOR_COLOR,
    PORTAL_INDICATOR_GAP,
    PORTAL_INDICATOR_HEIGHT,
    PORTAL_INDICATOR_STOP_WIDTH,
    SEEDTERM_APPLICATION_ID,
    SEEDTERM_PROCESS_PATTERN,
)
from host_pressure import timeout_report
from .operation import current_deadline, event_seconds
from .portals import (
    PORTAL_STATE_SECONDS,
    approve_portal_picker,
    await_portal_client,
    begin_approved_screencast,
    cancel_portal_picker,
    close_portal_session,
    portal_picker_frame,
    portal_pointer_on_primary,
    prepare_portal_stream_teardown,
    process_bus_address,
    read_portal_client_state,
    start_portal_client,
)


def broker_tracked_launch_for_client(
    guest: Guest, client: int, application_id: str
) -> int:
    """SeedTerm re-enters via a private-session-bus holder below the launch root, so closing only
    the window client leaves shell and holder alive; resolve via the broker's client-to-launch
    mapping verified against the started record before testing app-exit teardown.
    """
    journal = journal_snapshot(guest)
    connection = next(
        (
            record
            for record in reversed(
                journal_events(journal, "wayland_client_connected")
            )
            if record.get("pid") == str(client)
        ),
        None,
    )
    shown = connection.get("launch_pid", "") if connection is not None else ""
    launch = re.fullmatch(r"Some\((\d+)\)", shown)
    tracked = launch is not None and any(
        record.get("application_id") == application_id
        and record.get("pid") == launch.group(1)
        for record in journal_events(journal, "application_process_started")
    )
    require(
        tracked,
        f"application client {client} has no broker-tracked launch identity: {shown!r}",
        "record the broker-derived launch identity on each Wayland connection",
        "journalctl -t seeddesk -o cat",
    )
    assert launch is not None
    return int(launch.group(1))


def await_portal_delivery_after_resume(
    guest: Guest,
    client: dict[str, str],
    earlier_frames: int,
    timeout: float | None = None,
) -> dict[str, object]:
    # Inside an operation the wait takes what is left of it; outside one, a stall budget reported as a stall.
    stall = None
    if timeout is None:
        timeout = event_seconds(PORTAL_STATE_SECONDS, "a resumed portal stream delivering again")
        if current_deadline() is None:
            stall = timeout_report("the resumed portal stream", PORTAL_STATE_SECONDS, timeout)
    waiter = getattr(type(guest), "wait_for_json_state", None)
    if callable(waiter):
        with bounded_wait(MarginKind.PORTAL_STATE, timeout) as wait:
            last = read_portal_client_state(guest, client)
            motion = 8
            while not wait.expired:
                if last.get("phase") == "failed":
                    break
                if (
                    last.get("phase") == "streaming"
                    and int(last.get("frames", 0)) > earlier_frames
                ):
                    wait.matched = True
                    return last
                if last.get("phase") == "streaming":
                    send_pointer_motion(guest, motion, 0)
                    motion = -motion
                remaining = wait.remaining
                if remaining <= 0:
                    break
                last, _ = waiter(
                    guest,
                    client["state"],
                    lambda state: state.get("phase") == "failed"
                    or (
                        state.get("phase") == "streaming"
                        and int(state.get("frames", 0)) > earlier_frames
                    ),
                    min(0.25, remaining),
                )
        log = guest.ssh(
            f"cat {shlex.quote(client['log'])}", check=False
        ).stdout.strip()
        require(
            False,
            "the public portal client did not reach resumed delivery after local "
            f"consumer backpressure{'; ' + stall if stall else ''}: state={last!r}, log={log!r}",
            "inspect the public portal method sequence, consent response, and PipeWire graph",
            f"cat {client['state']}; cat {client['log']}; journalctl -t seeddesk -o cat",
        )
        raise AssertionError("unreachable")

    last: dict[str, object] = {}
    motion = 8
    with bounded_wait(MarginKind.PORTAL_STATE, timeout) as wait:
        while not wait.expired:
            last = read_portal_client_state(guest, client)
            if last.get("phase") == "failed":
                break
            if (
                last.get("phase") == "streaming"
                and int(last.get("frames", 0)) > earlier_frames
            ):
                wait.matched = True
                return last
            if last.get("phase") == "streaming":
                # Damage-driven sources may discard frames offered while paused, so send pointer
                # motion after resume until delivery proves the async transition completed;
                # alternate direction (`motion = -motion`) to stay off output edges.
                send_pointer_motion(guest, motion, 0)
                motion = -motion
            time.sleep(0.25)
    log = guest.ssh(f"cat {shlex.quote(client['log'])}", check=False).stdout.strip()
    require(
        False,
        "the public portal client did not reach resumed delivery after local "
        f"consumer backpressure{'; ' + stall if stall else ''}: state={last!r}, log={log!r}",
        "inspect the public portal method sequence, consent response, and PipeWire graph",
        f"cat {client['state']}; cat {client['log']}; journalctl -t seeddesk -o cat",
    )
    raise AssertionError("unreachable")


def portal_indicator_pixels(guest: Guest, frame: Path) -> int:
    """Both capture and Camera indicators share the attention palette; exclude only positively
    identified Camera plate regions so missing or partial Camera evidence still counts those pixels.
    """
    inventory = semantic_ui_inventory(guest)
    camera_boxes = set()
    for source in inventory.get("sources", ()):
        if source.get("application_id") != "seeddesk-desktop":
            continue
        for node in source.get("nodes", ()):
            if node.get("role") != "panel" or not any(
                site.get("file") == "crates/seeddesk-desktop/src/desktop/camera_awareness_ui.rs"
                for site in node.get("sources", ())
            ):
                continue
            for span in node.get("region", {}).get("spans", ()):
                if span.get("coverage") != 255:
                    continue
                rectangle = span["rectangle"]
                x, y = rectangle["x"], rectangle["y"]
                camera_boxes.add((x // 1024, y // 1024,
                    (x + rectangle["width"] + 1023) // 1024 - 1,
                    (y + rectangle["height"] + 1023) // 1024 - 1))
    return ppm_color_count(frame, PORTAL_INDICATOR_COLOR, tolerance=2) - sum(
        ppm_box_color_count(frame, box, PORTAL_INDICATOR_COLOR, tolerance=2)
        for box in camera_boxes
    )


def portal_indicator_frame(guest: Guest, name: str) -> Path:
    frame = settle_frame(
        guest,
        name,
        lambda candidate: portal_indicator_pixels(guest, candidate) > 1000,
    )
    require(
        portal_indicator_pixels(guest, frame) > 1000,
        "an approved application capture drew no active-sharing indicator",
        "draw every active application capture and its Stop control above every bar",
        f"open {frame}",
    )
    return frame


def stop_portal_from_indicator(
    guest: Guest, client: dict[str, str], frame: Path
) -> dict[str, object]:
    prepare_portal_stream_teardown(guest, client)
    width, height, _ = ppm_image(frame)
    target = (
        width - 4 - PORTAL_INDICATOR_STOP_WIDTH // 2,
        height
        - MENU_BAR_HEIGHT
        - PORTAL_INDICATOR_HEIGHT
        - PORTAL_INDICATOR_GAP
        + PORTAL_INDICATOR_HEIGHT // 2,
    )
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest,
        desktop_point(outputs, 0, target),
        pointer_bounds,
    )
    click_left_after_guest_acknowledges(guest)
    return await_portal_client(
        guest,
        client,
        lambda value: value.get("phase") == "closed",
        "the shell Stop sharing control",
    )


PORTAL_X11_LAUNCH_MARKER = "/home/seedtest/portal-xlogo-started"


def start_portal_x11_source_from_terminal(guest: Guest) -> bool:
    guest.ssh(
        f"rm -f {PORTAL_X11_LAUNCH_MARKER}; "
        "printf '%s\\n' '#!/bin/sh' "
        "'xlogo -geometry 360x260+250+180 -bg red -fg lime"
        " >/home/seedtest/portal-xlogo.log 2>&1 &' "
        f"'touch {PORTAL_X11_LAUNCH_MARKER}' "
        "> /home/seedtest/portalx11 && chmod +x /home/seedtest/portalx11"  # atomic-write: exempt the terminal runs this script only after this command returned
    )
    return submit_terminal_command(
        guest,
        "sh portalx11",
        PORTAL_X11_LAUNCH_MARKER,
        seconds=20.0,
    )


def verify_application_capture_portals(
    guest: Guest, desktop_uid: str, address: str
) -> None:
    # Introspection and the 256 malformed-call matrix run in appearance.rs's native wire test; the
    # activated portal shares a private mount namespace with the app, so SSH clients must enter that
    # view (keeping account credentials) to open returned URIs. Looking up a well-known name's PID
    # does not activate it.
    guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(address)} call "
        "org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        "StartServiceByName su org.freedesktop.portal.Desktop 0"
    )
    owner_reply = guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(address)} call "
        "org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        "GetConnectionUnixProcessID s org.freedesktop.portal.Desktop"
    ).stdout.split()
    if (len(owner_reply) != 2 or owner_reply[0] != "u"
            or not owner_reply[1].isdigit() or int(owner_reply[1]) <= 0):
        raise RuntimeError("Screenshot fixture has no activated portal process")
    portal_pid = int(owner_reply[1])
    environment = guest.ssh(
        f"tr '\\0' '\\n' < /proc/{portal_pid}/environ"
    ).stdout.splitlines()
    runtime = next((entry.removeprefix("XDG_RUNTIME_DIR=") for entry in environment
                    if entry.startswith("XDG_RUNTIME_DIR=")), "")
    if not runtime.startswith("/"):
        raise RuntimeError("Screenshot fixture has no application runtime directory")
    screenshot_directory = f"/proc/{portal_pid}/root{runtime}/seeddesk-screenshots"
    screenshots_before_cancel = set(
        guest.ssh(
            f"find {shlex.quote(screenshot_directory)} -maxdepth 1 -type f -name '*.png' -print",
            check=False,
        ).stdout.splitlines()
    )
    baseline, _, _ = portal_pointer_on_primary(guest, "screenshot-cancel")
    cancelled_shot = start_portal_client(
        guest,
        desktop_uid,
        address,
        ["screenshot", "--target", "1", "--expect-cancel"],
        mount_namespace_pid=portal_pid,
        runtime_directory=runtime,
    )
    cancel_portal_picker(
        guest, portal_picker_frame(guest, cancelled_shot, baseline, "screenshot-cancel-picker")
    )
    cancelled = await_portal_client(
        guest,
        cancelled_shot,
        lambda value: value.get("phase") == "cancelled",
        "Screenshot's standard cancelled Response",
    )
    require(
        cancelled.get("uri_present") is False
        and set(
            guest.ssh(
                f"find {shlex.quote(screenshot_directory)} -maxdepth 1 -type f -name '*.png' -print",
                check=False,
            ).stdout.splitlines()
        )
        == screenshots_before_cancel,
        "Screenshot Cancel exposed a file URI or created an image file",
        "discard the capture approval before allocating a screenshot destination",
        f"cat {cancelled_shot['state']}",
    )

    baseline, _, _ = portal_pointer_on_primary(guest, "screenshot-approve")
    approved_shot = start_portal_client(
        guest,
        desktop_uid,
        address,
        ["screenshot", "--target", "1"],
        mount_namespace_pid=portal_pid,
        runtime_directory=runtime,
    )
    shot_picker = portal_picker_frame(
        guest, approved_shot, baseline, "screenshot-approve-picker"
    )
    approve_portal_picker(guest, shot_picker)
    shot = await_portal_client(
        guest,
        approved_shot,
        lambda value: value.get("phase") == "approved",
        "a readable approved screenshot PNG",
    )
    require(
        shot.get("readable") is True
        and int(shot.get("png_bytes", 0)) > 100
        and int(shot.get("path_mode", -1)) == 0o600,
        f"approved Screenshot returned an unsafe or unreadable result {shot!r}",
        "create a fresh private 0600 PNG in the requesting application's runtime",
        f"cat {approved_shot['state']}",
    )
    require(
        isinstance(shot.get("png_size"), list)
        and len(shot["png_size"]) == 2
        and all(int(extent) > 0 for extent in shot["png_size"])
        and int(shot.get("indicator_pixels", -1)) == 0
        and int(shot.get("selected_pixels", -1)) == 0,
        f"approved Screenshot contained portal UI or had no chosen-source image: {shot!r}",
        "capture the approved source from the ordinary scene below all consent and sharing UI",
        f"cat {approved_shot['state']}",
    )

    baseline, _, _ = portal_pointer_on_primary(guest, "screencast-cancel")
    cancelled_cast = start_portal_client(
        guest,
        desktop_uid,
        address,
        [
            "screencast",
            "--types",
            "1",
            "--cursor-mode",
            "2",
            "--expect-cancel",
        ],
    )
    cancel_portal_picker(
        guest, portal_picker_frame(guest, cancelled_cast, baseline, "screencast-cancel-picker")
    )
    await_portal_client(
        guest,
        cancelled_cast,
        lambda value: value.get("phase") == "cancelled"
        and value.get("closed") is True,
        "ScreenCast Cancel without a PipeWire remote",
    )

    monitor, stream = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=1,
        name="screencast-monitor",
    )
    require(
        stream.get("source_type") == 1
        and stream.get("second_remote_available") is True
        and stream.get("pts_monotonic") is True
        and stream.get("negotiated", {}).get("format") == "RGBA"
        and stream.get("logical_size")
        == [
            stream.get("negotiated", {}).get("width"),
            stream.get("negotiated", {}).get("height"),
        ],
        f"the real portal consumer negotiated an invalid monitor stream {stream!r}",
        "return one real node with logical metadata, negotiated RGBA caps, and advancing timestamps",
        f"cat {monitor['state']}; cat {monitor['log']}",
    )
    indicator = portal_indicator_frame(guest, "portal-monitor-indicator")
    require(
        int(stream.get("max_indicator_pixels", -1)) == 0
        and int(stream.get("max_picker_pixels", -1)) == 0
        and int(stream.get("max_selected_pixels", -1)) == 0,
        f"the approved monitor stream contained consent or indicator colors: {stream!r}",
        "compose application captures from the ordinary scene below portal UI and indicators",
        f"open {indicator}; cat {monitor['state']}",
    )

    # Stop consuming without stopping the PipeWire producer. The broker and
    # compositor must remain responsive while the stream's own bounded queues
    # discard work under backpressure.
    before_pause = guest.work / "portal-before-pause.ppm"
    guest.hmp(f"screendump {before_pause}")
    guest.ssh(f"touch {shlex.quote(monitor['state'] + '.pause')}")
    await_portal_client(
        guest,
        monitor,
        lambda value: value.get("phase") == "paused",
        "a deliberately slow PipeWire consumer",
    )
    send_pointer_motion(guest, 120, -80)
    after_pause = settle_frame(
        guest,
        "portal-while-consumer-paused",
        lambda frame: frames_differ_beyond_the_caret_and_clock(before_pause, frame),
    )
    require(
        frames_differ_beyond_the_caret_and_clock(before_pause, after_pause),
        "a paused PipeWire consumer blocked compositor input or scanout",
        "drop capture frames at bounded queues rather than blocking the compositor",
        f"open {before_pause}; open {after_pause}; cat {monitor['state']}",
    )
    earlier_frames = int(read_portal_client_state(guest, monitor).get("frames", 0))
    # Snapshot `earlier_frames` before unpausing: damage-driven sources may drop frames offered
    # while paused, so the resume check supplies fresh post-transition damage until delivery
    # resumes.
    guest.ssh(f"rm -f {shlex.quote(monitor['state'] + '.pause')}")
    await_portal_delivery_after_resume(guest, monitor, earlier_frames)

    # Each SeedTerm enters its own app-managed holder and private bus, so a second catalog launch
    # activates a distinct portal boundary that cannot act on a session path copied from the first.
    seedterm_processes = (
        "pgrep -U seedtest -f " + shlex.quote(SEEDTERM_PROCESS_PATTERN)
    )
    terminals_before = set(
        guest.ssh(seedterm_processes, check=False).stdout.split()
    )
    launch_seedterm_from_desktop_menu(guest)
    terminals_after = set(
        guest.ssh(seedterm_processes, check=False).stdout.split()
    )
    foreign_terminals = terminals_after - terminals_before
    require(
        len(foreign_terminals) == 1,
        f"the second private-bus terminal launch produced {foreign_terminals!r}",
        "keep one SeedTerm process inside each separately held application launch",
        "ps -U seedtest -u seedtest -o pid,ppid,args",
    )
    foreign_terminal = int(foreign_terminals.pop())
    foreign_launch = broker_tracked_launch_for_client(
        guest, foreign_terminal, SEEDTERM_APPLICATION_ID
    )
    foreign_address = process_bus_address(guest, foreign_terminal)
    foreign = guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(foreign_address)} call "
        f"org.freedesktop.portal.Desktop {shlex.quote(str(stream['session']))} "
        "org.freedesktop.portal.Session Close",
        check=False,
    )
    require(
        foreign.returncode != 0,
        "a second application's private portal accepted the first application's session path",
        "scope request, session, and PipeWire capabilities to their authenticated launch and bus",
        f"cat {monitor['state']}; {foreign.stderr.strip()}",
    )
    stopped = stop_portal_from_indicator(guest, monitor, indicator)
    require(
        stopped.get("closed") is True,
        "Stop sharing did not close the public ScreenCast session",
        "end the source, PipeWire graph, and Session exactly once from the shell control",
        f"cat {monitor['state']}",
    )

    # The launch itself is a stronger boundary than its current D-Bus sender.
    # End the application while its externally observed public client remains
    # connected and require the broker-derived launch identity to revoke it.
    app_exit, _ = begin_approved_screencast(
        guest,
        desktop_uid,
        foreign_address,
        source_types=1,
        accept_transport_close=True,
        name="screencast-application-exit",
    )
    app_exit_indicator = portal_indicator_frame(guest, "portal-application-exit")
    prepare_portal_stream_teardown(guest, app_exit)
    frontend_journal = journal_snapshot(guest)
    frontend_unmapped = journal_event_count(
        frontend_journal,
        "application_unmapped",
        application_id=SEEDTERM_APPLICATION_ID,
    )
    guest.ssh(f"sudo kill {foreign_launch}")
    await_portal_client(
        guest,
        app_exit,
        lambda value: value.get("phase") == "closed",
        "the broker-tracked application exiting",
    )
    # The root-owned launch boundary can exit before its user-owned SeedTerm client; retire that
    # client only after proving revocation, then wait for compositor focus to leave its stopped
    # private Xwayland before sending further terminal input.
    guest.ssh(f"kill {foreign_terminal}", check=False)
    _, frontend_gone = wait_for_journal(
        guest,
        frontend_journal,
        lambda log: journal_event_count(
            log,
            "application_unmapped",
            application_id=SEEDTERM_APPLICATION_ID,
        )
        > frontend_unmapped,
        ACTION_OUTCOME_TIMEOUT,
    )
    require(
        frontend_gone,
        "the exited launch's surviving frontend never disconnected",
        "retire the frontend after proving launch-exit revocation",
        "journalctl -t seeddesk -o cat",
    )
    app_exit_gone = settle_frame(
        guest,
        "portal-application-exit-gone",
        lambda frame: portal_indicator_pixels(guest, frame) < 100,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        portal_indicator_pixels(guest, app_exit_gone) < 100,
        "an exited application launch retained its capture indicator or stream",
        "bind captures to the broker-authenticated launch and revoke them when it exits",
        f"open {app_exit_indicator}; open {app_exit_gone}; cat {app_exit['state']}",
    )

    closed_client, _ = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=1,
        name="screencast-session-close",
    )
    closed = close_portal_session(guest, closed_client)
    require(
        closed.get("closed_by_client") is True,
        "Session.Close did not receive the session's Closed signal",
        "make Session.Close deterministic and idempotently release the PipeWire graph",
        f"cat {closed_client['state']}",
    )

    # Put a deliberately saturated top-level X11 window over the terminal.
    # Capturing the first (terminal) card must not include it; capturing the
    # second card must, and closing that exact source must end the stream.
    mapped_before = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout.count('"event":"application_mapped"')
    require(
        start_portal_x11_source_from_terminal(guest),
        "the terminal never accepted the command that starts the synthetic X11 source",
        "observe the one terminal submission and its X11 child's startup marker",
        "cat /home/seedtest/portal-xlogo.log",
    )
    _, mapped = wait_for_journal(
        guest,
        "",
        lambda log: log.count('"event":"application_mapped"') > mapped_before,
        20.0,
    )
    require(
        mapped,
        "the synthetic overlapping X11 source window never mapped",
        "restore the test application's Xwayland top-level mapping",
        "journalctl -t seeddesk -o cat; cat /home/seedtest/portal-xlogo.log",
    )
    terminal_window, terminal_stream = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=2,
        choice=0,
        require_changing_pixels=False,
        name="screencast-window-exclusion",
    )
    require(
        terminal_stream.get("source_type") == 2
        and int(terminal_stream.get("max_synthetic_window_pixels", -1)) < 100,
        f"a window stream included the unrelated saturated window above it: {terminal_stream!r}",
        "compose a canonical window independently of unrelated overlapping top levels",
        f"cat {terminal_window['state']}",
    )
    close_portal_session(guest, terminal_window)

    xlogo_window, xlogo_stream = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=2,
        choice=1,
        require_changing_pixels=False,
        name="screencast-window-source-loss",
    )
    require(
        int(xlogo_stream.get("max_synthetic_window_pixels", 0)) > 1000,
        f"the selected saturated window did not reach its own stream: {xlogo_stream!r}",
        "resolve the selected canonical window itself into the capture renderer",
        f"cat {xlogo_window['state']}",
    )
    prepare_portal_stream_teardown(guest, xlogo_window)
    guest.ssh("pkill -U seedtest -x xlogo")
    await_portal_client(
        guest,
        xlogo_window,
        lambda value: value.get("phase") == "closed",
        "source-window loss closing the stream",
    )

    # A caller that exits loses its D-Bus name; no guessed handle or lingering
    # media process may keep the shell indicator alive.
    exiting, exiting_stream = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=1,
        name="screencast-caller-exit",
    )
    exit_indicator = portal_indicator_frame(guest, "portal-exit-indicator")
    guest.ssh(f"kill {int(exiting_stream['pid'])}")
    gone = settle_frame(
        guest,
        "portal-exit-gone",
        lambda frame: portal_indicator_pixels(guest, frame) < 100,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        portal_indicator_pixels(guest, gone) < 100,
        "an exited portal caller left an active-sharing indicator or capability behind",
        "close every request, session, capture, node, and buffer when its D-Bus sender vanishes",
        f"open {exit_indicator}; open {gone}; cat {exiting['log']}",
    )

    # Lock terminates an already approved stream, then a fresh request made
    # behind the curtain is refused without presenting a picker. Unlock does
    # not resume either request.
    locking, _ = begin_approved_screencast(
        guest,
        desktop_uid,
        address,
        source_types=1,
        name="screencast-lock",
    )
    prepare_portal_stream_teardown(guest, locking)

    def while_locked(locked_frame: Path, total: int) -> None:
        await_portal_client(
            guest,
            locking,
            lambda value: value.get("phase") == "closed",
            "lock closing an active application stream",
        )
        denied = start_portal_client(
            guest,
            desktop_uid,
            address,
            ["screenshot", "--target", "1", "--expect-cancel"],
        )
        await_portal_client(
            guest,
            denied,
            lambda value: value.get("phase") == "cancelled",
            "a screenshot request being refused while locked",
        )
        still_locked = guest.work / "portal-request-while-locked.ppm"
        guest.hmp(f"screendump {still_locked}")
        require(
            ppm_color_count(still_locked, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.9,
            "a capture request drew consent UI or source pixels above the lock curtain",
            "refuse capture while locked without composing a picker",
            f"open {locked_frame}; open {still_locked}; cat {denied['state']}",
        )

    verify_the_lock_screen_holds_the_session_shut(guest, while_locked=while_locked)

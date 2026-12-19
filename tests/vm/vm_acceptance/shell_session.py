from __future__ import annotations

from .guest_recipes import selected_guest_recipe

from collections.abc import Callable
import json
from pathlib import Path
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .unlock_prompt import begin_unlock

from .core import require
from .journal import (
    journal_event_count,
    wait_for_guest_path,
    wait_for_journal,
)
from .keyboard import (
    press_key,
    type_text,
)
from .mutator_process import mapped_window_rectangle
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_pointer_button_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    hold_left_after_guest_acknowledges,
    hold_pointer_button_after_guest_acknowledges,
    move_mouse_relative,
    place_pointer_with_relative_mouse,
    release_left_after_guest_acknowledges,
    release_pointer_button_after_guest_acknowledges,
)
from .terminal import (
    submit_terminal_command,
)
from .visual import (
    settle_frame_or_evidence,
    changed_pixels_above_the_bar,
    color_bounds,
    POPUP_PROBE_SUBMENU_COLOR,
    ppm_color_count,
    ppm_image,
    ppm_pixel,
    ppm_summary,
    settle_frame,
    wears_border_bands,
    wears_color,
    window_frame_bounds,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    FOCUS_BORDER_COLOR,
    FOCUS_BORDER_WIDTH,
    LOCK_COOLDOWN_SECONDS,
    LOCK_CURTAIN_COLOR,
    LOCK_INTRUDER_MARKER,
    LOCK_INTRUDER_MARKER_NAME,
    LOCK_PROMPT_TEXT_PIXELS,
    LOCK_REFUSED_COLOR,
    MENU_BAR_COLOR,
    MENU_LIST_PIXELS,
    MENU_PANEL_ABSENT,
    MENU_PANEL_COLOR,
    MENU_PANEL_DRAWN,
    SECOND_DISPLAY_DEVICE,
    SEEDTERM_APPLICATION_ID,
    SEEDTERM_PROCESS_PATTERN,
    SHELL_TEXT_COLOR,
    TERMINAL_COMMAND_ENTRY_PATH,
    TERMINAL_COMMAND_PROBE,
    TERMINAL_COMMAND_RESULT,
    TERMINAL_TITLE_BAR_ROW,
    POPUP_PROBE_ENTRY_PATH,
    POPUP_PROBE_STATE_DIRECTORY,
    POPUP_PROBE_SUBMENU_REPORT,
    WINDOW_CARRY_EDGE_GAP,
    WINDOW_CARRY_GRAB_TOLERANCE,
    WINDOW_CARRY_RETURN_TOLERANCE,
    WINDOW_FRAME_TOLERANCE,
    WINDOW_TITLE_BAR_CLEAR_ROWS,
    WINDOW_TITLE_BAR_COLOR,
    WINDOW_TITLE_BAR_HEIGHT,
)


def verify_lock_intruder_marker_absent(guest: Guest) -> None:
    observed = guest.ssh(f"test -e {LOCK_INTRUDER_MARKER}", check=False)
    if observed.returncode not in (0, 1):
        raise RuntimeError(
            f"the lock marker observation failed with status {observed.returncode}: {observed.stderr}"
        )
    require(
        observed.returncode == 1,
        "keystrokes typed at the lock screen reached the focused application",
        "inspect handle_lock_key: every key at a locked desktop is consumed",
        f"ls -l {LOCK_INTRUDER_MARKER}",
    )


def verify_the_menu_pastes_what_an_application_copied(guest: Guest, journal: str) -> str:
    """Shell fields hold no seat/data device and must read X11 clipboard selections via the broker;
    an unmatched clipboard string emptying the menu list proves paste worked. Leaves menu shut and
    pointer reset for subsequent window-placement tests.
    """

    def panel_pixels(frame: Path) -> int:
        return ppm_color_count(frame, MENU_PANEL_COLOR, tolerance=2)

    # A bare Super tap opens the menu on the screen the pointer is on, so the
    # pointer is clamped into the first display before it: the frames below are
    # read off that one.
    clamp_pointer_into_the_primary_corner(guest, None, settle=0)
    press_key(guest, "meta_l")
    opened = settle_frame(
        guest, "menu-paste-open", lambda frame: panel_pixels(frame) > MENU_PANEL_DRAWN
    )
    listed = panel_pixels(opened)
    require(
        listed > MENU_PANEL_DRAWN,
        f"tapping Super drew {listed} menu-panel pixels, so no menu is standing to paste into",
        "inspect the generation's bare-Super tap and the menu it puts up",
        f"open {opened}",
    )

    served = journal.count('"event":"clipboard_read_served"')
    press_key(guest, "ctrl-v")
    pasted = settle_frame(
        guest,
        "menu-paste-pasted",
        lambda frame: panel_pixels(frame) > listed + MENU_LIST_PIXELS,
    )
    journal, answered = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"clipboard_read_served"') > served,
        15.0,
    )
    require(
        answered,
        "the broker never read the seat's clipboard for the desktop, so Ctrl+V at a field "
        "the shell draws asked for a paste nothing answered",
        "read the selection its owner holds when the generation asks for one, and answer the "
        "read it asked under",
        "journalctl -t seeddesk -o cat | grep clipboard_read",
    )
    require(
        panel_pixels(pasted) > listed + MENU_LIST_PIXELS,
        f"pasting at the open menu left {panel_pixels(pasted)} panel pixels against the "
        f"{listed} of the whole list, so what the clipboard held never reached the field",
        "inspect the generation's Ctrl+V, the read it asks the broker for, and what it does "
        "with the answer",
        f"open {opened} and {pasted}",
    )

    press_key(guest, "esc")
    shut = settle_frame(
        guest, "menu-paste-shut", lambda frame: panel_pixels(frame) < MENU_PANEL_ABSENT
    )
    require(
        panel_pixels(shut) < MENU_PANEL_ABSENT,
        f"the menu is still standing with {panel_pixels(shut)} panel pixels after Escape",
        "put the menu away on Escape",
        f"open {shut}",
    )
    clamp_pointer_into_the_primary_corner(guest)
    return journal


def start_terminal_from_structured_desktop_entry(
    guest: Guest, journal: str
) -> tuple[str, bool]:
    """Proves a Terminal=true entry passes special characters without shell expansion, then execs an
    interactive shell so the second SeedTerm stays usable for surrounding X isolation checks.
    """
    from .interactive import observe_new_launch_from_menu

    expected = ["one argument", "$HOME", "'quoted'", "a;b|c&d"]
    probe = f"""#!/usr/bin/python3
import json
import os
import sys

# Published whole: the harness parses the record the moment its name exists.
staged = {TERMINAL_COMMAND_RESULT!r} + '.new'
with open(staged, 'w', encoding='utf-8') as result:
    json.dump(sys.argv[1:], result)
os.replace(staged, {TERMINAL_COMMAND_RESULT!r})
os.execv('/bin/bash', ['bash'])
"""
    entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Terminal Command Probe\n"
        f"Exec={TERMINAL_COMMAND_PROBE} \"one argument\" \"$HOME\" \"'quoted'\" \"a;b|c&d\"\n"
        "Terminal=true\n"
        "Categories=Utility;\n"
    )
    guest.ssh(
        f"rm -f {TERMINAL_COMMAND_RESULT} {TERMINAL_COMMAND_RESULT}.new; "
        f"printf %s {shlex.quote(probe)} > {TERMINAL_COMMAND_PROBE}; "  # atomic-write: exempt run only by the menu launch after this ssh returned
        f"chmod 0700 {TERMINAL_COMMAND_PROBE}; "
        f"printf %s {shlex.quote(entry)} | sudo tee {TERMINAL_COMMAND_ENTRY_PATH} >/dev/null"
    )
    # Menu readiness precedes typing; a delayed launch never permits a second
    # launch of the same desktop entry.
    press_key(guest, "esc")
    journal, started = observe_new_launch_from_menu(
        guest, "terminal command probe", SEEDTERM_APPLICATION_ID, seconds=40,
        complete=lambda instance, before, log: log.count('"event":"xwayland_ready"') > before.count('"event":"xwayland_ready"')
        and journal_event_count(log, "application_mapped", application_id=SEEDTERM_APPLICATION_ID) >
            journal_event_count(before, "application_mapped", application_id=SEEDTERM_APPLICATION_ID),
    )
    recorded: object = None
    if wait_for_guest_path(
        guest, TERMINAL_COMMAND_RESULT, present=True, seconds=ACTION_OUTCOME_TIMEOUT
    ):
        try:
            recorded = json.loads(guest.ssh(f"cat {TERMINAL_COMMAND_RESULT}").stdout)
        except json.JSONDecodeError:
            pass
    # Cleanup, outside the operation a missed result may have spent.
    with suspend_operation():
        guest.ssh(f"sudo rm -f {TERMINAL_COMMAND_ENTRY_PATH}")
    require(
        started and recorded == expected,
        f"the Terminal=true entry reached SeedTerm as {recorded!r}, not the exact argv {expected!r}",
        "serialize the desktop entry's parsed argv into SeedTerm's typed command slot and exec it directly on the PTY",
        f"cat {TERMINAL_COMMAND_RESULT}; journalctl -t seeddesk -o cat; ps -ef --forest",
    )
    return journal, started


X_SURFACE_PAIRING_FAULTS = (
    '"event":"xwayland_surface_paired_across_applications"',
    '"event":"xwayland_surface_pairing_unattributed"',
)

# One pixel each, placed by the client rather than by the desktop, so a burst of
# them spends surface serials on a server without taking the keyboard from the
# window the checks around this one are asking questions of.
X_PAIRING_PROBE_GEOMETRY = "7x11+0+0"
X_PAIRING_PROBE = (
    f"xlogo -geometry {X_PAIRING_PROBE_GEOMETRY} -xrm '*overrideRedirect: true'"
)
X_PAIRING_PROBE_WINDOWS = 24


def verify_two_x_servers_pair_their_own_surfaces(
    guest: Guest, journal: str, first: str, second: str
) -> str:
    """Guards against cross-Xwayland-server surface-serial collisions: per-app X servers start from
    the same serials, so a shared table mis-pairs windows with another server's surfaces (blank
    windows, broken menus). Spends serials on both servers with tiny override-redirect windows to
    expose connection-order races without disturbing focus or layout.
    """
    faulted = sum(journal.count(fault) for fault in X_SURFACE_PAIRING_FAULTS)
    for display in (first, second):
        guest.ssh(
            f"for i in $(seq 1 {X_PAIRING_PROBE_WINDOWS}); do"
            f" DISPLAY={display} {X_PAIRING_PROBE} >/dev/null 2>&1 &"
            " done; sleep 3"
        )
    # Matched on the exact geometry this check states, so the only clients
    # ended here are its own: another check's X client keeps running.
    running = f"pgrep -f 'xlogo -geometry {X_PAIRING_PROBE_GEOMETRY}'"
    guest.ssh(f"pkill -f 'xlogo -geometry {X_PAIRING_PROBE_GEOMETRY}' || true")
    with bounded_wait(MarginKind.PROCESS_STATE, event_seconds(15, "the pairing probe's X clients ending")) as wait:
        while not wait.expired:
            if guest.ssh(running, check=False).returncode != 0:
                wait.matched = True
                break
            time.sleep(0.25)
    require(
        guest.ssh(running, check=False).returncode != 0,
        "the X clients this check started are still running, so what follows is not the desktop the checks above left",
        "end every client a check starts before the next one reads the screen",
        running,
    )
    # The windows go with their clients, and the desktop redraws without them
    # before anything below reads the screen again.
    time.sleep(1)
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    now = sum(journal.count(fault) for fault in X_SURFACE_PAIRING_FAULTS)
    require(
        now == faulted,
        f"{now - faulted} window(s) were matched with a surface belonging to another application"
        " or to no named server, and will never draw",
        "keep one surface-serial table per X server, because the serial that names a surface is only the issuing server's own count",
        "journalctl -t seeddesk -o cat | grep xwayland_surface_pair",
    )
    return journal


def seedterm_launch_processes(process_table: str, clients: list[str]) -> set[str]:
    """Selects user-owned SeedTerm process branches (session-bus holder -> bus and SeedTerm ->
    shell), excluding the privileged runuser parent outside the application environment.
    """
    parents: dict[str, str] = {}
    children: dict[str, set[str]] = {}
    for line in process_table.splitlines():
        fields = line.split(maxsplit=2)
        if len(fields) < 2 or not all(field.isdigit() for field in fields[:2]):
            continue
        pid, parent = fields[:2]
        parents[pid] = parent
        children.setdefault(parent, set()).add(pid)

    client_processes = {
        pid for pid in clients if pid.isdigit() and pid in parents
    }
    processes = set(client_processes)
    holders = {
        parent
        for client in client_processes
        if (parent := parents.get(client)) is not None
    }
    processes.update(holders)
    for holder in holders:
        processes.update(children.get(holder, set()))
    for client in client_processes:
        processes.update(children.get(client, set()))
    return processes


def verify_every_process_of_a_launch_names_the_application_it_belongs_to(
    guest: Guest,
) -> None:
    """Verifies all four user-owned branches (bus holder, bus, SeedTerm, shell) share an immutable
    launch runtime dir in env, while the root guardian remains outside and caller env applies only
    after uid change.
    """
    clients = guest.ssh(
        f"pgrep -U seedtest -f '{SEEDTERM_PROCESS_PATTERN}'", check=False
    ).stdout.split()
    require(
        clients,
        "the terminal's window is drawn by no SeedTerm process",
        "inspect the launch and its session bus",
        "pgrep -af app-seedterm",
    )
    process_table = guest.ssh(
        "ps -U seedtest -o pid=,ppid=,comm=", check=False
    ).stdout
    processes = seedterm_launch_processes(process_table, clients)
    require(
        set(clients).issubset(processes) and len(processes) > len(clients),
        f"the terminal clients {clients!r} have no complete user-owned launch "
        f"tree in {process_table!r}",
        "keep SeedTerm below its session-bus holder with its bus and shell",
        "ps -U seedtest -o pid=,ppid=,comm=,args=",
    )
    def read_runtime(pid):
        runtime = guest.ssh(
            f"sudo tr '\\0' '\\n' </proc/{pid}/environ | "
            f"sed -n 's/^XDG_RUNTIME_DIR=//p'"
        ).stdout.strip()
        identity = guest.ssh(
            f"sudo stat -Lc '%d %i' {shlex.quote(f'/proc/{pid}/root{runtime}')}"
        ).stdout.strip()
        return runtime, identity
    for client in clients:
        client_runtime, client_identity = read_runtime(client)
        for pid in sorted(seedterm_launch_processes(process_table, [client]), key=int):
            runtime, identity = read_runtime(pid)
            require(
                private_launch_runtime(runtime) and runtime == client_runtime
                and re.fullmatch(r"[0-9]+ [0-9]+", identity) is not None
                and identity == client_identity,
                f"a program started inside the terminal's launch says its runtime "
                f"directory is {runtime!r} ({identity!r}) rather than that launch's own "
                f"{client_runtime!r} ({client_identity!r})",
                "give every process of a launch the launch's private runtime "
                "directory, which is what names the application it belongs to",
                f"sudo tr '\\0' '\\n' </proc/{pid}/environ | grep XDG_RUNTIME_DIR; "
                f"sudo stat -Lc '%d %i' {shlex.quote(f'/proc/{pid}/root{runtime}')}",
            )


def private_launch_runtime(runtime: str) -> bool:
    """A launch runtime directory of the session view: one hex-named
    directory of the account's launch tmpfs per launch."""
    prefix = "/run/seeddesk/launches/"
    name = runtime.removeprefix(prefix)
    return (runtime.startswith(prefix) and 0 < len(name) <= 16
            and all(character in "0123456789abcdef" for character in name))


def seedterm_frame_bounds(
    path: Path, outer: tuple[int, int, int, int]
) -> tuple[int, int, int] | None:
    """Translates SeedTerm's client-drawn bounds back to outer frame coords by accounting for the
    server-drawn title bar, avoiding false positives on dark drop shadows in the general frame
    probe.
    """
    x, y, width, height = outer
    client_height = height - WINDOW_TITLE_BAR_HEIGHT
    if client_height <= 0:
        return None
    bounds = window_frame_bounds(
        path,
        (x, y + WINDOW_TITLE_BAR_HEIGHT, width, client_height),
    )
    if bounds is None:
        return None
    top, left, right = bounds
    return top - WINDOW_TITLE_BAR_HEIGHT, left, right


def verify_a_window_stands_on_the_rectangle_it_was_given(guest: Guest) -> None:
    """Verifies VM scanout alignment of server-drawn title bar and client surface pixels against the
    compositor's outer rectangle; hit-testing and placement arithmetic are already covered by
    headless a_window_stands_on_the_rectangle_it_was_given.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    window = mapped_window_rectangle(journal, SEEDTERM_APPLICATION_ID)
    require(
        window is not None,
        "the journal records no mapped rectangle for the terminal window",
        "keep the mapped-window geometry in the broker's application_mapped record",
        "journalctl -t seeddesk -o cat",
    )
    x, y, width, height = window
    frame = guest.work / "terminal-window-placement.ppm"
    guest.hmp(f"screendump {frame}")
    screen_width, screen_height, pixels = ppm_image(frame)
    require(
        0 <= x and 0 <= y and x + width <= screen_width and y + height <= screen_height,
        f"the terminal's {width}x{height} rectangle at {x},{y} is not inside the "
        f"captured {screen_width}x{screen_height} display",
        "place a launched window on the display its launch was aimed at",
        f"open {frame}; journalctl -t seeddesk -o cat",
    )
    clear_top, clear_bottom = WINDOW_TITLE_BAR_CLEAR_ROWS
    bare_title_bar = [
        (column, row)
        for row in range(y + clear_top, y + clear_bottom)
        for column in range(x + 1, x + width - 1, 17)
        if not wears_color(
            ppm_pixel(pixels, screen_width, column, row), WINDOW_TITLE_BAR_COLOR
        )
    ]
    require(
        not bare_title_bar,
        f"the terminal's outer rectangle at {x},{y} carries no complete "
        f"generation title bar: first unexpected pixel is "
        f"{bare_title_bar[0] if bare_title_bar else None}",
        "draw the server title bar from the terminal's canonical outer rectangle",
        f"open {frame}; journalctl -t seeddesk -o cat",
    )
    bounds = seedterm_frame_bounds(frame, window)
    require(
        bounds is not None,
        f"nothing the terminal drew was found around its {width}x{height} rectangle at {x},{y}",
        "draw every mapped window the generation is showing",
        f"open {frame}; journalctl -t seeddesk -o cat",
    )
    top, left, right = bounds
    require(
        abs(top - y) <= WINDOW_FRAME_TOLERANCE
        and abs(left - x) <= WINDOW_FRAME_TOLERANCE
        and abs(right - (x + width - 1)) <= WINDOW_FRAME_TOLERANCE,
        f"the terminal frame starts at row {top} and spans columns {left} to {right}, "
        f"while the desktop places, hit-tests, and resizes it at row {y} across columns "
        f"{x} to {x + width - 1}: the window is drawn {top - y} rows and {left - x} columns "
        "off the rectangle it was given",
        "draw the generation frame and client surface from the same canonical rectangle",
        f"open {frame}; journalctl -t seeddesk -o cat "
        "(application_mapped records both origins)",
    )


def verify_the_focused_window_wears_a_border(guest: Guest) -> None:
    """Verifies the focused green border reaches scanout outside client pixels (since the
    declarative scene renders above windows); only bottom/right bands are checked as the top-left
    terminal clips top/left off-screen. Policy/geometry is covered by headless
    the_focused_window_wears_a_ring_just_outside_it_and_none_filling_its_screen.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    window = mapped_window_rectangle(journal, SEEDTERM_APPLICATION_ID)
    require(
        window is not None,
        "the journal records no mapped rectangle for the terminal window",
        "keep the mapped-window geometry in the broker's application_mapped record",
        "journalctl -t seeddesk -o cat",
    )
    x, y, width, height = window

    def settle_bands(
        name: str,
        rectangle: tuple[int, int, int, int],
        sides: tuple[str, ...],
        missing: str,
        repair: str,
    ) -> Path:
        frame = settle_frame(
            guest, name, lambda path: wears_border_bands(path, rectangle, sides)
        )
        require(
            wears_border_bands(frame, rectangle, sides),
            missing,
            repair,
            f"open {frame}; journalctl -t seeddesk -o cat",
        )
        return frame

    floating = settle_bands(
        "focus-border-floating",
        window,
        ("below", "right"),
        f"the focused terminal wears no border below and right of the {width}x{height} "
        f"rectangle at {x},{y} the desktop placed it on",
        "compose the focused window's border into the declarative scene",
    )
    screen_width, screen_height, pixels = ppm_image(floating)
    require(
        not wears_color(
            ppm_pixel(pixels, screen_width, x + width - 1, y + height // 2),
            FOCUS_BORDER_COLOR,
        ),
        "the focused window's border covers the last column of the rectangle the "
        "client drew into",
        "draw the border outside the window's rectangle, never over the client's "
        "own edge",
        f"open {floating}",
    )
    require(
        not wears_color(
            ppm_pixel(
                pixels, screen_width, x + width + FOCUS_BORDER_WIDTH, y + height // 2
            ),
            FOCUS_BORDER_COLOR,
        ),
        f"the focused window's border reaches past the {FOCUS_BORDER_WIDTH} pixels it "
        "declares",
        "draw the border exactly FOCUS_BORDER_WIDTH pixels out of the rectangle",
        f"open {floating}",
    )


def verify_a_window_can_stand_across_two_screens(guest: Guest) -> None:
    """Tests cross-output rendering, per-output composition, and damage tracking when dragging a
    window across two displays; restores the terminal afterward because later tests target its
    journaled position.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    window = mapped_window_rectangle(journal, SEEDTERM_APPLICATION_ID)
    require(
        window is not None,
        "the journal records no mapped rectangle for the terminal window",
        "keep the mapped-window geometry in the broker's application_mapped record",
        "journalctl -t seeddesk -o cat",
    )
    x, y, width, height = window
    standing = guest.work / "window-across-screens-before.ppm"
    guest.hmp(f"screendump {standing}")
    screen_width, screen_height, _ = ppm_image(standing)
    require(
        0 <= x and x + width <= screen_width and 0 <= y and y + height <= screen_height,
        f"the terminal's {width}x{height} rectangle at {x},{y} does not stand wholly "
        f"inside the {screen_width}x{screen_height} first display",
        "run this check while the terminal still stands where it was mapped",
        f"open {standing}; journalctl -t seeddesk -o cat",
    )
    second_before = guest.work / "window-across-screens-second-before.ppm"
    guest.hmp(f"screendump {second_before} {SECOND_DISPLAY_DEVICE}")

    # Clamps the relative pointer to a known desktop edge instead of tracking arbitrary client
    # cursor shapes, keeping press and drag on the same device.
    outputs, pointer_bounds = guest_pointer_space(guest)

    def global_point(point: tuple[int, int]) -> tuple[int, int]:
        return desktop_point(outputs, 0, point)

    grab = (x + width // 2, y + TERMINAL_TITLE_BAR_ROW)
    pointer_position = global_point(grab)
    place_pointer_with_relative_mouse(guest, pointer_position, pointer_bounds)
    held = grab
    hold_left_after_guest_acknowledges(guest)
    # Feed the drag ordinary small motions before the jump to the seam; this
    # keeps the real pointer path observable on both sides of its threshold.
    for distance in range(4, 25, 4):
        next_position = global_point((grab[0] + distance, grab[1]))
        move_mouse_relative(
            guest,
            next_position[0] - pointer_position[0],
            next_position[1] - pointer_position[1],
        )
        pointer_position = next_position
    carried_to = (screen_width - WINDOW_CARRY_EDGE_GAP, grab[1])
    next_position = global_point(carried_to)
    move_mouse_relative(
        guest,
        next_position[0] - pointer_position[0],
        next_position[1] - pointer_position[1],
    )
    pointer_position = next_position
    # The window follows the grab from the moment the client asked to be
    # carried, so this is where it stands to within the travel that request
    # cost. Where it really stands is then read off the frame it drew.
    carried = (
        x + carried_to[0] - held[0],
        y + carried_to[1] - held[1],
        width,
        height,
    )

    def frame_reached(frame, rectangle, tolerance):
        # Kernel input delivery can precede the frame that shows the complete
        # drag. A terminal anywhere near the destination is only progress.
        found = seedterm_frame_bounds(frame, rectangle)
        return (
            found is not None
            and abs(found[0] - rectangle[1]) <= tolerance
            and abs(found[1] - rectangle[0]) <= tolerance
        )

    straddling = settle_frame(
        guest,
        "window-across-screens-first",
        lambda frame: frame_reached(frame, carried, WINDOW_CARRY_GRAB_TOLERANCE),
    )
    bounds = seedterm_frame_bounds(straddling, carried)
    require(
        bounds is not None,
        f"nothing the terminal drew was found around the {width}x{height} rectangle at "
        f"{carried[0]},{carried[1]} the pointer carried it to",
        "carry a window with the grab it was taken by, wherever that grab has reached",
        f"open {straddling}; journalctl -t seeddesk -o cat",
    )
    top, left, right = bounds
    require(
        abs(top - carried[1]) <= WINDOW_CARRY_GRAB_TOLERANCE
        and abs(left - carried[0]) <= WINDOW_CARRY_GRAB_TOLERANCE,
        f"the carried terminal is drawn from row {top} column {left} while the pointer "
        f"carried it to {carried[1]},{carried[0]}",
        "place a carried window under its own grab rather than inside one screen",
        f"open {straddling}",
    )
    overhang = left + width - screen_width
    contained = screen_width - width
    require(
        overhang >= 64 and left > contained,
        f"the terminal stands at column {left} with {overhang} pixels past the first "
        f"display's edge, which is not past the {contained} a window held to one screen "
        "could still reach",
        "let a carried window cross the edge of the screen it was standing on",
        f"open {straddling}",
    )
    require(
        right >= screen_width - 1,
        f"the terminal's last drawn column on the first display is {right}, short of the "
        f"{screen_width - 1} a window reaching over the seam is cut off at",
        "draw the part of a window that stands on a display, cut at that display's edge",
        f"open {straddling}",
    )
    second = settle_frame_or_evidence(
        guest,
        "window-across-screens-second",
        lambda frame: changed_pixels_above_the_bar(second_before, frame) > overhang * 32,
        device=SECOND_DISPLAY_DEVICE,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    arrived = changed_pixels_above_the_bar(second_before, second)
    # Wide margin (overhang * 32): even if the terminal body matched desktop gray, its title bar,
    # frame, and shadow still change more than 32 pixels per column.
    require(
        arrived > overhang * 32,
        f"only {arrived} pixels of the second display changed while {overhang}x{height} "
        "of the terminal hangs over it",
        "compose every window onto every output it stands on",
        f"open {second_before}; open {second}",
    )

    next_position = global_point(grab)
    move_mouse_relative(
        guest,
        next_position[0] - pointer_position[0],
        next_position[1] - pointer_position[1],
    )
    release_left_after_guest_acknowledges(guest)
    returned = settle_frame(
        guest,
        "window-across-screens-returned",
        lambda frame: frame_reached(frame, window, WINDOW_CARRY_RETURN_TOLERANCE),
    )
    found = seedterm_frame_bounds(returned, window)
    require(
        found is not None
        and abs(found[0] - y) <= WINDOW_CARRY_RETURN_TOLERANCE
        and abs(found[1] - x) <= WINDOW_CARRY_RETURN_TOLERANCE,
        f"the terminal did not come back to the {width}x{height} rectangle at {x},{y} it "
        f"was carried from: it is drawn at {found}",
        "let a carried window go where the pointer let it go",
        f"open {returned}",
    )


def verify_the_lock_screen_holds_the_session_shut(
    guest: Guest,
    *,
    while_locked: Callable[[Path, int], None] | None = None,
) -> None:
    """Exercises real PAM + supervised root helper lock/unlock: proves lock curtain renders, typed
    commands/shortcuts cannot reach the terminal or desktop while locked, wrong passwords fail, and
    the real password unlocks.
    """
    journal_before = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    mapped_before = journal_before.count('"event":"application_mapped"')
    guest.ssh(f"rm -f {LOCK_INTRUDER_MARKER}")
    # How many pixels the display has, read once from the session as it stands
    # unlocked: every check below is a fraction of it, and counting one color
    # across a frame already walks every pixel.
    unshut = guest.work / "before-lock.ppm"
    guest.hmp(f"screendump {unshut}")
    total = ppm_summary(unshut)[0]
    press_key(guest, "meta_l-l")
    locked = settle_frame(
        guest,
        "locked",
        lambda frame: ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.9,
    )
    require(
        ppm_color_count(locked, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.9,
        "the lock screen did not cover the display",
        "inspect the generation's curtain composition and the exclusive scene plane",
        f"open {locked}",
    )
    require(
        ppm_color_count(locked, MENU_BAR_COLOR, tolerance=2) < MENU_PANEL_ABSENT,
        "the bar is still on the screen behind the lock",
        "inspect shell_outputs while the session is locked",
        f"open {locked}",
    )
    require(
        ppm_color_count(locked, SHELL_TEXT_COLOR, tolerance=0) > LOCK_PROMPT_TEXT_PIXELS,
        "the lock screen drew no prompt to type a passphrase into",
        "inspect push_lock_prompt and the scene detail ladder",
        f"open {locked}",
    )
    if while_locked is not None:
        while_locked(locked, total)

    # Types a shell command as the wrong passphrase: it succeeded in the terminal when unlocked, so
    # a created marker proves the lock failed to block input.
    begin_unlock(guest)
    type_text(guest, f"touch {LOCK_INTRUDER_MARKER_NAME}")
    press_key(guest, "ret")
    # And neither does the desktop's own keyboard answer to anything while it
    # stands: this combination opens a terminal on an unlocked session.
    press_key(guest, "meta_l-q")
    refused_log, _ = wait_for_journal(
        guest,
        journal_before,
        lambda log: '"event":"session_authentication_answered","credential":"password","outcome":"rejected"'
        in log,
        20,
    )
    require(
        '"event":"session_authentication_answered","credential":"password","outcome":"rejected"' in refused_log,
        "the broker never refused the wrong passphrase the lock screen offered",
        "inspect the credential check and its answer channel",
        "journalctl -t seeddesk -o cat | grep session_authentication",
    )
    verify_lock_intruder_marker_absent(guest)
    require(
        refused_log.count('"event":"application_mapped"') == mapped_before,
        "a shortcut typed at the lock screen still launched a program",
        "inspect handle_key: the lock screen answers before every shortcut",
        "journalctl -t seeddesk -o cat | grep application_mapped",
    )
    refused = settle_frame(
        guest,
        "lock-refused",
        lambda frame: ppm_color_count(frame, LOCK_REFUSED_COLOR, tolerance=2) > 0,
    )
    require(
        ppm_color_count(refused, LOCK_REFUSED_COLOR, tolerance=2) > 0,
        "the lock screen never said the passphrase was wrong",
        "inspect lock_answer_line and the field's edge color",
        f"open {refused}",
    )
    require(
        ppm_color_count(refused, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.9,
        "a refused passphrase left the session unlocked",
        "inspect resolve_lock_attempt",
        f"open {refused}",
    )

    # The broker makes the next attempt wait after a refusal, and the screen
    # sits that wait out rather than offering a passphrase it knows will be
    # turned away.
    time.sleep(LOCK_COOLDOWN_SECONDS)
    begin_unlock(guest)
    type_text(guest, selected_guest_recipe().password)
    press_key(guest, "ret")
    accepted_log, _ = wait_for_journal(
        guest,
        refused_log,
        lambda log: '"event":"session_authentication_answered","credential":"password","outcome":"accepted"'
        in log,
        20,
    )
    require(
        '"event":"session_authentication_answered","credential":"password","outcome":"accepted"' in accepted_log,
        "the account's own passphrase was not accepted",
        "inspect the PAM helper transaction and account policy",
        "journalctl -t seeddesk -o cat | grep session_authentication",
    )
    unlocked = settle_frame(
        guest,
        "unlocked",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
    )
    require(
        ppm_color_count(unlocked, MENU_BAR_COLOR, tolerance=2) > 5000,
        "the desktop did not come back after the passphrase was accepted",
        "inspect resolve_lock_attempt and the scene it composes once unlocked",
        f"open {unlocked}",
    )
    require(
        ppm_color_count(unlocked, LOCK_CURTAIN_COLOR, tolerance=2) < total * 0.5,
        "the lock screen is still covering the desktop it unlocked",
        "inspect compose_scene while unlocked",
        f"open {unlocked}",
    )


def launch_popup_probe(
    guest: Guest, journal: str
) -> tuple[str, tuple[int, int, int, int]]:
    from .interactive import observe_new_launch_from_menu

    entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Popup Probe\n"
        "Exec=/opt/seeddesk/seeddesk-wayland-probe --popup-probe "
        f"--state-directory {POPUP_PROBE_STATE_DIRECTORY}\n"
        "Terminal=false\n"
        "Categories=Utility;\n"
    )
    guest.ssh(
        f"rm -rf {POPUP_PROBE_STATE_DIRECTORY}; "
        f"printf %s {shlex.quote(entry)} | sudo tee {POPUP_PROBE_ENTRY_PATH} >/dev/null"
    )
    press_key(guest, "esc")
    journal, opened = observe_new_launch_from_menu(guest, "popup probe", "desktop-entry", seconds=40)
    window = opened.rectangle
    require(
        opened and window is not None,
        "the isolated popup fixture mapped no window",
        "launch the VM's Wayland popup probe through the generic desktop-entry registry",
        f"cat {POPUP_PROBE_ENTRY_PATH}; journalctl -t seeddesk -o cat; "
        "pgrep -af 'seeddesk-wayland-probe --popup-probe'",
    )
    assert window is not None
    return journal, window


def close_popup_probe(guest: Guest, journal: str) -> str:
    unmapped = journal_event_count(
        journal, "application_unmapped", application_id="desktop-entry"
    )
    press_key(guest, "alt-f4")
    journal, closed = wait_for_journal(
        guest,
        journal,
        lambda log: journal_event_count(
            log, "application_unmapped", application_id="desktop-entry"
        )
        > unmapped,
        20.0,
    )
    # Cleanup, outside the operation a missed close may have spent.
    with suspend_operation():
        guest.ssh(
            f"sudo rm -f {POPUP_PROBE_ENTRY_PATH}; "
            f"rm -rf {POPUP_PROBE_STATE_DIRECTORY}"
        )
    require(
        closed,
        "the popup fixture did not close back to the terminal",
        "route Alt+F4 to the focused fixture and restore focus to the window below it",
        "journalctl -t seeddesk -o cat | grep application_unmapped",
    )
    return journal


def verify_a_submenu_is_kept_on_the_display(guest: Guest) -> None:
    """Guards against positioning submenus relative to the underlying window instead of the parent
    menu (which pushed e.g. browser History submenus off-screen right). Requests an impossible
    screen-wide submenu from the parent menu's right edge so flip reverts and slide must align its
    left edge to x=0, while Right arrow verifies the menu chain holds the keyboard grab.
    """
    # The fixture's own answer for the chain, which a desktop launch writes
    # into the private /tmp it is given rather than the harness's own.
    report = (
        "sudo cat /proc/$(pgrep -f 'seeddesk-wayland-probe --popup-probe' | head -1)"
        f"/root{POPUP_PROBE_STATE_DIRECTORY}/{POPUP_PROBE_SUBMENU_REPORT}"
    )
    press_key(guest, "right")
    frame = settle_frame_or_evidence(
        guest,
        "popup-probe-submenu",
        lambda frame: ppm_color_count(frame, POPUP_PROBE_SUBMENU_COLOR) > 10_000,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    drawn = color_bounds(frame, POPUP_PROBE_SUBMENU_COLOR)
    require(
        drawn is not None,
        "the menu standing on the desktop never drew a submenu of its own",
        "configure a popup whose parent is another popup, and render it above the "
        "menu it hangs on",
        f"open {frame}; {report}; journalctl -t seeddesk -o cat",
    )
    assert drawn is not None
    width, _, _ = ppm_image(frame)
    require(
        drawn[0] <= 2 and drawn[2] >= width - 3,
        f"the submenu was drawn across columns {drawn[0]}..{drawn[2]} of a "
        f"{width}-wide display, so the desktop measured its room from somewhere "
        "other than the menu it hangs on and put it off the screen",
        "state the constraint target in the popup's own parent surface's coordinates, "
        "which for a submenu means taking off the offsets of every menu between it and "
        "the window",
        f"open {frame}; {report}",
    )


def verify_application_context_menu(guest: Guest) -> None:
    """Right-click inside an ordinary toolkit app and prove its own menu.

    SeedDesk has no context menu of its own to show here, and must not grow
    one: the press reaches the focused client, which answers with an
    xdg_popup it positions, sizes, and paints itself. The broker's whole job
    is to configure that popup, stack and draw it above its window, and route
    the seat into it. So the proof is threefold — the broker records a popup
    for the fixture, the frame changes across far more pixels than a cursor
    could ever touch, and Escape, which only the
    menu's own keyboard grab can be reacting to, puts the screen back.

    The button is held down until the menu is up, tremored, and let go
    afterwards, which is the order a hand does it in: a menu answers the press,
    so the release that ends that press always arrives with the menu already
    covering the cursor that asked for it, and a hand on a mouse always moves
    it a little in between. That release belongs to the press, and the menu
    must not be handed it — a menu that gets it reads it as picking whichever
    entry the client drew under the pointer, which is what right-clicking a
    picture in a browser used to do. The tremor is the whole point of pressing
    it this way: a resting pointer is spared by the reading that refuses to
    move a route the desktop changed under it, and only the press's own place
    can spare one that moved. Waiting for the popup takes far longer than the
    half second a GTK menu ignores an early release for, so what survives the
    release here is the broker's routing rather than the toolkit's own guard.

    The VM's own bounded Wayland probe supplies the otherwise ordinary client;
    this check adds no desktop-application dependency and closes it before
    returning.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    journal, window = launch_popup_probe(guest, journal)
    x, y, width, height = window
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest,
        desktop_point(outputs, 0, (x + width // 2, y + height // 2)),
        pointer_bounds,
        settle=0.2,
    )
    # Pointer motion over a GTK window can raise a hover affordance of its
    # own, such as an overlay scrollbar, which fades out on its own timer.
    # Letting that settle first keeps it out of the comparison.
    time.sleep(1.5)
    before = guest.work / "popup-probe-before-context-menu.ppm"
    guest.hmp(f"screendump {before}")
    popups = journal.count('"event":"popup_created"')
    dismissals = journal.count('"event":"popup_dismissed"')

    # Held-release/tremor routing is deterministic in headless/full_protocols.rs.
    # This leaf keeps physical popup/submenu placement and scanout only.
    click_pointer_button_after_guest_acknowledges(guest, 2, 0x111, "BTN_RIGHT")
    journal, created = wait_for_journal(
        guest, journal, lambda log: log.count('"event":"popup_created"') > popups,
        ACTION_OUTCOME_TIMEOUT)
    require(
        created,
        "right-clicking inside the fixture produced no popup from the application",
        "configure, track, and map the client's xdg_popup in the broker",
        "journalctl -t seeddesk -o cat",
    )
    require(
        re.search(
            rf'"event":"popup_created"[^\n]*'
            r'"application_id":"desktop-entry"',
            journal,
        )
        is not None,
        "the popup the right-click opened is not rooted in the fixture window",
        "resolve a popup's root surface to the canonical window that owns it",
        "journalctl -t seeddesk -o cat",
    )
    # A menu covers the fixture with its own frame, entries, and drop shadow.
    # The settled window has no animation large enough to cross this margin.
    menu = settle_frame(
        guest,
        "popup-probe-context-menu",
        lambda frame: changed_pixels_above_the_bar(before, frame) > 3000,
    )
    drawn = changed_pixels_above_the_bar(before, menu)
    require(
        drawn > 3000,
        f"the application's context menu changed only {drawn} pixels, so it was never drawn",
        "render every popup of a window above that window and give it frame callbacks",
        f"open {before}; open {menu}",
    )

    verify_a_submenu_is_kept_on_the_display(guest)

    press_key(guest, "esc")
    dismissed = settle_frame(
        guest,
        "popup-probe-context-menu-dismissed",
        lambda frame: changed_pixels_above_the_bar(before, frame) < 1000,
    )
    left_over = changed_pixels_above_the_bar(before, dismissed)
    require(
        left_over < 1000,
        f"Escape left {left_over} changed pixels behind, so either the menu never received it "
        "or the seat never returned to the window underneath",
        "give a grabbing popup the keyboard focus its grab asks for, and re-apply the "
        "generation's own focus once the grab ends",
        f"open {before}; open {dismissed}",
    )
    journal, _ = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"popup_dismissed"') > dismissals,
        ACTION_OUTCOME_TIMEOUT,
    )
    require(
        journal.count('"event":"popup_dismissed"') > dismissals,
        "the dismissed menu was never destroyed by its client",
        "release the seat and drop the popup when its client destroys it",
        "journalctl -t seeddesk -o cat",
    )
    close_popup_probe(guest, journal)

    # Leave the pointer where the terminal launch had put it, so every later
    # window placement in this test starts from the position it always has.
    clamp_pointer_into_the_primary_corner(guest)

from __future__ import annotations

from .guest_recipes import selected_guest_recipe

from pathlib import Path
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .unlock_prompt import begin_unlock

from .core import require
from .journal import journal_event_count, journal_snapshot, wait_for_journal
from .keyboard import (
    press_key,
    type_text,
)
from .pointer import (
    click_right,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
    send_pointer_motion,
)
from .visual import (
    ppm_color_count,
    ppm_region_color_count,
    ppm_summary,
    settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    LOCK_CURTAIN_COLOR,
    MENU_BAR_COLOR,
    MENU_PANEL_COLOR,
    MENU_PANEL_DRAWN,
    MENU_ROW_SELECTED_COLOR,
    MENU_ROW_SELECTED_PIXELS,
    NOTIFICATION_CARD_COLOR,
    SEEDTERM_APPLICATION_ID,
)

def type_terminal_command(guest: Guest, command: str) -> None:
    type_text(guest, command)
    press_key(guest, "ret")


def clear_terminal_input_line(guest: Guest) -> None:
    """Use Ctrl+U instead of Ctrl+C: SIGINT lets Bash/readline flush/drop the first char of the next
    command while restoring the prompt, whereas Ctrl+U is an ordered line-edit byte consumed before
    subsequent input.
    """
    press_key(guest, "ctrl-u")


# QEMU renders a powered-off display as a black frame ("Display output is not active."), shown by
# broker sleep protection or idle power-down instead of a lock curtain, so it cannot tell if the
# session is locked.
INACTIVE_OUTPUT_COLOR = (0, 0, 0)


def output_inactive(frame: Path) -> bool:
    return ppm_color_count(frame, INACTIVE_OUTPUT_COLOR, tolerance=2) > ppm_summary(frame)[0] * 0.9


def wake_inactive_output(guest: Guest, name: str) -> Path:
    """Pointer motion wakes the display without dismissing a lock curtain, clicking controls, or
    typing into a password field; each placeholder sample moves again because an unconsumed wake
    leaves nothing to wait for.
    """
    direction = 1

    def woken(frame: Path) -> bool:
        nonlocal direction
        if not output_inactive(frame):
            return True
        send_pointer_motion(guest, direction, 0)
        direction = -direction
        return False

    frame = settle_frame(guest, f"{name}-lock-probe-woken", woken, interval=0.2,
                         deadline_seconds=ACTION_OUTCOME_TIMEOUT)
    require(
        not output_inactive(frame),
        "the powered-off display did not come back for pointer motion, so nothing could say whether the session was locked",
        "wake the outputs on relative pointer motion",
        f"open {frame}; journalctl -t seeddesk -o cat | grep power_display_changed",
    )
    return frame


def unlock_session_if_needed(guest: Guest, name: str) -> bool:
    """Inspect a captured frame (waking any inactive output first) rather than guessing lock state
    from elapsed time: a loaded guest or protected power-service failure can lock and blank the
    screen, sending clicks into the curtain.
    """
    probe = guest.work / f"{name}-lock-probe.ppm"
    guest.hmp(f"screendump {probe}")
    if output_inactive(probe):
        probe = wake_inactive_output(guest, name)
    total = ppm_summary(probe)[0]
    if ppm_color_count(probe, LOCK_CURTAIN_COLOR, tolerance=2) <= total * 0.9:
        return False

    press_key(guest, "esc")
    begin_unlock(guest)
    type_text(guest, selected_guest_recipe().password)
    press_key(guest, "ret")
    unlocked = settle_frame(
        guest,
        f"{name}-unlocked",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(unlocked, MENU_BAR_COLOR, tolerance=2) > 5000
        and ppm_color_count(unlocked, LOCK_CURTAIN_COLOR, tolerance=2)
        < total * 0.5,
        "the VM harness could not unlock the desktop account when its next action needed the bare desktop",
        "authenticate the observed lock screen before sending desktop input",
        f"open {probe} and {unlocked}; journalctl -t seeddesk -o cat | grep session_authentication",
    )
    return True


# How far around the desktop click a notification card is looked for. A card
# fills that box; fewer than a quarter of its pixels in the card's colour, which
# differs from the bare desktop's by more than the tolerance, is no card.
NOTICE_CLEARANCE = 20


def open_seedterm_from_desktop_menu(guest: Guest) -> None:
    """Use desktop context menu (not Super+Q) to prove folder launch uses the catalog app; target
    top-right of output 0 (opposite tile growth, clear of bottom bar) after prior notice cards
    clear, leaving pointer there for later cases.
    """
    outputs, pointer_bounds = guest_pointer_space(guest)
    left, top, width, _ = outputs[0]["snapshot"]
    settle_frame(
        guest,
        "desktop-terminal-notices-gone",
        lambda frame: ppm_region_color_count(
            frame,
            NOTIFICATION_CARD_COLOR,
            left=left + width - 80 - NOTICE_CLEARANCE,
            top=top + 100 - NOTICE_CLEARANCE,
            right=left + width - 80 + NOTICE_CLEARANCE,
            bottom=top + 100 + NOTICE_CLEARANCE,
            tolerance=1,
        )
        < NOTICE_CLEARANCE * NOTICE_CLEARANCE,
        interval=0.5,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    # Check lock state from the frame right before desktop input, because an earlier Super+L or idle
    # lock on a non-harness session (harness launches disable idle lock) would intercept the click.
    unlock_session_if_needed(guest, "desktop-terminal")
    place_pointer_with_relative_mouse(
        guest,
        desktop_point(outputs, 0, (width - 80, 100)),
        pointer_bounds,
    )
    time.sleep(0.2)
    click_right(guest)
    menu = settle_frame(
        guest,
        "desktop-terminal-menu",
        lambda frame: ppm_color_count(frame, MENU_PANEL_COLOR, tolerance=2)
        > MENU_PANEL_DRAWN,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(menu, MENU_PANEL_COLOR, tolerance=2) > MENU_PANEL_DRAWN,
        "the bare desktop opened no context menu on output zero",
        "show the desktop folder commands on a right click over its empty background",
        f"open {menu}",
    )
    unselected = ppm_color_count(menu, MENU_ROW_SELECTED_COLOR, tolerance=2)
    # New Folder, New File, then Open Terminal Here. No row is selected by the
    # press that opens the offset panel, so three Down presses reach the third.
    press_key(guest, "down", times=3)
    selected = settle_frame(
        guest,
        "desktop-terminal-menu-selected",
        lambda frame: ppm_color_count(
            frame, MENU_ROW_SELECTED_COLOR, tolerance=2
        )
        > unselected + MENU_ROW_SELECTED_PIXELS,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    selected_pixels = ppm_color_count(
        selected, MENU_ROW_SELECTED_COLOR, tolerance=2
    )
    require(
        selected_pixels > unselected + MENU_ROW_SELECTED_PIXELS,
        "the desktop menu did not select Open Terminal Here before Enter",
        "wait for the arrow presses to visibly select the terminal row",
        f"open {menu} and {selected}; journalctl -t seeddesk -o cat",
    )
    journal = journal_snapshot(guest)
    mapped_before = journal_event_count(
        journal, "application_mapped", application_id=SEEDTERM_APPLICATION_ID
    )
    press_key(guest, "ret")
    journal, terminal_mapped = wait_for_journal(
        guest,
        journal,
        lambda log: journal_event_count(
            log, "application_mapped", application_id=SEEDTERM_APPLICATION_ID
        )
        > mapped_before,
        25.0,
    )
    require(
        terminal_mapped,
        "Open Terminal Here started no mapped SeedTerm window",
        "wait for the selected desktop command to map its catalog application before sending client input",
        "journalctl -t seeddesk -o cat | grep application_mapped",
    )


def verify_seedterm_desktop_directory(guest: Guest, *, submit=None) -> None:
    """Keep the folder-menu check while allowing an optional shared completed-operation driver from
    a startup-allocated fixture; other callers retain the legacy receiver until migrated.
    """
    def complete(command, marker, *, expected_contents=None):
        if submit is not None:
            return submit(command, marker, seconds=20.0)
        if expected_contents is None:
            return submit_terminal_command(guest, command, marker, seconds=20.0)
        return submit_terminal_command(guest, command, marker, seconds=20.0,
                                       expected_contents=expected_contents)

    # Record the initial directory before cd-ing back to home for older scenarios, making the
    # typed-path contract observable rather than trusting only launch event acceptance.
    initial_directory = "/home/seedtest/.seeddesk-seedterm-initial-directory"
    marker_name = ".seeddesk-seedterm-home"
    marker = f"/home/seedtest/{marker_name}"
    desktop_marker = f"/home/seedtest/Desktop/{marker_name}"
    guest.ssh(f"rm -f {initial_directory} {marker} {desktop_marker}")
    directory_ready = complete(
        f"pwd > {initial_directory}",  # atomic-write: exempt read after the command's completion receipt
        initial_directory,
        expected_contents="/home/seedtest/Desktop",
    )
    recorded_directory = guest.ssh(
        f"cat {initial_directory}", check=False
    ).stdout.strip()
    require(
        directory_ready,
        "the mapped SeedTerm never accepted the initial-directory probe",
        "route physical keyboard input to SeedTerm after its mapped-window fence",
        f"cat {initial_directory}; journalctl -t seeddesk -o cat; pgrep -af app-seedterm",
    )
    require(
        recorded_directory == "/home/seedtest/Desktop",
        f"Open Terminal Here started SeedTerm in {recorded_directory!r}, not the selected Desktop folder",
        "pass the selected directory through SeedTerm's typed open-path launch slot",
        f"cat {initial_directory}; journalctl -t seeddesk -o cat; pgrep -af app-seedterm",
    )
    require(
        complete(
            f"cd && touch {marker_name}",
            marker,
        ),
        "SeedTerm opened from the desktop menu but its shell never became ready",
        "route keyboard input to Open Terminal Here and start its shell in the requested folder",
        f"test -e {marker}; journalctl -t seeddesk -o cat; pgrep -af app-seedterm",
    )
    # The relative marker proves the completed current-shell cd took effect.
    guest.ssh(f"rm -f {initial_directory} {marker} {desktop_marker}")


def launch_seedterm_from_desktop_menu(guest: Guest) -> None:
    open_seedterm_from_desktop_menu(guest)
    verify_seedterm_desktop_directory(guest)


def terminal_command_directory(nonce: str) -> str:
    return f"/home/seedtest/.sd{nonce}"


def submit_terminal_command(
    guest: Guest,
    command: str,
    path: str,
    *,
    seconds: float,
    expected_contents: str | None = None,
) -> bool:
    """Repeat only a harmless source handshake to prove Bash parsed a complete line (not reserving
    focus); stage the body separately, never replay after uncertain delivery, and keep
    claims/sources until guest teardown.
    """
    import json
    import uuid
    from .causal_wait import await_condition, ConditionExpired
    from .configuration import Clock
    from .operation import Deadline, OperationExpired, current_deadline, operation_scope
    from .terminal_command import (ShellIdentity, TerminalCommandUncertain,
                                   command_source, completed_status, readiness_source)

    def observed_focus() -> tuple[str, int, int] | None:
        value = json.loads(guest.ssh("/opt/seeddesk/seeddeskctl observe-desktop").stdout)
        windows = [item for item in value.get("windows", [])
                   if item.get("focused") and item.get("shown") and item.get("mapped")]
        if (not value.get("windows_complete") or len(windows) != 1
                or windows[0].get("application_id") != SEEDTERM_APPLICATION_ID
                or not value.get("session_id") or windows[0].get("launch_serial") is None):
            return None
        return value["session_id"], windows[0]["id"], windows[0]["launch_serial"]

    def focus() -> tuple[str, int, int]:
        current = observed_focus()
        if current is None:
            raise RuntimeError("terminal submission requires one observed focused SeedTerm window")
        return current

    def read(receipt: str, limit: int = 512) -> str:
        return guest.ssh(f"head -c {limit} -- {shlex.quote(receipt)}", check=False).stdout

    def stage(source: str, contents: str) -> None:
        quoted = shlex.quote(source)
        guest.ssh(f"printf %s {shlex.quote(contents)} > {quoted} && "  # atomic-write: exempt sourced by a line typed only after this ssh returned
                  f"chown seedtest:seedtest {quoted} && chmod 400 {quoted}")

    deadline = current_deadline()
    deadline = deadline.cap(seconds) if deadline else Deadline.after(
        seconds, clock=Clock(time.monotonic, time.sleep))
    with operation_scope(deadline, guest=guest) as deadline:
        # A preexisting business marker is not causally attributable to this
        # command, even if its contents already happen to match.
        if guest.ssh(f"test -e {shlex.quote(path)}", check=False).returncode == 0:
            raise ValueError("terminal command business evidence must be absent before submission")
        nonce = uuid.uuid4().hex
        directory = terminal_command_directory(nonce)
        guest.ssh(f"mkdir -m 700 -- {shlex.quote(directory)} && "
                  f"chown seedtest:seedtest {shlex.quote(directory)}")
        # A probe may still be queued when its short observation ends. Keep
        # that operation's source and nonce across harmless pokes so a late
        # receiver receipt remains observable. The body below is sent once.
        ready_nonce = uuid.uuid4().hex
        source = f"{directory}/r1"
        receipt = f"{source}.ready"
        stage(source, readiness_source(ready_nonce, receipt))
        # Wait for window focus before probing: the desktop grants keyboard focus slightly after
        # mapping, so a mapping fence alone is insufficient; once held, any focus change still
        # fails.
        try:
            await_condition(observed_focus, lambda current: current is not None,
                            boundary="one focused SeedTerm window", seconds=deadline.remaining)
        except (ConditionExpired, OperationExpired) as error:
            raise RuntimeError(
                "terminal submission requires one observed focused SeedTerm window") from error
        target = None
        while True:
            deadline.check("terminal shell readiness")
            current = focus()
            if target is not None and current != target:
                raise RuntimeError("the focused terminal changed during shell readiness")
            target = current
            clear_terminal_input_line(guest)
            type_terminal_command(guest, f". {source}")
            try:
                identity = await_condition(
                    lambda: ShellIdentity.receipt(read(receipt), ready_nonce),
                    lambda identity: identity is not None,
                    boundary="the terminal shell readiness receipt",
                    seconds=1.0)
                break
            except (ConditionExpired, OperationExpired):
                deadline.check("terminal shell readiness")
        source = f"{directory}/command"
        stage(source, command_source(nonce, directory, identity, command))
        if focus() != target:
            raise RuntimeError("the focused terminal changed before command submission")
        deadline.check("terminal command submission")
        try:
            clear_terminal_input_line(guest)
            type_terminal_command(guest, f". {source}")
        except BaseException as error:
            error.add_note("terminal command delivery is uncertain; its body was not replayed")
            raise

        def finished() -> bool:
            status = completed_status(read(f"{directory}/completed"), nonce, identity)
            if status is None:
                return False
            if status != 0:
                raise RuntimeError(f"the terminal command completed with shell status {status}")
            if guest.ssh(f"test -e {shlex.quote(path)}", check=False).returncode != 0:
                return False
            if expected_contents is None:
                return True
            contents = read(path, 65537)
            # A bounded prefix cannot establish exact whole-file contents.
            return len(contents.encode()) <= 65536 and contents.strip() == expected_contents

        try:
            deadline.check("terminal command outcome")
            await_condition(finished, bool, boundary="the terminal command receiver and business outcome",
                            seconds=deadline.remaining)
        except (ConditionExpired, OperationExpired) as error:
            raise TerminalCommandUncertain(
                "the terminal command has no matching completed business outcome; its body was not replayed"
            ) from error
        return True

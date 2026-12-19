from __future__ import annotations

from pathlib import Path
import re
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds
from .causal_wait import await_condition
from .core import require
from .interactive import semantic_ui_inventory
from .journal import journal_event_count, journal_snapshot, wait_for_journal
from .keyboard import press_key
from .mutator_process import mutator_guardian_pids
from .semantic_operations import ChangedProvider, Selector
from .pointer import (
    click_left_until_window_menu_closes,
    click_pointer_button_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
    steer_pointer,
)
from .visual import (
    settle_frame_or_evidence,
    focused_bar_button,
    ppm_image,
    window_menu_panel,
    window_menu_row_center,
    window_menu_row_pixels,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MUTATOR_CLOSE_ROW,
    MUTATOR_MAPPED_PATTERN,
    MUTATOR_SWITCH_LIST_ROW,
    MUTATOR_WINDOW_LIST_ROWS,
    POINTER_ROW_TOLERANCE,
)


def committed_menu_row(inventory, label, *, session):
    """Read a committed shell row only from one complete current provider."""
    if inventory.get("session_id") != session:
        raise ChangedProvider("the window menu belongs to another desktop session")
    selector = Selector("seeddesk-desktop", "menu_item", label,
                        ancestor=("menu", "Window menu"), session=session)
    sources = [source for source in inventory.get("sources", [])
               if source.get("application_id") == "seeddesk-desktop"]
    if (len(sources) != 1 or sources[0].get("window") is not None
            or sources[0].get("status") != "complete"
            or sources[0].get("nodes_complete") is not True):
        return None
    rows = selector.matching(inventory, enabled=True, supports_press=True)
    return rows[0] if rows else None


def await_committed_menu_row(guest, label, *, session, deadline):
    """Wait for adoption without dispatching the action that caused it again."""
    return await_condition(
        lambda: committed_menu_row(
            semantic_ui_inventory(guest, within_seconds=deadline.remaining),
            label, session=session),
        lambda row: row is not None,
        boundary=f"the installed window's committed {label!r} menu row",
        seconds=deadline.remaining, interval=0.1)


def verify_bar_tab_menu(guest: Guest, journal: str, *, backend, deadline) -> str:
    """Tests rendered bar-menu pixels and client close handling (tag delivery and archive
    redeclaration are covered headlessly). Opens a second Mutator window so the bar chip represents
    two windows—forcing per-window menu access via the chip's window list—and closes it via the
    tested entry.
    """
    surviving = mutator_guardian_pids(guest)
    require(
        len(surviving) == 1,
        "the bar-menu check did not start from exactly one long-lived Mutator process",
        "keep the single earlier Mutator running before opening the second window",
        "pgrep -af mutator",
    )
    opening_frame = guest.work / "bar-menu-closed.ppm"
    guest.hmp(f"screendump {opening_frame}")
    screen_width, screen_height, _ = ppm_image(opening_frame)
    outputs, pointer_bounds = guest_pointer_space(guest)
    require(
        window_menu_panel(opening_frame) is None,
        "a window menu was already drawn before anything opened one",
        "draw a window button's menu only while one is open",
        f"open {opening_frame}",
    )

    # A fresh window takes the keyboard, so its own bar button is the armed one
    # from the moment the desktop reports the handover.
    mapped_before = len(re.findall(MUTATOR_MAPPED_PATTERN, journal))
    activated_before = journal.count("mutator_window_configure activated=true")
    deactivated_before = journal.count("mutator_window_configure activated=false")
    owned = backend.reserve_disposable(deadline=deadline)
    owned.dispatching()
    press_key(guest, "meta_l-a")
    target = backend.await_keyboard_on_arrival(owned.await_instance(deadline=deadline),
                                               deadline=deadline)
    guardian = backend.require_disposable(target, deadline=deadline)
    journal, opened = wait_for_journal(
        guest,
        journal,
        lambda log: len(re.findall(MUTATOR_MAPPED_PATTERN, log)) > mapped_before
        and log.count("mutator_window_configure activated=true") > activated_before
        and log.count("mutator_window_configure activated=false") > deactivated_before,
        30,
    )
    # A miss may have spent what was left of the operation, and fails below
    # whichever guardians run: they are read only for a window that opened.
    second_window = mutator_guardian_pids(guest) - surviving if opened else set()
    require(
        opened and second_window == {str(guardian.pid)},
        "the second Mutator window never opened and took the keyboard",
        "launch the application a menu shortcut names and focus the window it maps",
        "journalctl -t seeddesk -o cat; pgrep -af mutator",
    )
    def open_menu(name: str, label: str) -> tuple[Path, tuple[int, int, int, int]]:
        """Right-clicks the new window's row in the bar chip's window list (the chip menu acts on
        both windows; the strip orders windows by arrival, so the focused new window is last).
        """
        backend.require_disposable(target, deadline=deadline)
        frame = guest.work / f"bar-menu-{name}.ppm"
        button = None
        with bounded_wait(MarginKind.FRAME_UPDATE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the focused window's bar button")) as wait:
            while not wait.expired:
                guest.hmp(f"screendump {frame}")
                button = focused_bar_button(frame)
                if button:
                    wait.matched = True
                    break
                time.sleep(0.2)
        require(
            button is not None,
            "the bar never armed a button for the window holding the keyboard",
            "draw the focused window's bar button armed",
            f"open {frame}",
        )
        left, top, right, _ = button
        # Jumps directly to the chip via the relative mouse (the device whose hover opens the chip,
        # preventing an independently polled tablet from leaving the pointer behind, and avoiding
        # slow resize-cursor frame exchanges on a loaded VM).
        chip_x = (left + right) // 2
        place_pointer_with_relative_mouse(
            guest,
            # The pointer is drawn from its hotspot down, so a press aimed at
            # the button's lower rows could not be located on screen at all.
            desktop_point(outputs, 0, (chip_x, top + 3)),
            pointer_bounds,
        )
        # The chip's window list shares the same panel shade as context menus, so its bounds are
        # captured first to aim the click and distinguish the menu below from the list.
        list_frame = guest.work / f"bar-tab-list-{name}.ppm"
        listed_panel = None
        with bounded_wait(MarginKind.FRAME_UPDATE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the chip's window list")) as wait:
            while not wait.expired:
                guest.hmp(f"screendump {list_frame}")
                listed_panel = window_menu_panel(list_frame)
                if listed_panel:
                    wait.matched = True
                    break
                time.sleep(0.2)
        require(
            listed_panel is not None,
            "the hovered Mutator chip drew no window list",
            "present the installed client's window rows before targeting one",
            f"open {list_frame}",
        )
        assert listed_panel is not None
        # The window this check opened is the last of them, so its row is the
        # bottom one. The list carries no dividers, so the row model the menu
        # is read by measures it exactly.
        row_center = (
            (listed_panel[0] + listed_panel[2]) // 2,
            window_menu_row_center(listed_panel, (MUTATOR_WINDOW_LIST_ROWS - 1, 0)),
        )
        steer_pointer(
            guest,
            f"bar-tab-row-{name}",
            (0, 0, screen_width - 1, screen_height - 1),
            row_center,
            tolerance=POINTER_ROW_TOLERANCE,
        )
        backend.require_disposable(target, deadline=deadline)
        click_pointer_button_after_guest_acknowledges(
            guest, 2, 0x111, "BTN_RIGHT", deadline_seconds=deadline.remaining)
        panel = None
        with bounded_wait(MarginKind.FRAME_UPDATE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the window row's menu")) as wait:
            while not wait.expired:
                guest.hmp(f"screendump {frame}")
                panel = window_menu_panel(frame)
                # The list wears the same shade, so the menu is the panel that
                # is not it: a frame caught before the press was answered reads
                # the list back and says nothing about the menu at all.
                if panel and panel != listed_panel:
                    wait.matched = True
                    break
                time.sleep(0.2)
        require(
            panel is not None and panel != listed_panel,
            "the secondary button on a window's row opened no menu",
            "open the menu of the window whose row was pressed",
            f"open {list_frame}; open {frame}",
        )
        assert panel is not None
        # Native tests own layout/hit offsets; this verifies rendered pixels and installed-client
        # adoption. Client action diagnostics precede menu Commit, so await the adopted row before
        # sampling art.
        await_committed_menu_row(guest, label, session=target.session, deadline=deadline)
        backend.require_disposable(target, deadline=deadline)
        guest.hmp(f"screendump {frame}")
        require(window_menu_panel(frame) == panel,
                "the committed window menu moved before its frame was read",
                "keep the exact open menu bound to its current declaration",
                f"open {frame}")
        return frame, panel

    def pick(panel: tuple[int, int, int, int], row: tuple[int, int], label: str) -> None:
        steer_pointer(
            guest,
            f"bar-menu-row-{row[0]}",
            (0, 0, screen_width - 1, screen_height - 1),
            ((panel[0] + panel[2]) // 2, window_menu_row_center(panel, row)),
            tolerance=6,
        )
        backend.require_disposable(target, deadline=deadline)
        await_committed_menu_row(guest, label, session=target.session, deadline=deadline)
        click_left_until_window_menu_closes(
            guest, panel, f"bar-menu-picked-{row[0]}-{row[1]}",
            deadline_seconds=deadline.remaining,
        )

    # Change the installed client's declaration as setup for the scanout
    # comparison below. Native tests prove tag delivery and archive behavior;
    # this completion fence precedes the next UI turn's redeclaration.
    first_frame, panel = open_menu("declared", "Archived chats")
    journal = journal_snapshot(guest)
    switched_before = journal.count("mutator_archive_view open=true")
    pick(panel, MUTATOR_SWITCH_LIST_ROW, "Archived chats")
    journal, switched = wait_for_journal(
        guest,
        journal,
        lambda log: log.count("mutator_archive_view open=true") > switched_before,
        ACTION_OUTCOME_TIMEOUT,
    )
    require(
        switched,
        "the client did not finish changing its declaration for the drawing check",
        "finish the archive-list action before comparing the redeclared row's pixels",
        "journalctl -t seeddesk -o cat",
    )

    # That entry reads as whichever list it would switch to, so the window has
    # since declared a different set — and the menu shows the set as it stands
    # now rather than the one it was opened on before.
    second_frame, reopened = open_menu("redeclared", "Working chats")
    require(
        (reopened[2] - reopened[0], reopened[3] - reopened[1])
        == (panel[2] - panel[0], panel[3] - panel[1]),
        f"the menu measured {reopened} against {panel} between two presses of"
        " one window's row",
        "compose one window's menu the same way both times it is opened",
        f"open {first_frame}; open {second_frame}",
    )
    original_row = window_menu_row_pixels(first_frame, panel, MUTATOR_SWITCH_LIST_ROW)

    def redeclared_pixels():
        guest.hmp(f"screendump {second_frame}")
        require(window_menu_panel(second_frame) == reopened,
                "the redeclared menu disappeared while waiting for its row pixels",
                "retain the one open menu until its committed row is scanned out",
                f"open {second_frame}")
        return window_menu_row_pixels(second_frame, reopened, MUTATOR_SWITCH_LIST_ROW)

    changed_row = await_condition(
        redeclared_pixels, lambda pixels: pixels != original_row,
        boundary="the committed replacement reaching the displayed menu row",
        seconds=deadline.remaining, interval=0.1)
    require(
        changed_row != original_row,
        "the entry the window redeclared is still drawn as it first read",
        "compose a window menu from the entries the client offers now",
        f"open {first_frame}; open {second_frame}",
    )

    # And the entry every menu of this kind carries. Closing is an ask the
    # client answers, so what proves it is the client's own exit — with the
    # window that was there before it left untouched.
    journal = journal_snapshot(guest)
    closed_before = journal_event_count(journal, "application_unmapped",
                                        application_id="mutator", window=str(target.window))
    close_requests_before = journal.count('"event":"window_close_requested"')
    pick(reopened, MUTATOR_CLOSE_ROW, "Close")
    journal, closed = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"window_close_requested"')
        > close_requests_before
        and journal_event_count(log, "application_unmapped", application_id="mutator",
                                window=str(target.window)) > closed_before
        and not (
            mutator_guardian_pids(guest) & second_window
        ),
        20,
    )
    require(
        closed,
        "the menu's Close entry did not reach the window's client and end it",
        "ask a window's own client to close it and let the client answer",
        "journalctl -t seeddesk -o cat; pgrep -af mutator",
    )
    backend.await_disposable_retired(target, deadline=deadline)
    require(
        mutator_guardian_pids(guest) == surviving
        and backend.require_survivor(deadline=deadline, focused=True),
        "closing one window through its bar menu took another window with it",
        "ask exactly the window the menu was opened for to close",
        "pgrep -af mutator",
    )
    final_frame = settle_frame_or_evidence(
        guest, "bar-menu-after-close", lambda frame: window_menu_panel(frame) is None
    )
    require(
        window_menu_panel(final_frame) is None,
        "the menu was still drawn after the entry it offered was picked",
        "put a window menu away with the entry that was picked from it",
        f"open {final_frame}",
    )
    return journal

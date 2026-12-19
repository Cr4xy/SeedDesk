from __future__ import annotations

import json
from pathlib import Path
import re
import shlex
import private_directories
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .margins import MarginKind, bounded_wait
from .desktop_apps import recorded_x_device_scales
from .journal import journal_event_count, wait_for_journal
from .keyboard import (
    press_key,
    switch_display_vt,
)
from .launch import launch_command
from .mutator_process import application_client_pid, application_started_pids
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_right,
    double_click_left,
    guest_pointer_space,
    latest_wayland_socket,
    place_pointer_with_relative_mouse,
    send_pointer_motion,
    steer_pointer,
)
from .shell_session import close_popup_probe, launch_popup_probe
from .terminal import launch_seedterm_from_desktop_menu
from .visual import (
    settle_frame_or_evidence,
    bar_strip_color_pixels,
    ppm_color_count,
    ppm_image,
    settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    DESKTOP_FOLDER_COLOR,
    DESKTOP_STATE_PATH,
    DESKTOP_STORE_SCHEMA,
    SEEDTERM_APPLICATION_ID,
    MENU_BAR_COLOR,
    MENU_BAR_HEIGHT,
    SECOND_DISPLAY_DEVICE,
    SHELL_TEXT_COLOR,
    TRUSTED_CONTROLLER_PATH,
)
from .x_server_refusal import verify_an_unusable_managed_x_server_refuses_x11
from .xwayland import (
    await_terminal_shell,
    verify_nemo_is_absent,
)

def display_logical_size(width: int, height: int, scale_percent: int) -> tuple[int, int]:
    """The logical size one mode occupies at one render scale, mirrored from
    `display_logical_size`: rounded, never truncated, so the layout computed
    here is the one the broker computes."""
    return (
        (width * 100 + scale_percent // 2) // scale_percent,
        (height * 100 + scale_percent // 2) // scale_percent,
    )


def connected_displays(journal: str) -> list[dict[str, object]]:
    displays: dict[str, dict[str, object]] = {}
    for line in journal.splitlines():
        if '"event":"output_connected"' not in line:
            continue
        name = re.search(r'"output":"([^"]+)"', line)
        mode = {
            field: int(value)
            for field, value in re.findall(r'"(width|height|refresh_mhz)":(-?\d+)', line)
        }
        if name is None or not {"width", "height", "refresh_mhz"} <= mode.keys():
            continue
        displays.pop(name.group(1), None)
        displays[name.group(1)] = {
            "output": name.group(1),
            "restored": '"restored":true' in line,
            **mode,
        }
    return list(displays.values())


def layout_records(lines: list[str]) -> list[str]:
    """Return full `output_layout_changed` records with `"requested":`; `broker_journal_message`
    (`src/diagnostics.rs`) emits a bare event-name copy microseconds apart via another channel that
    can reorder past the record.
    """
    return [
        line
        for line in lines
        if '"event":"output_layout_changed"' in line and '"requested":' in line
    ]


def restored_session_laid_out(journal: str) -> bool:
    """Return whether the session with restored connectors also recorded its applied layout; reading
    right when the last connector arrives can precede that layout and see an earlier session's
    record.
    """
    lines = journal.splitlines()
    restored = [
        index
        for index, line in enumerate(lines)
        if '"event":"output_connected"' in line and '"restored":true' in line
    ]
    return bool(restored) and bool(layout_records(lines[restored[-1] + 1 :]))


def restored_layout_was_requested(journal: str) -> bool:
    """Whether the last layout the journal records is one the desktop
    asked for, which is what an arrangement restored from the store is."""
    layouts = layout_records(journal.splitlines())
    return bool(layouts) and '"requested":true' in layouts[-1]


def desktop_folder_icon(frame: Path) -> tuple[int, int] | None:
    """Return the center of desktop folder icons (`DESKTOP_FOLDER_COLOR`), which uniquely marks
    tiles above the bar so clicks hit a tile at any render scale without recomputing generation
    layout.
    """
    width, height, pixels = ppm_image(frame)
    limit = max(height - MENU_BAR_HEIGHT, 0) * width * 3
    wanted = bytes(DESKTOP_FOLDER_COLOR)
    left, top, right, bottom = width, height, -1, -1
    offset = pixels.find(wanted, 0, limit)
    while offset != -1:
        # A three-byte match that does not start on a pixel boundary is the
        # tail of one pixel and the head of the next, not a pixel wearing this
        # color.
        if offset % 3 == 0:
            x, y = (offset // 3) % width, (offset // 3) // width
            left, top = min(left, x), min(top, y)
            right, bottom = max(right, x), max(bottom, y)
        offset = pixels.find(wanted, offset + 1, limit)
    if right < left or bottom < top:
        return None
    return ((left + right) // 2, (top + bottom) // 2)


def verify_the_desktop_shows_and_opens_what_it_holds(guest: Guest) -> None:
    """Prove `~/Desktop/album` renders and double-clicking opens it in File Explorer with Nemo
    absent, closing the unit-test gap of catalog install, path delivery, and window mapping on a
    cleared unscaled session.
    """
    verify_nemo_is_absent(guest)
    entry = "/home/seedtest/Desktop/album"
    guest.ssh(f"rm -f {DESKTOP_STATE_PATH}")
    guest.ssh(f"sudo -u seedtest mkdir -p {entry}")
    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    # The desktop is read again on a wall-clock tick, so the folder appears
    # within a second of the directory changing rather than immediately.
    drawn = settle_frame(
        guest,
        "desktop-folder",
        lambda frame: desktop_folder_icon(frame) is not None,
        interval=0.4,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    icon = desktop_folder_icon(drawn)
    require(
        icon is not None,
        f"the desktop drew no folder for {entry}",
        "draw every entry of the desktop directory on the primary display",
        f"open {drawn}; ls -l {entry}; journalctl -t seeddesk -o cat",
    )
    width, height, _ = ppm_image(drawn)
    # Clamp pointer onto the primary display and step off the corner before steering; a pointer left
    # on the secondary display is absent from its screendump and invisible right at the clamp
    # corner.
    clamp_pointer_into_the_primary_corner(guest)
    # The icon stands in the upper part of its tile, so the tile's own center
    # is that much below it: aiming there keeps the whole tolerance band the
    # steering is allowed to stop inside the tile.
    target = (icon[0], min(icon[1] + 23, max(height - MENU_BAR_HEIGHT, 0) - 1))
    steer_pointer(
        guest,
        "desktop-folder-pointer",
        (0, 0, width - 1, max(height - MENU_BAR_HEIGHT, 0) - 1),
        target,
    )
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    file_explorer_launches = len(application_started_pids(journal, "file-explorer"))
    file_explorer_mapped = journal_event_count(
        journal, "application_mapped", application_id="file-explorer"
    )
    interval = double_click_left(guest)
    journal, launched = wait_for_journal(
        guest,
        journal,
        lambda log: len(application_started_pids(log, "file-explorer"))
        > file_explorer_launches
        and journal_event_count(
            log, "application_mapped", application_id="file-explorer"
        )
        > file_explorer_mapped,
        ACTION_OUTCOME_TIMEOUT,
    )
    require(
        launched,
        "pressing the desktop folder twice never mapped File Explorer"
        f" (the guest produced the press pair in {interval:.2f}s)",
        "launch the active file-explorer catalog entry on the second press",
        f"open {drawn}; journalctl -t seeddesk -o cat",
    )
    launches = application_started_pids(journal, "file-explorer")
    client_pid = application_client_pid(journal, "file-explorer", launches[-1])
    require(
        client_pid is not None,
        "the desktop folder's File Explorer mapped without an authenticated client process",
        "associate the catalog launch's Wayland client with its broker-owned lifetime",
        "journalctl -t seeddesk -o cat",
    )
    assert client_pid is not None
    read_arguments = (
        "import json,pathlib,sys; "
        "raw=pathlib.Path(f'/proc/{sys.argv[1]}/cmdline').read_bytes(); "
        "print(json.dumps([part.decode() for part in raw.rstrip(b'\\0').split(b'\\0')]))"
    )
    argument_result = guest.ssh(
        f"python3 -c {shlex.quote(read_arguments)} {client_pid}", check=False
    )
    try:
        arguments = json.loads(argument_result.stdout)
    except json.JSONDecodeError:
        arguments = None
    require(
        argument_result.returncode == 0
        and isinstance(arguments, list)
        and arguments[1:] == [entry],
        f"desktop-folder File Explorer did not receive exactly {entry}: {arguments!r}",
        "preserve the directory as the catalog app's one typed open-path parameter",
        f"ps -p {client_pid} -o pid,args; journalctl -t seeddesk -o cat",
    )
    mapped_frame = guest.work / "desktop-folder-opened.ppm"
    guest.hmp(f"screendump {mapped_frame}")
    require(
        journal_event_count(
            journal, "application_mapped", application_id="file-explorer"
        )
        > file_explorer_mapped,
        "the launched File Explorer never mapped a window",
        "start the repository File Explorer through its active catalog entry",
        f"open {mapped_frame}; journalctl -t seeddesk -o cat",
    )
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")


def verify_a_menu_hears_the_display_it_is_drawn_on(
    guest: Guest, journal: str, scale_percent: int
) -> str:
    """Verify popups receive the display's render scale on this sole scaled desktop suite; popups
    sit outside window surface trees and miss move sweeps, causing magnified blur and misaimed
    toolkit clicks.
    """
    journal, window = launch_popup_probe(guest, journal)
    popups = journal.count('"event":"popup_created"')
    dismissals = journal.count('"event":"popup_dismissed"')
    x, y, width, height = window
    _, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest,
        (x + width // 2, y + height // 2),
        pointer_bounds,
    )
    click_right(guest)
    journal, created = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"popup_created"') > popups,
        ACTION_OUTCOME_TIMEOUT,
    )
    require(
        created,
        "right-clicking the scaled fixture produced no popup",
        "route the standard pointer press to the focused client and let it open a popup",
        "journalctl -t seeddesk -o cat | grep -e popup_created -e pointer",
    )
    announced = re.findall(r'"event":"popup_created"[^\n]*?"scale":([0-9.]+)', journal)
    expected = scale_percent / 100
    told = announced[-1] if announced else "no scale at all"
    require(
        bool(announced) and float(announced[-1]) == expected,
        f"the fixture's menu was told it draws at {told} on a {scale_percent}% desktop",
        "announce a popup's display and render scale as soon as the popup exists",
        "journalctl -t seeddesk -o cat | grep popup_created",
    )
    press_key(guest, "esc")
    # The menu holds the keyboard while it is up, so it has to be gone before
    # the fixture closes and returns focus to SeedTerm underneath it.
    journal, _ = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"popup_dismissed"') > dismissals,
        ACTION_OUTCOME_TIMEOUT,
    )
    return close_popup_probe(guest, journal)


def verify_a_subsurface_inherits_its_parent_scale(
    guest: Guest, scale_percent: int
) -> None:
    """Verify a child surface inherits its parent's integer and fractional scales before attaching
    any buffer; surfaces created before assigning subsurface role initially get scale 1 and must be
    updated once parented.
    """
    socket_path = latest_wayland_socket(guest)
    state = "/tmp/seeddesk-surface-scale-probe"
    guest.ssh(
        f"sudo rm -rf {state}; "
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(state, owner="seedtest:seedtest"))
    )
    expected_fractional = scale_percent * 120 // 100
    expected_integer = (scale_percent + 99) // 100
    probe = (
        f"env XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe "
        f"--state-directory {state} --surface-scale {expected_fractional}"
    )
    result = guest.ssh(
        "sudo -u seedtest sh -c " + shlex.quote(probe),
        check=False,
    )
    report_text = guest.ssh(
        f"cat {state}/surface-scale.json", check=False
    ).stdout
    report = json.loads(report_text) if report_text else {}
    require(
        result.returncode == 0
        and report.get("expected_fractional_scale") == expected_fractional
        and report.get("parent_fractional_scale") == expected_fractional
        and report.get("child_fractional_scale") == expected_fractional
        and report.get("expected_integer_scale") == expected_integer
        and report.get("parent_integer_scale") == expected_integer
        and report.get("child_integer_scale") == expected_integer,
        f"a child surface did not inherit its parent's {scale_percent}% output scale: "
        f"report={report}; stdout={result.stdout!r}; stderr={result.stderr!r}",
        "send output enter and preferred fractional scale to every surface in an assigned "
        "tree, including when a new subsurface role supplies the assignment",
        f"cat {state}/surface-scale.json; journalctl -t seeddesk -o cat",
    )


def verify_arranged_desktop_survives_a_restart(guest: Guest) -> None:
    """Verify the broker seeds connectors from the durable store before the first frame so an
    arranged desktop never flashes unarranged on restart; panel writes and atomic store ops are
    covered by unit tests.
    """
    scale_percent = 150
    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    # A cursor drawn over the bar would be counted against it, and the bar is
    # what measures the scale that came back.
    send_pointer_motion(guest, 200, -200)
    # The VT chord returns when the guest has let go of it, not when the
    # desktop behind it has drawn, so the bar is sampled to a deadline.
    unarranged = settle_frame_or_evidence(
        guest,
        "displays-unarranged",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.25,
    )
    unarranged_bar = ppm_color_count(unarranged, MENU_BAR_COLOR, tolerance=2)
    require(
        unarranged_bar > 5000,
        "the unarranged desktop drew no bar to measure a render scale against",
        "inspect the generation scene declaration and broker scene rendering",
        f"open {unarranged}",
    )
    displays = connected_displays(guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout)
    require(
        len(displays) == 2,
        f"the broker reported {len(displays)} connected displays, not the two pinned virtio GPUs",
        "restore both pinned virtio-gpu devices in the VM definition",
        "journalctl -t seeddesk -o cat | grep output_connected",
    )
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")

    # Build an arranged layout across all displays matching settings panel output; every store entry
    # must set `enabled` explicitly as required by the store.
    arranged: list[dict[str, object]] = []
    x = 0
    for index, display in enumerate(displays):
        width, height = display_logical_size(int(display["width"]), int(display["height"]), scale_percent)
        require(
            width >= 640 and height >= 480,
            f"{display['output']} is too small to render at {scale_percent}% and prove a restored scale",
            "restore the pinned virtio-gpu geometry, which is far above the scaling floor",
            "journalctl -t seeddesk -o cat | grep output_connected",
        )
        arranged.append(
            {
                "name": display["output"],
                "enabled": True,
                "x": x,
                "y": 0,
                "mode": {"width": int(display["width"]), "height": int(display["height"]), "refresh_mhz": int(display["refresh_mhz"])},
                "scale_percent": scale_percent,
                "primary": index == 0,
            }
        )
        x += width
    store = json.dumps({"schema": DESKTOP_STORE_SCHEMA, "displays": arranged, "generation": {"hidden_bars": []}})
    guest.ssh(f"printf %s {shlex.quote(store)} | tee {DESKTOP_STATE_PATH} > /dev/null && chmod 600 {DESKTOP_STATE_PATH}")

    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    send_pointer_motion(guest, 200, -200)
    # Wait for both all restored connectors and `restored_session_laid_out` with `requested:true`;
    # the layout record arrives ~1ms after the last connector, so stopping earlier reads the
    # previous session's `requested:false`.
    journal, _ = wait_for_journal(
        guest,
        "",
        lambda log: len([display for display in connected_displays(log) if display["restored"]])
        == len(displays)
        and restored_session_laid_out(log),
        ACTION_OUTCOME_TIMEOUT,
    )
    restored = [display for display in connected_displays(journal) if display["restored"]]
    require(
        len(restored) == len(displays),
        f"only {len(restored)} of {len(displays)} displays came up out of the durable store",
        "inspect stored_display_arrangement and the store the broker loaded",
        "journalctl -t seeddesk -o cat | grep -e output_connected -e desktop_store",
    )
    require(
        restored_layout_was_requested(journal),
        "the arranged layout was not the one the desktop came up with",
        "inspect requested_layout and validate_display_configuration against the live inventory",
        "journalctl -t seeddesk -o cat | grep output_layout_changed",
    )
    arranged_frame = settle_frame_or_evidence(
        guest,
        "displays-arranged",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2)
        > unarranged_bar * 1.35,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    arranged_bar = ppm_color_count(arranged_frame, MENU_BAR_COLOR, tolerance=2)
    # One logical bar height covers `scale_percent` percent as many scanout
    # rows, so the bar itself measures the render scale that came back.
    require(
        arranged_bar > unarranged_bar * 1.35,
        f"the restored render scale did not reach the scanout: bar was {unarranged_bar} pixels and is {arranged_bar}",
        "inspect the render scale seeded into SurfaceRuntime and the logical output size",
        f"open {unarranged} and {arranged_frame}",
    )
    # Sample each scaled display's bar labels to a deadline: the detail ladder sheds art per display
    # (never across combined screens), and displays present independently—display 2 can still show
    # bare background ~2s after display 1 settles.
    def bar_labels(frame: Path) -> int:
        width, _, _ = ppm_image(frame)
        return bar_strip_color_pixels(frame, SHELL_TEXT_COLOR, width, 0)

    for screen, name, device in [
        ("first", "displays-arranged-labelled", None),
        ("second", "displays-arranged-second", SECOND_DISPLAY_DEVICE),
    ]:
        frame = settle_frame_or_evidence(
            guest,
            name,
            lambda frame: bar_labels(frame) > 40,
            deadline_seconds=ACTION_OUTCOME_TIMEOUT,
            device=device,
        )
        labelled = bar_labels(frame)
        require(
            labelled > 40,
            f"the {screen} display's bar drew {labelled} label pixels on a two-screen desktop",
            "measure the scene detail ladder against what one display draws, not against every display together",
            f"open {frame}",
        )
    kept = json.loads(guest.ssh(f"cat {DESKTOP_STATE_PATH}").stdout)
    require(
        kept["displays"] == arranged,
        "starting a session rewrote the arrangement it was handed",
        "inspect where the broker records display configurations",
        f"cat {DESKTOP_STATE_PATH}",
    )
    verify_a_subsurface_inherits_its_parent_scale(guest, scale_percent)
    # Open SeedTerm from the menu so the scaled menu test below opens beside it; X11 device-pixel
    # sizing, fullscreen clicks, and menu placement on restored scaled displays are covered in
    # headless `x11_scaled.rs`.
    launch_seedterm_from_desktop_menu(guest)
    journal, launched = wait_for_journal(
        guest,
        journal,
        lambda log: bool(recorded_x_device_scales(log))
        and re.search(
            rf'"event":"application_mapped"[^\n]*'
            rf'"application_id":"{SEEDTERM_APPLICATION_ID}"',
            log,
        )
        is not None,
        25.0,
    )
    require(
        launched,
        "the terminal did not come up with an X server on the arranged desktop",
        "start one X server per launch for every application that declares an X display",
        "journalctl -t seeddesk -o cat | grep -e application_mapped -e xwayland",
    )
    require(
        await_terminal_shell(guest, "seeddeskarranged"),
        "the terminal on the arranged desktop never ran what was typed at it",
        "focus a window the moment it is mapped, and route the keyboard to it",
        "journalctl -t seeddesk -o cat | grep -e application_mapped -e keyboard",
    )
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    journal = verify_a_menu_hears_the_display_it_is_drawn_on(guest, journal, scale_percent)
    # Last, because it deliberately leaves a session with no X server standing:
    # every check that needs one has run, and the orderly stop below ends the
    # session either way.
    verify_an_unusable_managed_x_server_refuses_x11(guest)
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")

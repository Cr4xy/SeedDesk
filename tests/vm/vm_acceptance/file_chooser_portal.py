from __future__ import annotations

from . import account_locations as locations

import contextlib
import re
import shlex
import time
from typing import TYPE_CHECKING
import uuid

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .configuration import PORTAL_SURFACE_RETIREMENT_SECONDS, X_CLIENT_INPUT_EVENT_SECONDS
from .core import require
from .causal_wait import await_condition, observe_action
from .journal import (
    journal_event_count,
    journal_events,
    journal_snapshot,
    wait_for_journal,
)
from .keyboard import await_routed_input_answered, press_key, walk_switcher_to
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    move_mouse_relative,
    place_pointer_with_relative_mouse,
)

from .portals import await_portal_client
from .terminal import submit_terminal_command
from .visual import await_window_drawn_unshaded
from .shell_session import private_launch_runtime
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    SEEDTERM_PROCESS_PATTERN,
)
import atomic_file
import private_directories


def xev_pointer_events(events):
    return [
        (kind, int(x), int(y))
        for kind, x, y in re.findall(
            r"(EnterNotify|LeaveNotify|MotionNotify) event,[^\n]*\n"
            r"\s+root[^\n]*root:\((-?\d+),(-?\d+)\)",
            events,
        )
    ]


def observe_pointer_excursion(guest, nonmodal_log, excursion, *, point, bounds):
    """
    Observe each boundary crossing before continuing so a busy broker cannot coalesce the excursion
    (evdev ack only proves queuing).
    Count both from before either motion because X11 may batch Leave+Enter with one timestamp,
    causing a post-Leave baseline to miss Enter and time out.
    """
    def observe_events():
        events = guest.ssh(f"cat {shlex.quote(nonmodal_log)}").stdout
        atomic_file.write_text(guest.work / "file-chooser-nonmodal-input.txt", events)
        return events

    # Require a fresh client receipt at the target point before arming crossings: the corner walk is
    # async, so an immediate departure can overtake or coalesce with a still-pending arrival.
    previous_positions = len(xev_pointer_events(observe_events()))
    place_pointer_with_relative_mouse(guest, point, bounds)

    def parent_received_position(events):
        positions = xev_pointer_events(events)
        return (
            len(positions) > previous_positions
            and positions[-1][0] != "LeaveNotify"
            and positions[-1][1:] == point
        )

    before = await_condition(
        observe_events, parent_received_position,
        boundary="the non-modal parent receiving the initial pointer position",
        seconds=X_CLIENT_INPUT_EVENT_SECONDS,
    )
    atomic_file.write_text(guest.work / "file-chooser-nonmodal-positioned.txt", before)
    guest.hmp(f"screendump {guest.work / 'file-chooser-nonmodal-positioned.ppm'}")
    previous_crossings = {name: before.count(name) for _, name in excursion}
    for delta, event in excursion:
        def move():
            move_mouse_relative(guest, delta, 0, maximum_step=abs(delta), settle=0)
            if event == "LeaveNotify":
                guest.hmp(f"screendump {guest.work / 'file-chooser-after-departure.ppm'}")

        observe_action(
            lambda: previous_crossings[event],
            move,
            lambda previous: await_condition(
                observe_events, lambda events: events.count(event) > previous,
                boundary=f"the non-modal parent did not receive {event} during the click probe",
                seconds=X_CLIENT_INPUT_EVENT_SECONDS,
            ),
        )


def verify_application_file_chooser_portal(
    guest: Guest, desktop_uid: str, address: str
) -> None:
    # Ordinary responses, choices, SaveFiles, withdrawal and lock revocation
    # run over the real private bus in headless/file_chooser.rs. This boundary
    # retains the real X11 parent and the document portal's FUSE grant.
    root = "/home/seedtest/seeddesk-file-chooser-vm"
    parent_folder = f"{root}/parent"
    sandbox_folder = f"{root}/sandbox-host"
    guest.ssh(
        f"rm -rf {shlex.quote(root)}; "
        f"{private_directories.private_directory_command(shlex.quote(parent_folder), shlex.quote(sandbox_folder))}; "
        f"printf parent > {shlex.quote(parent_folder + '/inside.txt')}; "  # atomic-write: exempt read only by the choosers opened after this setup command returned
        f"printf sandboxed > {shlex.quote(sandbox_folder + '/secret.txt')}; "  # atomic-write: exempt read only by the sandboxed chooser opened after this setup command returned
        f"chown -R seedtest:seedtest {shlex.quote(root)}"
    )

    # SeedDesk draws no chooser of its own: every one of these requests opens a
    # File Explorer window to put the question in, so the window's own arrival
    # and departure are what each stage waits on.
    chooser_app = "file-explorer"
    focus_record = '"event":"keyboard_focus_changed"'

    def chooser_windows(journal: str) -> tuple[int, int]:
        """Count mapped chooser windows and exited chooser processes; track process exit rather than
        unmap because a withdrawn request can retire a launch before any window maps.
        """
        return (
            journal_event_count(journal, "application_mapped", application_id=chooser_app),
            journal_event_count(
                journal, "application_process_exited", application_id=chooser_app
            ),
        )

    def await_chooser_window(name: str, client: dict[str, str], journal: str) -> dict:
        mapped_before, _ = chooser_windows(journal)
        focus_before = journal.count(focus_record)
        journal, opened = wait_for_journal(
            guest,
            journal,
            lambda log: chooser_windows(log)[0] > mapped_before
            and log.count(focus_record) > focus_before,
            ACTION_OUTCOME_TIMEOUT,
        )
        require(
            opened,
            f"the {name} FileChooser request opened no window to put the question in",
            "launch File Explorer for every pending file request and give it the keyboard",
            f"cat {client['state']}; journalctl -t seeddesk -o cat",
        )
        mapped = [
            record
            for record in journal_events(journal, "application_mapped")
            if record.get("application_id") == chooser_app
        ][-1]
        return mapped

    def start_parented() -> tuple[dict[str, str], str, str]:
        state_path = (
            f"/run/user/{desktop_uid}/seeddesk-portal-vm-"
            f"{uuid.uuid4().hex}.json"
        )
        marker = f"{state_path}.started"
        info_path = f"{state_path}.xwininfo"
        current_info = f"{info_path}.current"
        geometry_request = f"{state_path}.geometry-request"
        xev_log = f"{state_path}.xev"
        done_path = f"{state_path}.done"
        stop_path = f"{state_path}.stop"
        script_path = "/home/seedtest/portal-parent-modal.sh"
        # The terminal submission owns one launch. The marker is this child's
        # business readiness; its claim and shell completion are separate.
        script = f"""#!/bin/sh
set -eu
mkdir -- {shlex.quote(marker)}
rm -f {shlex.quote(state_path)} {shlex.quote(info_path)} {shlex.quote(current_info)} {shlex.quote(xev_log)} {shlex.quote(done_path)} {shlex.quote(stop_path)}
mkfifo -m 600 -- {shlex.quote(geometry_request)}
# Line-buffered, because the checks below decide what the parent received by
# polling this file. Redirected to a file, xev's stdout is a 4096-byte block,
# so a crossing it has already written stays invisible until enough later
# events push the block out.
stdbuf -oL xev -name SeedDeskPortalParentmodal -geometry 1400x900+40+20 >{shlex.quote(xev_log)} 2>&1 & # atomic-write: exempt xev's own live log, polled for the events it has written so far
parent=$!
trap 'kill "$parent" 2>/dev/null || true' EXIT
# The parent's own settled position ends this wait, or the harness's stop
# when it has given up on the chooser; the harness owns the bound. A count of
# looks here once ended the wait on a loaded guest while the harness was still
# within its own budget, and left it waiting for a chooser nothing would open.
settled=none
while ! test -e {shlex.quote(stop_path)}; do
    if xwininfo -name SeedDeskPortalParentmodal >{shlex.quote(info_path)}.new 2>/dev/null \
        && grep -q "Map State: IsViewable" {shlex.quote(info_path)}.new; then
        current=$(grep "Absolute upper-left" {shlex.quote(info_path)}.new | tr -d " ")
        if [ "$current" = "$settled" ]; then
            mv {shlex.quote(info_path)}.new {shlex.quote(info_path)}
            break
        fi
        settled=$current
    fi
    sleep 0.05
done
xid=$(sed -n 's/^xwininfo: Window id: 0x\\([0-9a-fA-F]*\\).*/\\1/p' {shlex.quote(info_path)})
test -n "$xid"
/opt/seeddesk/portal-client --address "$DBUS_SESSION_BUS_ADDRESS" --state {shlex.quote(state_path)} file-chooser --parent-window "x11:$xid" --current-folder {shlex.quote(parent_folder)} --expect-cancel >{shlex.quote(state_path + '.log')} 2>&1 & # atomic-write: exempt the client's captured output, a live log read only for diagnostics
client=$!
# Read the final placement on the parent's own private X server, only after
# the harness has observed the chooser mapping. The first snapshot above may
# precede the window manager's resize of the parent's requested geometry.
if IFS= read -r geometry_refresh < {shlex.quote(geometry_request)}; then
    xwininfo -id "0x$xid" > {shlex.quote(current_info)}.new
    mv {shlex.quote(current_info)}.new {shlex.quote(current_info)}
fi
rm -- {shlex.quote(geometry_request)}
wait "$client" || true
kill "$parent" 2>/dev/null || true
wait "$parent" 2>/dev/null || true
trap - EXIT
touch {shlex.quote(done_path)}
"""
        guest.ssh(
            f"printf %s {shlex.quote(script)} > {shlex.quote(script_path)}; "  # atomic-write: exempt the terminal runs this script only after this command returned
            f"chown seedtest:seedtest {shlex.quote(script_path)}; chmod 700 {shlex.quote(script_path)}"
        )
        guest.ssh(f"rm -f {shlex.quote(marker)}")
        journal = journal_snapshot(guest)
        started = submit_terminal_command(
            guest,
            f"sh {script_path} &",
            marker,
            seconds=20.0,
        )
        try:
            require(
                started,
                "the in-launch parent probe did not start",
                "export the X11 parent from the same broker-authenticated launch as the portal caller",
                f"cat {xev_log}; cat {info_path}",
            )
            client = {
                "state": state_path,
                "log": f"{state_path}.log",
                "geometry_request": geometry_request,
            }
            observer = getattr(type(guest), "observe_json_state", None)
            if callable(observer):
                observer(guest, state_path)
            await_portal_client(
                guest,
                client,
                lambda state: state.get("phase") == "picker",
                "the chooser with a same-launch X11 parent",
            )
        except BaseException:
            # The script's wait for its parent ends on this stop, not on a
            # count of its own. The stop is best effort: the failure that
            # brought it here is the one the case reports.
            with contextlib.suppress(Exception):
                guest.ssh(f"touch {shlex.quote(stop_path)}", check=False)
            raise
        return client, current_info, journal

    parented, parent_info, parented_journal = start_parented()
    mapped = await_chooser_window("parented", parented, parented_journal)
    # The script's first xwininfo identifies the parent's XID, but can precede
    # the window manager's size configure. Read its current geometry after
    # both windows mapped; the original requested size is not its placement.
    guest.ssh(
        f"printf '%s\\n' refresh > {shlex.quote(parented['geometry_request'])}"  # atomic-write: exempt request to the owned FIFO, not a persistent file
    )
    info = await_condition(
        lambda: guest.ssh(f"cat {shlex.quote(parent_info)}", check=False).stdout,
        bool,
        boundary="the parent launch's current X11 geometry",
        seconds=ACTION_OUTCOME_TIMEOUT,
    )
    atomic_file.write_text(guest.work / "file-chooser-parent-geometry.txt", info)
    geometry = {
        name: int(match.group(1))
        for name, pattern in {
            "x": r"Absolute upper-left X:\s+(-?\d+)",
            "y": r"Absolute upper-left Y:\s+(-?\d+)",
            "width": r"Width:\s+(\d+)",
            "height": r"Height:\s+(\d+)",
        }.items()
        if (match := re.search(pattern, info)) is not None
    }
    placed = {
        name: int(mapped[name])
        for name in ("x", "y", "width", "height")
        if str(mapped.get(name, "")).lstrip("-").isdigit()
    }
    require(
        len(geometry) == 4
        and len(placed) == 4
        and abs(
            (placed["x"] + placed["width"] // 2)
            - (geometry["x"] + geometry["width"] // 2)
        )
        <= 24
        and abs(
            (placed["y"] + placed["height"] // 2)
            - (geometry["y"] + geometry["height"] // 2)
        )
        <= 24,
        "the question was not put in front of the window that asked it: "
        f"window={placed!r}, parent={geometry!r}",
        "place the window putting a parented file question over its canonical parent",
        f"cat {parent_info}; journalctl -t seeddesk -o cat",
    )

    # Verify clicks on the still-visible parent window reach it rather than being swallowed by a
    # modal curtain holding input for an unrendered surface.
    exposed = (
        max(geometry["x"] + 24, 0),
        geometry["y"] + geometry["height"] // 2,
    )
    require(
        exposed[0] + 16 < placed["x"],
        "the parent probe left no point outside the window putting the question: "
        f"window={placed!r}, parent={geometry!r}",
        "keep one bounded parent region visible beside the chooser window",
        f"cat {parent_info}",
    )
    parent_log = f"{parented['state']}.xev"
    before_click = int(
        guest.ssh(
            f"grep -c 'ButtonPress' {shlex.quote(parent_log)} || true"
        ).stdout.strip()
        or "0"
    )
    outputs, pointer_bounds = guest_pointer_space(guest)
    # Enter the parent in one report and click immediately: guards against an unframed departure
    # relative delta surviving until re-entry and displacing the click.
    departure_delta = placed["x"] + 16 - exposed[0]
    observe_pointer_excursion(
        guest,
        parent_log,
        ((departure_delta, "LeaveNotify"), (-departure_delta, "EnterNotify")),
        point=desktop_point(outputs, 0, exposed),
        bounds=pointer_bounds,
    )
    click_left_after_guest_acknowledges(guest)
    after_click = before_click
    with bounded_wait(
        MarginKind.INPUT_TRANSITION,
        event_seconds(X_CLIENT_INPUT_EVENT_SECONDS, "the press reaching the window that asked"),
    ) as wait:
        while not wait.expired and after_click == before_click:
            after_click = int(
                guest.ssh(
                    f"grep -c 'ButtonPress' {shlex.quote(parent_log)} || true"
                ).stdout.strip()
                or "0"
            )
            if after_click == before_click:
                time.sleep(0.05)
        wait.matched = after_click > before_click
    # A miss may have spent what was left of the operation; the program's own
    # log is then its evidence, read outside it.
    with contextlib.nullcontext() if wait.matched else suspend_operation():
        evidence = guest.ssh(f"cat {shlex.quote(parent_log)}", check=False)
    atomic_file.write_text(guest.work / "file-chooser-parent-input.txt",
        evidence.stdout + evidence.stderr
    )
    require(
        after_click > before_click,
        "the desktop swallowed a pointer press meant for the window that asked",
        "keep physical input outside the chooser window with the program under it",
        f"cat {parent_log}; cat {parented['state']}",
    )

    # Clicking the parent moved keyboard focus to it; because the dialog sits in the parent's
    # switcher place, one walk away and back brings the dialog and keyboard focus back.
    question_window = int(mapped["window"])

    def keyboard_window() -> int | None:
        return next(
            (
                int(item["id"])
                for item in guest.observe_desktop().get("windows", [])
                if str(item.get("id", "")).lstrip("-").isdigit() and bool(item.get("focused"))
            ),
            None,
        )

    def question_has_the_keyboard() -> bool:
        return keyboard_window() == question_window

    await_routed_input_answered(guest, ACTION_OUTCOME_TIMEOUT)
    asking_window = keyboard_window()
    require(
        walk_switcher_to(
            guest,
            lambda: keyboard_window() not in (None, question_window, asking_window),
        ),
        "the switcher did not leave the program that asked the question",
        "keep the window that asked a file question in the ordinary switcher order",
        f"cat {parent_log}; cat {parented['state']}; journalctl -t seeddesk -o cat",
    )
    require(
        walk_switcher_to(guest, question_has_the_keyboard),
        "switching back to the program that asked did not bring its question out",
        "list a window putting a file question in the place of the window it asks for",
        f"cat {parent_log}; cat {parented['state']}; journalctl -t seeddesk -o cat",
    )
    # Getting the keyboard back, the dialog settles again before it takes it;
    # a frame from just before that settle began still shows it unshaded.
    await_window_drawn_unshaded(
        guest, question_window, "parented-chooser-settled", settles=True
    )

    press_key(guest, "esc")
    await_portal_client(
        guest,
        parented,
        lambda state: state.get("phase") == "cancelled",
        "the parented chooser cancellation",
    )
    await_condition(
        lambda: guest.ssh(f"test -e {shlex.quote(parented['state'] + '.done')}", check=False).returncode,
        lambda status: status == 0,
        boundary="the parent probe retiring its X11 window",
        seconds=PORTAL_SURFACE_RETIREMENT_SECONDS,
    )
    # The caller's completion marker and the chooser window's departure are
    # distinct boundaries. The next request must not race the previous one.
    parented_windows_before = chooser_windows(parented_journal)[1]
    _, parented_gone = wait_for_journal(
        guest,
        parented_journal,
        lambda log: chooser_windows(log)[1] > parented_windows_before,
        PORTAL_SURFACE_RETIREMENT_SECONDS,
    )
    require(
        parented_gone,
        "the cancelled parented question left its window standing",
        "close the chooser window when its request is cancelled",
        "journalctl -t seeddesk -o cat",
    )

    terminal_process = guest.ssh(
        f"pgrep -n -U seedtest -f {shlex.quote(SEEDTERM_PROCESS_PATTERN)}"
    ).stdout.strip()
    terminal_environment = guest.ssh(
        f"tr '\\0' '\\n' < /proc/{int(terminal_process)}/environ"
    ).stdout
    runtime_directory = next(
        (
            line.removeprefix("XDG_RUNTIME_DIR=")
            for line in terminal_environment.splitlines()
            if line.startswith("XDG_RUNTIME_DIR=")
        ),
        "",
    )
    require(
        private_launch_runtime(runtime_directory),
        f"the terminal launch has no private runtime for its document store: {runtime_directory!r}",
        "keep per-launch D-Bus services and document mounts in that launch's runtime directory",
        f"tr '\\0' '\\n' < /proc/{terminal_process}/environ",
    )
    documents_version = guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(address)} get-property "
        "org.freedesktop.portal.Documents /org/freedesktop/portal/documents "
        "org.freedesktop.portal.Documents version"
    )
    require(
        documents_version.stdout.split()[:1] == ["u"],
        f"the application's standard Documents service did not activate: {documents_version.stdout!r}",
        "activate xdg-document-portal on the same private bus before returning sandbox grants",
        "journalctl --user -u xdg-document-portal.service --no-pager",
    )
    mount_reply = guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(address)} call "
        "org.freedesktop.portal.Documents /org/freedesktop/portal/documents "
        "org.freedesktop.portal.Documents GetMountPoint"
    ).stdout.split()
    mount_bytes: list[int] = []
    if len(mount_reply) >= 2 and mount_reply[0] == "ay":
        try:
            byte_count = int(mount_reply[1])
            mount_bytes = [int(value) for value in mount_reply[2 : 2 + byte_count]]
        except ValueError:
            mount_bytes = []
    if mount_bytes and mount_bytes[-1] == 0:
        mount_bytes.pop()
    try:
        document_mount = bytes(mount_bytes).decode()
    except (UnicodeDecodeError, ValueError):
        document_mount = ""
    require(
        document_mount == f"{runtime_directory}/doc",
        f"the document portal exposed the wrong launch mount: {mount_reply!r}",
        "keep each Documents service and its FUSE mount inside the authenticated launch runtime",
        "for pid in $(pgrep -U seedtest -x xdg-document-portal); do "
        "echo $pid $(readlink /proc/$pid/ns/mnt); "
        "tr '\\0' '\\n' </proc/$pid/environ | grep -E '^(XDG_RUNTIME_DIR|DBUS_SESSION_BUS_ADDRESS)='; done",
    )
    document_owner_reply = guest.ssh(
        "sudo -u seedtest busctl "
        f"--address={shlex.quote(address)} call "
        "org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        "GetConnectionUnixProcessID s org.freedesktop.portal.Documents"
    ).stdout.split()
    document_process = (
        int(document_owner_reply[1])
        if len(document_owner_reply) == 2
        and document_owner_reply[0] == "u"
        and document_owner_reply[1].isdigit()
        else 0
    )
    require(
        document_process > 0,
        f"the document portal has no authenticated process: {document_owner_reply!r}",
        "retain the directly activated Documents service for the application's bus lifetime",
        "ps -U seedtest -o pid,ppid,args",
    )
    mounted = False
    with bounded_wait(MarginKind.GUEST_PATH,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the document portal's mount")) as wait:
        while not wait.expired:
            if guest.ssh(
                f"sudo nsenter -t {int(terminal_process)} -m -- "
                f"findmnt -rn -M {shlex.quote(document_mount)}",
                check=False,
            ).returncode == 0:
                mounted = True
                wait.matched = True
                break
            time.sleep(0.05)
    # A miss may have spent what was left of the operation; the diagnostics
    # are then its evidence, read outside it.
    with contextlib.nullcontext() if mounted else suspend_operation():
        mount_diagnostics = guest.ssh(
            f"echo terminal={int(terminal_process)}; "
            f"readlink /proc/{int(terminal_process)}/ns/mnt; "
            f"ps -o pid=,ppid=,args= -p {int(terminal_process)}; "
            f"echo documents={document_process}; "
            f"readlink /proc/{document_process}/ns/mnt; "
            f"ps -o pid=,ppid=,args= -p {document_process}; "
            f"tr '\\0' '\\n' </proc/{document_process}/environ | "
            "grep -E '^(XDG_RUNTIME_DIR|DBUS_SESSION_BUS_ADDRESS)='; "
            f"sudo nsenter -t {document_process} -m -- findmnt {shlex.quote(document_mount)}; "
            f"cat /run/user/{desktop_uid}/seeddesk/accepted-services/services/"
            "org.freedesktop.portal.Documents.service",
            check=False,
        ).stdout
    require(
        mounted,
        f"the document portal did not mount {document_mount} in the application namespace:\n{mount_diagnostics}",
        "mount the per-launch document store before serving sandbox results",
        f"sudo nsenter -t {terminal_process} -m -- findmnt -M {document_mount}; "
        "ps -U seedtest -o pid,args",
    )
    flatpak_info = f"{root}/flatpak-info"
    guest.ssh(
        f"printf '[Application]\\nname=org.seeddesk.PortalProbe\\n' > {shlex.quote(flatpak_info)}; "  # atomic-write: exempt bound into the sandbox only after this command returned
        f"chown seedtest:seedtest {shlex.quote(flatpak_info)}; chmod 600 {shlex.quote(flatpak_info)}"
    )
    sandbox_journal = journal_snapshot(guest)
    sandbox_state = (
        f"/run/user/{desktop_uid}/seeddesk-portal-vm-{uuid.uuid4().hex}.json"
    )
    sandbox_log = f"{sandbox_state}.log"
    sandbox_script = "/home/seedtest/seeddesk-file-chooser-sandbox.sh"
    sandbox_command = [
        "/usr/bin/bwrap",
        "--new-session",
        "--unshare-all",
        "--share-net",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/lib64",
        "/lib64",
        "--symlink",
        "usr/sbin",
        "/sbin",
        "--ro-bind",
        "/etc",
        "/etc",
        "--ro-bind",
        "/opt/seeddesk",
        "/opt/seeddesk",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--dir",
        "/run",
        "--dir",
        "/run/user",
        "--dir",
        f"/run/user/{desktop_uid}",
        "--bind",
        f"/run/user/{desktop_uid}",
        f"/run/user/{desktop_uid}",
        "--dir",
        locations.resolve("SPAWNER_RUNTIME_DIRECTORY"),
        "--dir",
        locations.resolve("SPAWNER_LAUNCH_DIRECTORY"),
        "--dir",
        runtime_directory.rsplit("/", 1)[0],
        "--dir",
        runtime_directory,
        "--dir",
        "/run/flatpak",
        "--ro-bind",
        document_mount,
        "/run/flatpak/doc",
        "--dir",
        "/home",
        "--dir",
        "/home/seedtest",
        "--dir",
        root,
        "--dir",
        sandbox_folder,
        "--ro-bind",
        flatpak_info,
        "/.flatpak-info",
        "--clearenv",
        "--setenv",
        "HOME",
        "/home/seedtest",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "XDG_RUNTIME_DIR",
        runtime_directory,
        "/opt/seeddesk/portal-client",
        "--address",
        address,
        "--state",
        sandbox_state,
        "file-chooser",
        "--current-folder",
        sandbox_folder,
        "--probe-path",
        f"{sandbox_folder}/secret.txt",
    ]
    invoked = " ".join(shlex.quote(part) for part in sandbox_command)
    # Separate shell submission completion from this child's startup marker;
    # bubblewrap and the D-Bus client may initialize after Bash returns.
    sandbox_started = f"{sandbox_state}.started"
    script = (
        "#!/bin/sh\n"
        f"touch {shlex.quote(sandbox_started)}\n"
        f"exec {invoked} >{shlex.quote(sandbox_log)} 2>&1\n"  # atomic-write: exempt the sandboxed client's captured output, a live log read only for diagnostics
    )
    guest.ssh(
        f"rm -f {shlex.quote(sandbox_started)}; "
        f"printf %s {shlex.quote(script)} > {shlex.quote(sandbox_script)}; "  # atomic-write: exempt the terminal runs this script only after this command returned
        f"chown seedtest:seedtest {shlex.quote(sandbox_script)}; "
        f"chmod 700 {shlex.quote(sandbox_script)}"
    )
    started = submit_terminal_command(
        guest,
        f"sh {sandbox_script} &",
        sandbox_started,
        seconds=20.0,
    )
    sandbox_start_diagnostics = guest.ssh(
        f"cat {shlex.quote(sandbox_log)}; "
        f"echo script; cat {shlex.quote(sandbox_script)}; "
        f"echo mounts; sudo nsenter -t {int(terminal_process)} -m -- "
        f"findmnt -M {shlex.quote(document_mount)}",
        check=False,
    ).stdout
    require(
        started,
        "the isolated FileChooser client did not start:\n"
        f"{sandbox_start_diagnostics}",
        "start the sandbox inside the authenticated application's mount namespace",
        f"cat {sandbox_log}; cat {sandbox_script}",
    )
    sandbox = {"state": sandbox_state, "log": sandbox_log}
    observer = getattr(type(guest), "observe_json_state", None)
    if callable(observer):
        observer(guest, sandbox_state)
    await_portal_client(
        guest,
        sandbox,
        lambda state: state.get("phase") == "picker",
        "a chooser requested from an isolated filesystem sandbox",
    )
    sandbox_window = await_chooser_window("sandbox", sandbox, sandbox_journal)
    # The dialog settles before it takes input. The first Return chooses the
    # highlighted file, the second answers with it.
    await_window_drawn_unshaded(
        guest, int(sandbox_window["window"]), "sandbox-chooser-settled"
    )
    press_key(guest, "ret")
    press_key(guest, "ret")
    sandboxed = await_portal_client(
        guest,
        sandbox,
        lambda state: state.get("phase") == "approved",
        "a readable document-store URI inside the sandbox",
    )
    require(
        sandboxed.get("probe_visible") is False
        and sandboxed.get("sandbox_paths") is True
        and sandboxed.get("readable") == [True]
        and sandboxed.get("writable") == [False]
        and sandboxed.get("contents") == ["73616e64626f786564"],
        f"the sandboxed chooser did not mediate access through Documents: {sandboxed!r}",
        "grant the selected object read-only to the authenticated sandbox and return its /run/flatpak/doc URI",
        f"cat {sandbox['state']}; findmnt {document_mount}",
    )

    # Restore the corner pointer position after crossing the primary display: later-phase windows
    # launch centered on the pointer.
    clamp_pointer_into_the_primary_corner(guest, settle=0.3)

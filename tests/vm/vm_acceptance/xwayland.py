from __future__ import annotations

from . import account_locations as locations

import base64
import contextlib
import json
from pathlib import Path
import re
import shlex
import time
from typing import TYPE_CHECKING
import uuid

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .causal_wait import await_condition
from .guest_recipes import selected_guest_recipe
from .guest_facts import discover_guest_executable
from .core import (
    require,
)
from .desktop_apps import (
    verify_the_desktop_application_environment,
)
from .failure_artifacts import retain_dnd_probe_evidence
from .journal import (
    journal_events,
    wait_for_guest_path,
    wait_for_journal,
)
from .keyboard import press_key, walk_switcher_to_unrequested_window
from .clipboard_payload import wayland_clipboard_png, x11_clipboard_png
from .media import (
    copy_one_screen,
    verify_active_window_recording_is_isolated_and_tracks_identity,
    x_clipboard,
)
from .mutator_process import mapped_window_rectangle
from .operation import event_seconds, operation_scope, suspend_operation
from .owned_process import OwnedProcessSource, launch_source
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    hold_left_after_guest_acknowledges,
    latest_wayland_socket,
    release_left_after_guest_acknowledges,
    steer_pointer,
)
from .application_notifications import verify_standard_application_notifications
from .shell_session import (
    private_launch_runtime,
    start_terminal_from_structured_desktop_entry,
    verify_two_x_servers_pair_their_own_surfaces,
)
from .terminal import (
    type_terminal_command,
    submit_terminal_command,
)
from .visual import (
    changed_pixels_above_the_bar,
    ppm_image,
    ppm_pixel,
    settle_frame,
    settle_frame_or_evidence,
    wears_border_bands,
    wears_color,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MENU_BAR_HEIGHT,
    SEEDTERM_APPLICATION_ID,
    SEEDTERM_PROCESS_PATTERN,
    WINDOW_TITLE_BAR_CLEAR_ROWS,
    WINDOW_TITLE_BAR_COLOR,
    WINDOW_TITLE_BAR_HEIGHT,
    WINDOW_TITLE_BUTTON_WIDTH,
)

def verify_x11_file_drag_and_drop(guest: Guest) -> None:
    """Drag a URI list from a Wayland client to an X11 window via the unprivileged XDND bridge
    (Xwayland translates windows/input/clipboard, never XDND). Drop target runs as an ordinary X
    client on the terminal's own server.
    """

    display = terminal_x_display(guest)
    require(
        re.fullmatch(r":\d+", display) is not None,
        f"no X server is running to drop anything on: {display!r}",
        "keep the terminal's own X server standing for the checks that follow it",
        "ps -C Xwayland -o pid,user,args",
    )

    socket_path = latest_wayland_socket(guest)
    state_root = "/tmp/seeddesk-xdnd-probe"
    source_state = f"{state_root}/source"
    target_state = f"{state_root}/target"
    # `Role::window_pixel` is wl_shm BGRA; screendumps read it as RGB.
    source_color = (180, 76, 48)
    # The X probe fills its window with this exact colour; see xdnd_probe.
    target_color = (0, 96, 208)
    guest.ssh(f"rm -rf {state_root}; mkdir -p {source_state} {target_state}")

    def await_marker(directory: str, name: str, seconds: float = 15.0) -> bool:
        return wait_for_guest_path(
            guest,
            f"{directory}/{name}",
            present=True,
            seconds=seconds,
            stop_path=f"{directory}/status",
            interval=0.05,
        )

    def quarter_colors(frame: Path) -> tuple[tuple[int, int, int], tuple[int, int, int]]:
        width, height, pixels = ppm_image(frame)
        y = (height - MENU_BAR_HEIGHT) // 2
        return (
            ppm_pixel(pixels, width, width // 4, y),
            ppm_pixel(pixels, width, width * 3 // 4, y),
        )

    button_held = False
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    mapped = journal.count('"event":"application_mapped"')
    try:
        guest.ssh(
            f"DISPLAY={display} setsid -f /opt/seeddesk/seeddesk-wayland-probe"
            f" --x-drop-target --state-directory {target_state}"
            f" </dev/null >{target_state}/probe.log 2>&1"  # atomic-write: exempt captured child output, read only as a diagnostic
        )
        journal, appeared = wait_for_journal(
            guest,
            journal,
            lambda log: log.count('"event":"application_mapped"') > mapped,
            20.0,
        )
        require(
            appeared and await_marker(target_state, "mapped"),
            "the X11 drop target never became a canonical window",
            "map the X client's window before a drag can be offered to it",
            f"cat {target_state}/probe.log; journalctl -t seeddesk -o cat",
        )
        # X windows opened over SSH are marked for attention rather than given keyboard focus per
        # focus policy; walk to it so the snap acts on that window instead of a pixel guess.
        walk_switcher_to_unrequested_window(guest)
        press_key(guest, "meta_l-right")
        arranged = settle_frame(
            guest,
            "x11-dnd-target-arranged",
            lambda frame: quarter_colors(frame)[1] == target_color,
        )
        require(
            quarter_colors(arranged)[1] == target_color,
            "the X11 drop target did not settle on the right half",
            "snap and draw the focused X11 window like any other canonical window",
            f"open {arranged}; journalctl -t seeddesk -o cat",
        )

        command = (
            f"env XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
            f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
            "/opt/seeddesk/seeddesk-wayland-probe "
            f"--dnd-role source --state-directory {source_state}"
        )
        guest.ssh(
            "sh -c " + shlex.quote(command) + f" > {source_state}/probe.log 2>&1 < /dev/null &"  # atomic-write: exempt captured child output, read only as a diagnostic
        )
        require(
            await_marker(source_state, "mapped"),
            "the Wayland drag source never mapped",
            "keep the source connected through its first xdg-shell configure and buffer commit",
            f"cat {source_state}/probe.log; journalctl -t seeddesk -o cat",
        )
        walk_switcher_to_unrequested_window(guest)
        press_key(guest, "meta_l-left")
        both = settle_frame(
            guest,
            "x11-dnd-arranged",
            lambda frame: quarter_colors(frame) == (source_color, target_color),
        )
        require(
            quarter_colors(both) == (source_color, target_color),
            "the Wayland drag source and the X11 drop target did not settle on opposite halves",
            "snap the focused source left while the X11 window keeps the right half",
            f"open {both}; journalctl -t seeddesk -o cat",
        )

        width, height, _ = ppm_image(both)
        work_height = height - MENU_BAR_HEIGHT
        screen = (0, 0, width - 1, height - 1)
        source_point = (width // 4, work_height // 2)
        target_point = (width * 3 // 4, work_height // 2)

        steer_pointer(guest, "x11-dnd-source", screen, source_point, tolerance=5)
        hold_left_after_guest_acknowledges(guest)
        button_held = True
        require(
            await_marker(source_state, "drag-started"),
            "the physical press on the source began no Wayland data-device drag",
            "route the source window's pointer serial into wl_data_device.start_drag",
            f"cat {source_state}/probe.log; journalctl -t seeddesk -o cat",
        )

        steer_pointer(guest, "x11-dnd-target", screen, target_point, tolerance=5)
        require(
            await_marker(target_state, "entered"),
            "the drag crossing onto the X11 window told that window nothing",
            "offer a live Wayland drag over an X server's window to that server's drag bridge",
            f"cat {target_state}/probe.log; journalctl -t seeddesk -o cat",
        )
        version = guest.ssh(f"cat {target_state}/entered").stdout.strip()
        require(
            version == "5",
            f"the X11 window was offered the drag at protocol version {version!r}",
            "meet an X client at the newest drag protocol version both sides speak",
            f"cat {target_state}/entered",
        )
        wanted = guest.ssh(f"cat {target_state}/wanted").stdout.strip()
        require(
            wanted == "1",
            "the X11 window was offered a drag carrying nothing it takes",
            "name every type the Wayland source offered in the drag the X window is told about",
            f"cat {target_state}/wanted; journalctl -t seeddesk -o cat | grep x_drag",
        )

        release_left_after_guest_acknowledges(guest)
        button_held = False
        # Asked before the X client's own record of the drop, because the two
        # answer different questions: whether the desktop accepted the drop at
        # all, and whether it reached the window standing under it.
        require(
            await_marker(source_state, "drop-performed"),
            "the desktop refused the drop over the X11 window",
            "carry the X window's acceptance back to the drag as an accepted type and action",
            f"cat {source_state}/probe.log; journalctl -t seeddesk -o cat | grep x_drag",
        )
        require(
            await_marker(target_state, "dropped"),
            "letting go over the X11 window dropped nothing on it",
            "translate a validated Wayland drop into the X drop the window is waiting for",
            f"cat {target_state}/probe.log; journalctl -t seeddesk -o cat",
        )
        require(
            await_marker(target_state, "received"),
            "the X11 window that took the drop was never given what the drag carried",
            "serve the X selection transfer out of the Wayland source's own pipe",
            f"cat {source_state}/probe.log; cat {target_state}/probe.log; "
            "journalctl -t seeddesk -o cat",
        )
        # Read as bytes rather than as text: the payload ends in a carriage
        # return and a newline, and what has to be proved is that every byte of
        # it survived a Wayland pipe, a bridge, and an X property.
        received = guest.ssh(f"base64 -w0 {target_state}/received").stdout.strip()
        expected = base64.b64encode(b"file:///tmp/seeddesk-dnd%20payload.txt\r\n").decode()
        require(
            received == expected,
            f"the X11 window received {received!r} instead of the exact URI list {expected!r}",
            "forward the drag's bytes into the X property without interpreting or truncating them",
            f"od -c {target_state}/received",
        )
        require(
            await_marker(source_state, "finished"),
            "the Wayland source was never told the X11 drop finished",
            "finish the data offer once the X client reports the transfer complete",
            f"cat {source_state}/probe.log; ls -l {target_state}",
        )
        journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
        for event in ('"event":"x_drag_bridge_started"', '"event":"x_drag_bridge_attached"'):
            require(
                event in journal,
                f"the desktop recorded no {event} for the server it dropped onto",
                "start one drag bridge per X server when a drag begins and adopt its surface",
                "journalctl -t seeddesk -o cat | grep x_drag_bridge",
            )
    finally:
        retain_dnd_probe_evidence(guest, source_state, "x11-dnd-source")
        retain_dnd_probe_evidence(guest, target_state, "x11-dnd-target")
        if button_held:
            release_left_after_guest_acknowledges(guest)
        guest.ssh(
            "pkill -u seedtest -f " + shlex.quote("seeddesk-wayland-probe --x-drop-target"),
            check=False,
        )
        guest.ssh(
            "pkill -u seedtest -f " + shlex.quote("seeddesk-wayland-probe --dnd-role"),
            check=False,
        )

    # Restore the deterministic launch position the checks that follow expect,
    # and give both probe windows time to unmap after their processes end.
    clamp_pointer_into_the_primary_corner(guest)


def verify_the_x_window_manager_is_named_before_its_application_starts(
    guest: Guest, display: str
) -> None:
    """Verify journal ordering (x_window_manager_named before app start): Chromium reads
    _NET_WM_NAME within milliseconds of connecting (while the unprivileged helper writes it) and
    permanently omits its title bar if missing, even though later checks still see the name.
    """
    number = display.lstrip(":")
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    named = re.search(
        rf'"event":"x_window_manager_named"[^\n]*"display_number":{number}(?![0-9])',
        journal,
    )
    require(
        named is not None,
        f"the broker never recorded naming the window manager of display {display}",
        "publish the generation's x_window_manager_name when the window manager attaches",
        "journalctl -t seeddesk -o cat | grep x_window_manager",
    )
    started = re.search(
        rf'"event":"application_process_started"[^\n]*"x_display":{number}(?![0-9])',
        journal,
    )
    require(
        started is not None,
        f"no application was recorded as started on display {display}",
        "record the display each application process was pointed at",
        "journalctl -t seeddesk -o cat | grep application_process_started",
    )
    require(
        named.start() < started.start(),
        f"the application on display {display} was started before its window manager was "
        "named, so a browser reads the old name and draws no title bar of its own",
        "hold an application declaring an X display until that server's window manager has "
        "said what it is, then start the process",
        "journalctl -t seeddesk -o cat"
        " | grep -e application_launch_held -e x_window_manager_named"
        " -e application_process_started",
    )


def verify_application_runtime_directory(guest: Guest, desktop_uid: str) -> None:
    """Verify each launch gets its own XDG_RUNTIME_DIR: sharing the login session's dir lets
    D-Bus-activated services (e.g. keyring) defer to another session's daemon without claiming their
    bus name, stalling app launch until activation timeout.
    """
    terminal_pid = int(guest.ssh(
        f"pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1"
    ).stdout.strip())
    terminal_root = f"/proc/{terminal_pid}/root"
    environment = guest.ssh(
        f"tr '\\0' '\\n' < /proc/{terminal_pid}/environ",
        check=False,
    ).stdout
    values = dict(
        line.split("=", 1) for line in environment.splitlines() if "=" in line
    )
    runtime = values.get("XDG_RUNTIME_DIR", "")
    require(
        private_launch_runtime(runtime),
        f"the terminal was given the runtime directory {runtime!r}, which is not its own",
        "give every application launch its own protected runtime directory",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )
    require(
        values.get("DISPLAY") == ":0",
        f"the terminal sees DISPLAY={values.get('DISPLAY')!r} instead of its own :0",
        "present every per-launch Xwayland as :0 through the session's :0 dispatcher",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'; "
        f"sudo nsenter -t $(pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1) -m "
        "ls -l /tmp/.X11-unix",
    )
    authority = values.get("XAUTHORITY", "")
    # XAUTHORITY names the launch's own empty authority file.
    authority_stats = guest.ssh(
        f"sudo stat -c '%U %a %s %d %i' {shlex.quote(terminal_root + authority)} "
        f"{shlex.quote(f'{terminal_root}{runtime}/Xauthority')}", check=False
    ).stdout.splitlines()
    require(
        len(authority_stats) == 2 and authority_stats[0] == authority_stats[1]
        and authority_stats[0].startswith("seedtest 600 0 "),
        f"the terminal's XAUTHORITY is {authority!r} with {authority_stats!r}, not an empty private file",
        "give each launch an empty authority file so host login cookies cannot follow its private :0",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'; "
        f"sudo stat {shlex.quote(terminal_root + authority)}",
    )
    listing = guest.ssh(f"sudo stat -Lc '%U %a' {shlex.quote(terminal_root + runtime)}", check=False)
    require(
        listing.stdout.strip() == "seedtest 700",
        f"the terminal's runtime directory is {listing.stdout.strip()!r}, not the desktop user's alone",
        "create each launch's runtime directory owned by the desktop user, mode 0700",
        (f"sudo stat -L {shlex.quote(terminal_root + runtime)}; ls -la {locations.resolve('SPAWNER_LAUNCH_DIRECTORY')}"),
    )
    # The sound server belongs to the machine rather than to this desktop, and
    # is the one thing moving off the login session's directory would take
    # away without naming it.
    require(
        values.get("PULSE_SERVER", "").endswith(f"/run/user/{desktop_uid}/pulse/native"),
        f"the terminal was given PULSE_SERVER={values.get('PULSE_SERVER')!r}, so it cannot reach the machine's sound server",
        "name the login session's sound server explicitly once an application no longer shares its runtime directory",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )
    # AppArmor resolves Unix socket paths against the binder's and connector's mount namespaces,
    # returning EACCES (even in complain mode) if bound outside the launch's namespace; verify
    # sockets share the launch's mount namespace.
    wayland_socket = values.get("WAYLAND_DISPLAY", "")
    wayland_path = wayland_socket if Path(wayland_socket).is_absolute() else f"{runtime}/{wayland_socket}"
    socket_stats = guest.ssh(
        f"sudo stat -c '%F %U %a %d %i' {shlex.quote(terminal_root + wayland_path)} "
        f"{shlex.quote(f'{terminal_root}{runtime}/wayland-0')}",
        check=False,
    ).stdout.splitlines()
    require(
        Path(wayland_socket).name == "wayland-0" and len(socket_stats) == 2
        and socket_stats[0] == socket_stats[1] and socket_stats[0].startswith("socket seedtest 600 "),
        f"the terminal was given WAYLAND_DISPLAY={wayland_socket!r} resolving to"
        f" {socket_stats!r}, which is not a socket of its own inside its own runtime"
        " directory",
        "bind a Wayland socket for each launch inside that launch's own mount namespace"
        " and name it the way every toolkit resolves it",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'; "
        f"sudo ls -l {shlex.quote(terminal_root + runtime)}",
    )
    # Joining a mount namespace resets cwd to /, and stdlib applies current_dir before pre-exec
    # closures; verify the launched terminal's cwd stays at the requested path instead of /.
    terminal_cwd = guest.ssh(
        f"sudo readlink /proc/$(pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/cwd",
        check=False,
    ).stdout.strip()
    require(
        terminal_cwd == "/home/seedtest",
        f"the terminal launch stands in {terminal_cwd!r} rather than the desktop user's home",
        "enter the launch's working directory again after joining its mount namespace",
        f"sudo readlink /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/cwd",
    )
    broker_namespace = guest.ssh(
        "sudo readlink /proc/$(pgrep -x seeddesk | head -1)/ns/mnt", check=False
    ).stdout.strip()
    # Each X server runs in its own mount namespace, while its Bubblewrap grandparent (launcher ->
    # sandbox init -> Xwayland) must stand in the broker's session namespace where listening sockets
    # are pre-bound.
    server_namespaces = guest.ssh(
        "for pid in $(pgrep -x Xwayland); do"
        " sandbox=$(ps -o ppid= -p $pid | tr -d ' ');"
        " launcher=$(ps -o ppid= -p $sandbox | tr -d ' ');"
        " sudo readlink /proc/$launcher/ns/mnt; done",
        check=False,
    ).stdout.split()
    require(
        bool(server_namespaces) and set(server_namespaces) == {broker_namespace},
        f"an X server was started outside the session view {broker_namespace!r}:"
        f" {server_namespaces!r}",
        "start each launch's X server sandbox from the session view the broker and every"
        " launch share, so the socket bound for it has a name the launch can resolve",
        "for pid in $(pgrep -x Xwayland); do ps -o ppid= -p $(ps -o ppid= -p $pid)"
        " | xargs -I{} sudo readlink /proc/{}/ns/mnt; done; "
        "sudo readlink /proc/$(pgrep -x seeddesk | head -1)/ns/mnt",
    )
    terminal_namespace = guest.ssh(
        f"sudo readlink /proc/$(pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/ns/mnt",
        check=False,
    ).stdout.strip()
    require(
        terminal_namespace in server_namespaces,
        f"the terminal stands in {terminal_namespace!r}, which is not where any of its"
        f" displays were bound: {server_namespaces!r}",
        "put a launch into the same mount namespace its own X server was started from",
        f"sudo readlink /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/ns/mnt; "
        "for pid in $(pgrep -x Xwayland); do sudo readlink /proc/$pid/ns/mnt; done",
    )



def running_xwayland_displays(guest: Guest) -> list[str]:
    """Host display numbers of running Xwaylands, oldest first. Apps see :0 inside separate mount
    namespaces, so only host args distinguish launches.
    """
    processes = guest.ssh(
        "ps -C Xwayland -o pid=,args= --sort=pid", check=False
    ).stdout
    return [f":{number}" for number in re.findall(r"\s:(\d+)(?:\s|$)", processes)]


def running_xwayland_servers(guest: Guest) -> dict[int, str]:
    """Running Xwaylands keyed by PID with host display number. Display numbers are reused
    immediately on exit (e.g. :0), so only PID distinguishes old from new servers.
    """
    processes = guest.ssh(
        "ps -C Xwayland -o pid=,args= --sort=pid", check=False
    ).stdout
    servers = {}
    for line in processes.splitlines():
        match = re.match(r"\s*(\d+)\s.*\s:(\d+)(?:\s|$)", line)
        if match:
            servers[int(match[1])] = f":{match[2]}"
    return servers


def xwayland_servers_started_since(guest: Guest, before: dict[int, str]) -> dict[int, str]:
    return {pid: display for pid, display in running_xwayland_servers(guest).items()
            if pid not in before}


def terminal_x_display(guest: Guest) -> str:
    displays = running_xwayland_displays(guest)
    return displays[0] if displays else ""


X11_WINDOW_CONFIGURED = (
    r'"event":"application_configured"[^\n]*"display_server":"xwayland"'
)

class ForegroundXLogo:
    """One childless xlogo in the original terminal's foreground; command admission, live child
    custody, X window mapping, and reaping are tracked independently.
    """

    def __init__(self, guest, bridge, terminal):
        self._guest, self._bridge, self._terminal = guest, bridge, terminal
        self._shell = bridge.terminal_custody_record(terminal).receipt.shell
        self._nonce = uuid.uuid4().hex
        prefix = "/home/seedtest/.seeddesk-xlogo-" + self._nonce
        self._script = prefix + ".py"
        self._class = "seeddesk-xlogo-" + self._nonce + ".XLogo"
        self._owner_path, self._release_path = prefix + ".owner", prefix + ".release"
        self._process = OwnedProcessSource(
            guest, terminal.instance, self._nonce, self._owner_path, self._release_path,
            foreground_shell=self._shell)
        self._attempted = self._dispatched = self._closing = self._finishing = False
        self._pending = self._display = self._window = None

    def _read_window(self):
        result = self._guest.ssh(f"DISPLAY={shlex.quote(self._display)} wmctrl -lx")
        matches = []
        for line in result.stdout.splitlines():
            fields = line.split(maxsplit=4)
            if len(fields) < 4 or fields[2] != self._class:
                continue
            if not re.fullmatch(r"0x[0-9a-fA-F]{1,8}", fields[0]) or int(fields[0], 16) == 0:
                raise RuntimeError("the owned X logo published an invalid X window")
            matches.append(int(fields[0], 16))
        if len(matches) > 1:
            raise RuntimeError("the owned X logo resource names more than one X window")
        return matches[0] if matches else None

    def start(self, display, *, deadline):
        if self._attempted:
            raise RuntimeError("the foreground X logo launch was already attempted")
        self._attempted = True
        if re.fullmatch(r":\d+", display) is None:
            raise ValueError("the foreground X logo requires its terminal's private X display")
        self._display = display
        with operation_scope(deadline, guest=self._guest) as bound:
            if self._read_window() is not None:
                raise RuntimeError("the new X logo allocation already names a window")
            source = launch_source(
                ("/usr/bin/xlogo", "-geometry", "320x320", "-name", self._class.split(".")[0],
                 "-title", "xlogo"),
                self._nonce, self._owner_path, self._release_path,
                seconds=bound.remaining, foreground_shell=self._shell)
            stage = "import os,sys; fd=os.open(sys.argv[1],os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600); " \
                    "stream=os.fdopen(fd,'w'); stream.write(sys.argv[2]); stream.close()"
            self._guest.ssh("python3 -c " + shlex.quote(stage) + " "
                            + shlex.quote(self._script) + " " + shlex.quote(source))
            # No command can be replayed after this point, including a lost
            # STARTED reply before the held child publishes its first record.
            self._dispatched = True
            self._pending = self._bridge.submit_terminal_pending(
                self._terminal, "/usr/bin/python3 " + shlex.quote(self._script), deadline=bound)
            self._process.await_owner(bound)
            self._process.release(bound)

    def await_window(self, *, deadline):
        if self._pending is None or self._window is not None:
            raise RuntimeError("the foreground X logo has no fresh window acquisition")
        with operation_scope(deadline, guest=self._guest) as bound:
            def observed():
                if self._process.status(bound) != "live":
                    raise RuntimeError("the original foreground X logo exited before its window")
                return self._read_window()

            self._window = await_condition(
                observed, lambda window: window is not None,
                boundary="the foreground X logo's own X window", seconds=bound.remaining)

    def close_after_tick(self, *, deadline):
        if self._window is None or self._closing:
            raise RuntimeError("the foreground X logo has no unconsumed close request")
        with operation_scope(deadline, guest=self._guest) as bound:
            if self._process.status(bound) != "live" or self._read_window() != self._window:
                raise RuntimeError("the original foreground X logo or its X window changed before close")
            self._closing = True
            request = dict(display=self._display, window=self._window, resource=self._class)
            self._guest.ssh("python3 -c " + shlex.quote(XLOGO_CLOSE_AFTER_TICK)
                            + " " + shlex.quote(json.dumps(request)))

    def finish(self, *, deadline):
        if self._pending is None or not self._closing or self._finishing:
            raise RuntimeError("the foreground X logo has no unconsumed completion")
        self._finishing = True
        with operation_scope(deadline, guest=self._guest) as bound:
            result = self._pending.finish(deadline=bound)
            self._process.await_foreground_reaped(bound)
            if (result.terminal != self._terminal or result.prompt.shell != self._shell
                    or result.prompt.ordinal != result.completion.prompt_ordinal + 1):
                raise RuntimeError("the X logo completion did not return to its original terminal prompt")
            if result.completion.status != 0:
                raise RuntimeError(f"the foreground X logo completed with status {result.completion.status}")

    def retire(self, *, deadline):
        # Before dispatch there can be only staged inert files. After dispatch,
        # missing first admission stays unresolved until owned outer teardown;
        # never invent a child identity or signal the shared interactive Bash.
        if self._dispatched:
            self._process.retire_foreground(deadline)


XLOGO_CLOSE_AFTER_TICK = r'''
import ctypes as C
import json, os, subprocess, sys, time
request = json.loads(sys.argv[1])
environment = dict(os.environ, DISPLAY=request["display"])
class MessageData(C.Union):
    _fields_ = [("bytes", C.c_char * 20), ("shorts", C.c_short * 10), ("longs", C.c_long * 5)]
class ClientMessage(C.Structure):
    _fields_ = [("type", C.c_int), ("serial", C.c_ulong), ("send_event", C.c_int),
               ("display", C.c_void_p), ("window", C.c_ulong), ("message_type", C.c_ulong),
               ("format", C.c_int), ("data", MessageData)]
class XEvent(C.Union):
    _fields_ = [("client", ClientMessage), ("padding", C.c_long * 24)]
x = C.CDLL("libX11.so.6")
x.XOpenDisplay.argtypes, x.XOpenDisplay.restype = [C.c_char_p], C.c_void_p
x.XInternAtom.argtypes, x.XInternAtom.restype = [C.c_void_p, C.c_char_p, C.c_int], C.c_ulong
x.XSendEvent.argtypes = [C.c_void_p, C.c_ulong, C.c_int, C.c_long, C.POINTER(XEvent)]
x.XSendEvent.restype = C.c_int
x.XSync.argtypes, x.XSync.restype = [C.c_void_p, C.c_int], C.c_int
x.XCloseDisplay.argtypes, x.XCloseDisplay.restype = [C.c_void_p], C.c_int
display = x.XOpenDisplay(request["display"].encode("ascii"))
if not display:
    raise RuntimeError("the original X logo display could not be opened for close")
try:
    protocols = x.XInternAtom(display, b"WM_PROTOCOLS", True)
    delete = x.XInternAtom(display, b"WM_DELETE_WINDOW", True)
    if not protocols or not delete:
        raise RuntimeError("the X logo display has no normal close protocol")
    event = XEvent()
    event.client.type, event.client.display = 33, display
    event.client.window, event.client.message_type = request["window"], protocols
    event.client.format, event.client.data.longs[0] = 32, delete
    now = time.time_ns()
    time.sleep((1010000000 - now % 1000000000) / 1000000000)
    rows = subprocess.run(["wmctrl", "-lx"], env=environment, check=True,
                          capture_output=True, text=True).stdout.splitlines()
    matches = [fields[0] for row in rows if len(fields := row.split(maxsplit=4)) >= 4
               and fields[2] == request["resource"]]
    if len(matches) != 1 or int(matches[0], 16) != request["window"]:
        raise RuntimeError("the retained X logo window changed at its close boundary")
    # The compositor does not implement EWMH _NET_CLOSE_WINDOW. Send the
    # client's own normal close protocol, as its window manager does, once.
    if x.XSendEvent(display, request["window"], False, 0, C.byref(event)) == 0:
        raise RuntimeError("the X logo normal close request could not be sent")
    x.XSync(display, False)
finally:
    x.XCloseDisplay(display)
'''


def await_terminal_shell(guest: Guest, marker: str) -> bool:
    """Wait for one completed command from the focused terminal's exact Bash (bound to shell birth
    and TTY); only the readiness envelope retries, never the command on late or lost completion.
    """
    path = f"/home/seedtest/{marker}"
    guest.ssh(f"rm -f -- {shlex.quote(path)}")
    return submit_terminal_command(
        guest, f"touch -- {shlex.quote(marker)}", path, seconds=ACTION_OUTCOME_TIMEOUT
    )


def start_xlogo_from_the_terminal(guest: Guest, *, foreground, display, deadline) -> tuple[str, bool]:
    """Run xlogo at a stated size from the focused terminal's shell (child held until birth/TTY/pgid
    match). Counts journal events instead of searching because one guest journal spans all test
    sessions.
    """
    baseline = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    mapped = baseline.count('"event":"application_mapped"')
    configured = len(re.findall(X11_WINDOW_CONFIGURED, baseline))
    foreground.start(display, deadline=deadline)
    journal, appeared = wait_for_journal(
        guest, baseline,
        lambda log: log.count('"event":"application_mapped"') > mapped
        and len(re.findall(X11_WINDOW_CONFIGURED, log)) > configured,
        deadline.remaining,
    )
    if appeared:
        foreground.await_window(deadline=deadline)
    return journal, appeared


# Session private /tmp (under a root-only unpredictable wrapper) and marker files comparing host
# /tmp (simulating another graphical login) vs launch /tmp.
SESSION_TEMPORARY_DIRECTORY = "/tmp/.seeddesk-session-*/tmp"
MACHINE_TEMPORARY_FILE = "seeddesk-machine-temporary-file"
LAUNCH_TEMPORARY_FILE = "seeddesk-launch-temporary-file"


def record_temporary_directory_of_focused_launch(
    guest: Guest, name: str, *, leave_a_file: bool
) -> list[str]:
    """Have the focused launch write what it sees as /tmp. Only a plain filename is typed (to avoid
    keyboard-layout slash issues); script and answer live in the shared home directory.
    """
    script = f"/home/seedtest/{name}"
    answer = f"{script}-answer"
    lines = ["#!/bin/sh"]
    if leave_a_file:
        lines.append(f"touch /tmp/{LAUNCH_TEMPORARY_FILE}")
    lines.append(f"ls -a /tmp > {answer}")  # atomic-write: exempt read after the script's completion receipt
    written = " ".join(shlex.quote(line) for line in lines)
    guest.ssh(
        f"rm -f {answer}; printf '%s\\n' {written} > {script} && chmod +x {script}"  # atomic-write: exempt run by a line typed only after this ssh returned
    )
    require(
        submit_terminal_command(guest, f"sh {name}", answer, seconds=20),
        "the focused terminal never wrote down what its launch sees as /tmp",
        "give every launch a temporary directory it can read and write",
        f"cat {script}; journalctl -t seeddesk -o cat",
    )
    return guest.ssh(f"cat {answer}").stdout.split()


def verify_one_temporary_directory_belongs_to_the_whole_session(
    wrote: list[str], read: list[str]
) -> None:
    """Two launches share one temporary directory, and it is not the machine's.

    A program that may already be running finds the copy of itself it should
    hand its command line to through a per-user name, and for a great many
    programs that name is a socket or a lock file in the temporary directory.
    Shared with every other login of the same user, the copy it finds is the
    one in another session: the launch hands over the document it was asked to
    open, exits reporting success, and this desktop shows nothing at all. So a
    file another login of this user just made must not be here.

    One directory for the session rather than one per launch is the other half
    of it, and each half fails without the other. A program that does
    rendezvous with an earlier launch of itself is then answered by one whose
    windows are on this screen, which is what a second launch does on every
    other desktop; and two programs of this desktop still exchange a file
    through the temporary directory, which is what people use it for. What one
    launch leaves behind is therefore what the next one finds.
    """
    for listing, whose in [(wrote, "second"), (read, "first")]:
        require(
            MACHINE_TEMPORARY_FILE not in listing,
            f"the {whose} terminal's launch found a file another login of the same"
            f" user left in the machine's temporary directory: {listing!r}",
            "show every launch the temporary directory this session owns, not the machine's",
            f"ls -a /tmp; sudo sh -c 'ls -a {SESSION_TEMPORARY_DIRECTORY}'",
        )
    require(
        LAUNCH_TEMPORARY_FILE in read,
        f"a launch of this session could not see the file another one made in"
        f" the temporary directory they share: {read!r}",
        "give the whole session one temporary directory instead of one for each launch",
        f"sudo sh -c 'ls -a {SESSION_TEMPORARY_DIRECTORY}'",
    )


def verify_a_hardcoded_x11_display_stays_with_its_launch(
    guest: Guest, journal: str, first: str, second: str
) -> str:
    """Prove a descendant hardcoding DISPLAY=:0 reaches its launch's private X server rather than
    escaping via the abstract X0 socket (tested using a foreign abstract X0 listener and root-window
    properties, avoiding window-map commit races and keyboard-layout punctuation).
    """
    property_name = "SEEDDESK_PRIVATE_X11_ROUTE"
    first_marker = "first-seeddesk-server"
    second_marker = "second-seeddesk-server"
    guest.ssh(
        f"DISPLAY={first} xprop -root -f {property_name} 8s"
        f" -set {property_name} {first_marker}"
        f" && DISPLAY={second} xprop -root -f {property_name} 8s"
        f" -set {property_name} {second_marker}"
    )

    probe_pid = "/home/seedtest/foreign-x11.pid"
    probe_ready = "/home/seedtest/foreign-x11.ready"
    probe_accepted = "/home/seedtest/foreign-x11.accepted"
    probe_log = "/home/seedtest/foreign-x11.log"
    probe = (
        "import os,pathlib,socket,time;"
        f"pid=pathlib.Path({probe_pid!r});"
        f"ready=pathlib.Path({probe_ready!r});"
        f"accepted=pathlib.Path({probe_accepted!r});"
        "server=socket.socket(socket.AF_UNIX);"
        "server.bind(chr(0)+'/tmp/.X11-unix/X0');"
        "server.listen(1);"
        "staged=pid.with_name(pid.name+'.partial');"
        "staged.write_text(str(os.getpid()));"
        "staged.replace(pid);"
        "ready.touch();"
        "connection,_=server.accept();"
        "accepted.touch();"
        "time.sleep(60)"
    )
    guest.ssh(
        f"rm -f {probe_pid} {probe_ready} {probe_accepted} {probe_log}; "
        f"setsid -f python3 -c {shlex.quote(probe)}"
        f" </dev/null >{probe_log} 2>&1"  # atomic-write: exempt captured child output, read only as a diagnostic
    )
    result = "/home/seedtest/hardcodedx11-result"
    try:
        with bounded_wait(MarginKind.GUEST_PATH,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the foreign X0 listener's readiness")) as wait:
            while not wait.expired:
                if guest.ssh(f"test -e {probe_ready}", check=False).returncode == 0:
                    wait.matched = True
                    break
                time.sleep(0.1)
        require(
            guest.ssh(f"test -e {probe_ready}", check=False).returncode == 0,
            "the foreign abstract X0 listener never became ready",
            "start a host-namespace abstract X listener before exercising the guarded client",
            f"cat {probe_log}; ps -U seedtest -u seedtest -o pid,args",
        )

        guest.ssh(
            "printf '%s\\n' '#!/bin/sh'"
            f" 'DISPLAY=:0 xprop -root -notype {property_name} > {result}'"
            " > /home/seedtest/hardcodedx11"  # atomic-write: exempt run by a line typed only after this ssh returned
            f" && chmod +x /home/seedtest/hardcodedx11 && rm -f {result}"
        )
        fallbacks = journal.count('"event":"application_x11_abstract_fallback"')
        type_terminal_command(guest, "sh hardcodedx11")
        journal, refused = wait_for_journal(
            guest,
            journal,
            lambda log: log.count('"event":"application_x11_abstract_fallback"')
            > fallbacks,
            15.0,
        )
        with bounded_wait(MarginKind.GUEST_FILE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the hardcoded client's result")) as wait:
            while not wait.expired:
                if guest.ssh(f"test -s {result}", check=False).returncode == 0:
                    wait.matched = True
                    break
                time.sleep(0.1)
        # A miss may have spent what was left of the operation; what the client
        # recorded and what the foreign listener accepted are then its
        # evidence, read outside it.
        with contextlib.nullcontext() if wait.matched else suspend_operation():
            routed = guest.ssh(f"cat {result}", check=False).stdout.strip()
            foreign_accepted = (
                guest.ssh(f"test -e {probe_accepted}", check=False).returncode == 0
            )
        require(
            refused
            and second_marker in routed
            and first_marker not in routed
            and not foreign_accepted,
            f"the client that hardcoded :0 recorded {routed!r}, abstract fallback={refused}, "
            f"and foreign abstract acceptance={foreign_accepted}",
            "make abstract X sockets fall back to the private filesystem view that presents "
            "this launch's Xwayland as :0",
            f"cat {result}; cat {probe_log}; "
            "journalctl -t seeddesk -o cat | grep application_x11_abstract_fallback",
        )
    finally:
        # Ending the foreign listener is cleanup: it runs outside the operation
        # a missed wait above may have spent.
        with suspend_operation():
            guest.ssh(
                f"if test -s {probe_pid}; then kill $(cat {probe_pid}) 2>/dev/null || true; fi; "
                f"rm -f {probe_pid} {probe_ready} {probe_accepted}",
                check=False,
            )

    guest.ssh(
        f"DISPLAY={first} xprop -root -remove {property_name}; "
        f"DISPLAY={second} xprop -root -remove {property_name}",
        check=False,
    )
    # Correlate the session guard's abstract-:0 refusal with the dispatcher's handoff event; the
    # handoff is logged before the server answers, so the wait only covers journal lag.
    def tied(log):
        fallbacks = [
            event
            for event in journal_events(log, "application_x11_abstract_fallback")
            if str(event.get("requested_display")) == "0"
            and str(event.get("presented_display")) == "0"
        ]
        routes = [
            event
            for event in journal_events(log, "x_dispatch_client_routed")
            if str(event.get("display_number")) == second[1:]
        ]
        return fallbacks, routes

    journal, _ = wait_for_journal(
        guest, journal, lambda log: all(tied(log)), 5.0
    )
    fallback_events, routed_events = tied(journal)
    require(
        bool(fallback_events) and bool(routed_events),
        f"no fallback record ties requested display 0 to the server at {second}:"
        f" {len(fallback_events)} refusal(s), {len(routed_events)} routed connection(s)",
        "record the refused abstract display in the session guard and the host display"
        " each :0 connection was given to in the dispatcher",
        "journalctl -t seeddesk -o cat | grep -e application_x11_abstract_fallback"
        " -e x_dispatch_client_routed",
    )
    return journal


def verify_nemo_is_absent(guest: Guest) -> None:
    recipe = selected_guest_recipe()
    fixture = recipe.external_file_manager
    absent = guest.ssh(
        f"test ! -e {shlex.quote(fixture.executable)} && ! ( {recipe.package_queries.listed(fixture.package)} )",
        check=False,
    )
    require(
        absent.returncode == 0,
        "the booted acceptance guest still has Nemo installed",
        "remove Nemo from the guest package contract and rebuild the sealed base image",
        recipe.package_queries.describe(fixture.package) + "; namei -l " + shlex.quote(fixture.executable),
    )


def verify_native_polkit_helper(guest: Guest, recipe) -> None:
    """Verify root privilege boundary for polkit-agent-helper: socket-activated recipes require a
    root-owned socket with a root peer; setuid recipes require original setuid/executable bits.
    """
    helper = discover_guest_executable(guest, recipe.executable_candidates["polkit-agent-helper"])
    result = guest.ssh(f"stat -c '%u %a' {shlex.quote(helper)}", check=False)
    helper_status = result.stdout.split()
    try:
        helper_mode = int(helper_status[1], 8) if len(helper_status) == 2 else 0
    except ValueError:
        helper_mode = 0
    require(
        result.returncode == 0
        and len(helper_status) == 2
        and helper_status[0] == "0"
        and helper_mode & recipe.polkit_helper_mode_bits == recipe.polkit_helper_mode_bits
        and helper_mode & 0o022 == 0,
        f"polkit's authentication helper lacks the recipe's root-owned executable mode: {helper_status!r}",
        f"reinstall {recipe.polkit_package} from the pinned guest snapshot",
        f"stat -c '%U %G %A %a %n' {shlex.quote(helper)}",
    )
    if recipe.polkit_agent_socket is not None:
        # This is the same root peer/parent trust boundary as host_software,
        # without sending any credentials to the helper. The SSH operation's
        # existing scenario deadline bounds the entire command.
        probe = """
import os, pathlib, socket, stat, struct, sys
path = pathlib.Path(sys.argv[1])
metadata = path.lstat()
if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != 0:
    raise RuntimeError('the declared polkit helper socket is not root-owned')
for parent in path.parents:
    metadata = parent.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
        raise RuntimeError('the polkit helper socket has an unprotected parent')
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
    connection.connect(os.fspath(path))
    pid, uid, gid = struct.unpack('3i', connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    print(uid)
"""
        result = guest.ssh(shlex.join(("python3", "-B", "-c", probe, recipe.polkit_agent_socket)), check=False)
        require(
            result.returncode == 0 and result.stdout == "0\n",
            f"polkit's declared socket-activated helper has no protected root peer: {result.stdout!r} {result.stderr!r}",
            f"restore {recipe.polkit_package}'s packaged helper socket and service",
            f"stat {shlex.quote(recipe.polkit_agent_socket)}; systemctl status polkit-agent-helper.socket",
        )


def verify_native_file_explorer_runtime(guest: Guest) -> None:
    """Runtime counterpart to the offline package-contract test (without Nemo): verifies
    pinned-snapshot package ownership, system-bus activation, and that privileged helpers run on
    system identities while the app stays an unprivileged D-Bus client.
    """
    verify_nemo_is_absent(guest)
    recipe = selected_guest_recipe()
    queries = recipe.package_queries
    for package, paths in recipe.file_explorer_artifacts.items():
        ownership = guest.ssh(
            "; ".join(
                queries.owner(path) for path in paths
            ),
            check=False,
        )
        expected = [queries.ownership_line(package, path) for path in paths]
        require(
            ownership.returncode == 0 and ownership.stdout.splitlines() == expected,
            f"the pinned guest does not map {package} to its native File Explorer "
            f"artifacts: {ownership.stdout!r} {ownership.stderr!r}",
            f"keep {package} directly declared and use the recipe paths it owns",
            "; ".join(queries.owner(path) for path in paths),
        )

    verify_native_polkit_helper(guest, recipe)

    for system_service in recipe.system_bus_services:
        unit, service, path, interface, process_user = (
            system_service.unit, system_service.service, system_service.path,
            system_service.interface, system_service.user,
        )
        activated = guest.ssh(
            "sudo busctl --system --no-pager introspect "
            f"{service} {path} {interface}",
            check=False,
        )
        actual_user = guest.ssh(
            f"pid=$(systemctl show --property=MainPID --value {unit}); "
            'test "$pid" -gt 1 && ps -o user= -p "$pid"',
            check=False,
        ).stdout.strip()
        require(
            activated.returncode == 0
            and guest.ssh(
                f"systemctl is-active --quiet {unit}", check=False
            ).returncode
            == 0
            and actual_user == process_user,
            f"{service} did not activate as {process_user}: "
            f"{activated.stdout!r} {activated.stderr!r}, user={actual_user!r}",
            f"keep {unit} as the system service behind {service}",
            f"systemctl status {unit}; busctl --system status {service}",
        )


def verify_the_desktop_login_session(guest: Guest, desktop_uid: str) -> None:
    """Prove SeedDesk (a system service driving its own seat) registers an active seat/VT logind
    session, places launched apps in its cgroup, and passes polkit checks while an SSH shell of the
    same user is refused.
    """
    identities = guest.ssh(
        "loginctl list-sessions --no-legend --no-pager | awk '{print $1}'", check=False
    ).stdout.split()
    recorded = {}
    for identity in identities:
        shown = guest.ssh(f"loginctl show-session {shlex.quote(identity)}", check=False)
        recorded[identity] = dict(
            line.split("=", 1) for line in shown.stdout.splitlines() if "=" in line
        )
    on_the_desktop_vt = {
        identity: properties
        for identity, properties in recorded.items()
        if properties.get("VTNr") == "9"
    }
    require(
        len(on_the_desktop_vt) == 1,
        f"the machine holds {len(on_the_desktop_vt)} sessions on the desktop's VT, not one: {recorded!r}",
        "register exactly one logind session for the desktop, on the VT the broker drives",
        "loginctl list-sessions; loginctl show-session <id>; "
        "journalctl -t seeddesk -o cat | grep login_session",
    )
    identity, session = next(iter(on_the_desktop_vt.items()))
    stated = {
        key: session.get(key)
        for key in (
            "Name",
            "User",
            "Seat",
            "Desktop",
            "Type",
            "Class",
            "Active",
            "Remote",
            "State",
        )
    }
    require(
        stated
        == {
            "Name": "seedtest",
            "User": desktop_uid,
            "Seat": "seat0",
            "Desktop": "SeedDesk",
            "Type": "wayland",
            "Class": "user",
            "Active": "yes",
            "Remote": "no",
            "State": "active",
        },
        f"the desktop's session is recorded as {stated!r}, which is not the seat's active local login",
        "ask for a user session of the desktop user on seat0 and the broker's VT, and keep the VT active",
        f"loginctl show-session {identity}; cat /sys/class/tty/tty0/active",
    )

    terminal = guest.ssh(
        f"pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1", check=False
    ).stdout.strip()
    require(
        terminal.isdigit(),
        f"no launched terminal to ask about: pgrep said {terminal!r}",
        "launch the terminal before proving what its session is",
        f"pgrep -au seedtest -f '{SEEDTERM_PROCESS_PATTERN}'",
    )
    membership = guest.ssh(f"cat /proc/{terminal}/cgroup", check=False).stdout.strip()
    require(
        f"/session-{identity}.scope" in membership,
        f"the terminal's control group is {membership!r}, which is not the desktop's session",
        "place every launch into the login session's control group before it execs",
        f"cat /proc/{terminal}/cgroup; loginctl session-status {identity}",
    )

    verify_native_file_explorer_runtime(guest)

    # Require pkcheck (a polkitd File Explorer contract artifact) so the session authorization check
    # fails explicitly if missing rather than silently passing.
    require(
        guest.ssh("command -v pkcheck", check=False).returncode == 0,
        "the guest has no pkcheck, so what the machine answers about a program cannot be read",
        f"add {selected_guest_recipe().polkit_package} to the guest recipe package set",
        "command -v pkcheck; " + selected_guest_recipe().package_queries.describe(selected_guest_recipe().polkit_package),
    )
    # Uses systemd's built-in org.freedesktop.login1.power-off action (granted to active seat
    # sessions, auth-gated otherwise) to test the machine's own policy.
    action = "org.freedesktop.login1.power-off"
    granted = guest.ssh(
        f"sudo pkcheck --action-id {action} --process {terminal}", check=False
    )
    require(
        granted.returncode == 0,
        f"the machine refuses the terminal {action}: "
        f"exit {granted.returncode}, {granted.stdout.strip()!r}, {granted.stderr.strip()!r}",
        "register the desktop's login session so its programs are the seat's active session",
        f"sudo pkcheck --action-id {action} --process {terminal}; "
        f"loginctl show-session {identity}; cat /proc/{terminal}/cgroup",
    )
    refused = guest.ssh(
        f"sudo pkcheck --action-id {action} --process $$", check=False
    )
    require(
        refused.returncode != 0,
        f"the machine grants {action} to a session that is not on the seat, "
        "so the same answer for the terminal proves nothing about its session",
        "leave the machine's own policy in place; nothing but an active local session may be granted this",
        f"sudo pkcheck --action-id {action} --process $$; loginctl list-sessions",
    )


def untitled_title_bar_samples(
    frame: Path, framed: tuple[int, int, int, int]
) -> list[tuple[int, int]]:
    frame_width, _, frame_pixels = ppm_image(frame)
    window_x, window_y, window_width, _ = framed
    clear_top, clear_bottom = WINDOW_TITLE_BAR_CLEAR_ROWS
    return [
        (column, row)
        for row in range(window_y + clear_top, window_y + clear_bottom)
        for column in range(window_x + 1, window_x + window_width - 1, 17)
        if not wears_color(
            ppm_pixel(frame_pixels, frame_width, column, row), WINDOW_TITLE_BAR_COLOR
        )
    ]


def x11_window_is_drawn_and_titled(
    before: Path, frame: Path, framed: tuple[int, int, int, int], window_pixels: int
) -> bool:
    """Return True once a frame shows both the X11 client and its desktop title bar; on a loaded
    host the surface can arrive one scene before the generation's decoration.
    """
    return (
        changed_pixels_above_the_bar(before, frame) > window_pixels
        and not untitled_title_bar_samples(frame, framed)
    )


def verify_x11_application(guest: Guest, *, foreground, deadline) -> None:
    """Launch an X11 app from the terminal and verify window lifecycle plus two non-visual security
    invariants: Xwayland runs as the desktop user (not root), and each launch gets an isolated
    DISPLAY so clients cannot snoop input/selections.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    require(
        '"event":"xwayland_started"' in journal,
        "launching the terminal started no X server for it",
        "start one Xwayland per launch of an application declaring an X display",
        "journalctl -t seeddesk -o cat",
    )
    journal, ready = wait_for_journal(
        guest, journal, lambda log: '"event":"xwayland_ready"' in log, 20.0
    )
    require(
        ready,
        "the X server started for the terminal never came up under the broker's window manager",
        "attach an X11 window manager to each server once it reports itself ready",
        "journalctl -t seeddesk -o cat",
    )
    desktop_uid = guest.ssh("id -u seedtest").stdout.strip()
    servers = guest.ssh("ps -C Xwayland -o uid=", check=False).stdout.split()
    if servers == [] or any(uid != desktop_uid for uid in servers):
        launcher = locations.expand("@ACTIVE_APPLICATIONS_DIRECTORY@/xwayland")
        servers = servers + [
            guest.ssh(
                f"ps -C Xwayland -o pid,ppid,ruid,euid,args; ls -l {launcher}; cat {launcher}/Xwayland",
                check=False,
            ).stdout
        ]
    require(
        servers != [] and all(uid == desktop_uid for uid in servers),
        f"the running X servers belong to uids {servers!r}, not to the desktop user {desktop_uid}",
        "drop to the desktop user before executing the X server, as every application does",
        "ps -C Xwayland -o pid,user,args",
    )
    display = terminal_x_display(guest)
    require(
        re.fullmatch(r":\d+", display) is not None,
        f"the terminal was given no X display of its own: {display!r}",
        "point each X-declaring application at the server started for that launch",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )
    verify_application_runtime_directory(guest, desktop_uid)
    verify_the_desktop_application_environment(guest, desktop_uid)
    verify_standard_application_notifications(guest, desktop_uid)
    verify_the_desktop_login_session(guest, desktop_uid)

    # Probe Xwayland reachability over SSH before typing in the terminal, since X connection errors
    # only go to stderr and won't show cleanly in terminal screenshots.
    reachable = guest.ssh(f"DISPLAY={display} xdpyinfo", check=False)
    require(
        reachable.returncode == 0,
        f"the X display {display} refuses a client of the desktop user: "
        f"{reachable.stdout.strip()!r} {reachable.stderr.strip()!r}",
        "bind the server's socket where an application resolves DISPLAY, owned by the desktop user",
        f"DISPLAY={display} xdpyinfo; ls -l /tmp/.X11-unix",
    )
    # WM name and cursor protocol details are covered in headless tests (xwayland.rs, x11_cursor.rs)
    # and window-control; this VM check proves the name is published before the app process starts.
    verify_the_x_window_manager_is_named_before_its_application_starts(guest, display)

    # xlogo renders a static still for pixel diffs, at an explicit size so the window is
    # unambiguously recognizable in screendumps.
    before = guest.work / "x11-before-client.ppm"
    guest.hmp(f"screendump {before}")
    # Park pointer (without clicking) on the first display before starting xlogo: unplaced windows
    # open on the pointer's screen, and avoiding clicks keeps terminal keyboard focus.
    frame_width, frame_height, _ = ppm_image(before)
    steer_pointer(
        guest,
        "x11-client-park-pointer",
        (0, 0, frame_width - 1, frame_height - 1),
        (frame_width // 2, frame_height // 2),
    )
    # Taken again with the pointer already where it will rest, so the only
    # thing between this frame and the one below is the client's own window.
    guest.hmp(f"screendump {before}")
    journal, appeared = start_xlogo_from_the_terminal(
        guest, foreground=foreground, display=display, deadline=deadline)
    if not appeared:
        # Gather missing-client evidence and terminal screenshot inside suspend_operation(), since
        # the timed-out wait may have exhausted the operation budget.
        missing = guest.work / "x11-client-missing.ppm"
        with suspend_operation():
            guest.hmp(f"screendump {missing}")
            started = guest.ssh("command -v xlogo; pgrep -a -x xlogo", check=False).stdout.strip()
        require(
            False,
            f"the X11 client started from the terminal never became a canonical window ({started!r})",
            "map every X11 window the broker's window manager is asked to show",
            f"open {missing}; journalctl -t seeddesk -o cat",
        )
    require(
        re.search(
            rf'"event":"application_configured"[^\n]*'
            rf'"application_id":"{SEEDTERM_APPLICATION_ID}"'
            r'[^\n]*"display_server":"xwayland"',
            journal,
        )
        is not None,
        "the X11 window is not recorded against the application whose server showed it",
        "give each X server's windows the identity of the application it was started for",
        "journalctl -t seeddesk -o cat",
    )
    # Device-pixel scaling is covered in headless tests (xwayland.rs, x11_scaled.rs); here we verify
    # a normal X11 client gets the generation's SSD title bar and right-hand control on the broker's
    # mapped rectangle.
    framed = mapped_window_rectangle(journal, SEEDTERM_APPLICATION_ID)
    require(
        framed is not None,
        "the journal records no mapped rectangle for the X11 window",
        "keep the mapped-window geometry in the broker's application_mapped record",
        "journalctl -t seeddesk -o cat",
    )
    window_x, window_y, window_width, window_height = framed
    require(
        0 <= window_x
        and 0 <= window_y
        and window_x + window_width <= frame_width
        and window_y + window_height <= frame_height,
        f"the X11 window's {window_width}x{window_height} rectangle at {window_x},{window_y} is "
        f"not inside the {frame_width}x{frame_height} display",
        "place every window inside the display it was mapped on",
        f"open {before}; journalctl -t seeddesk -o cat",
    )
    # A 320x320 window is >100k pixels; the 20000-pixel margin ignores typed terminal text and shell
    # job notices while catching the decorated client.
    window_pixels = 20000
    drawn = settle_frame_or_evidence(
        guest,
        "x11-client",
        lambda frame: x11_window_is_drawn_and_titled(before, frame, framed, window_pixels),
    )
    changed = changed_pixels_above_the_bar(before, drawn)
    require(
        changed > window_pixels,
        f"the X11 window changed only {changed} pixels, so it was never drawn",
        "render an Xwayland surface through the same window path as a Wayland one",
        f"open {before}; open {drawn}",
    )
    _, _, frame_pixels = ppm_image(drawn)
    # Unplaced, parentless X11 windows must open centered in the work area of the pointer's screen
    # (excluding MENU_BAR_HEIGHT), rather than defaulting to the corner.
    centered = (
        (frame_width - window_width) // 2,
        (frame_height - MENU_BAR_HEIGHT - window_height) // 2,
    )
    require(
        (window_x, window_y) == centered,
        f"the X11 window the terminal opened stands at {window_x},{window_y} rather than "
        f"at {centered}, in the middle of the {frame_width}x{frame_height} display's work area",
        "place every window a running program opens for itself, instead of leaving it on "
        "the rectangle the broker adopts an unplaced window at",
        f"open {drawn}; journalctl -t seeddesk -o cat",
    )
    _, clear_bottom = WINDOW_TITLE_BAR_CLEAR_ROWS
    bare = untitled_title_bar_samples(drawn, framed)
    require(
        not bare,
        f"the X11 window's {window_width}-wide rectangle at {window_x},{window_y} carries no "
        f"title bar: {len(bare)} sampled pixels are not the bar's own shade, first at "
        f"{bare[0] if bare else None}",
        "draw a title bar across every window whose client draws none",
        f"open {drawn}; journalctl -t seeddesk -o cat",
    )
    close_left = window_x + window_width - WINDOW_TITLE_BUTTON_WIDTH
    marked = any(
        not wears_color(
            ppm_pixel(frame_pixels, frame_width, column, row), WINDOW_TITLE_BAR_COLOR
        )
        for row in range(window_y + clear_bottom, window_y + WINDOW_TITLE_BAR_HEIGHT - 1)
        for column in range(close_left, window_x + window_width)
    )
    require(
        marked,
        f"the control box at column {close_left} of the X11 window's title bar is blank",
        "draw the minimize, maximize, and close marks on a title bar the desktop keeps room for",
        f"open {drawn}; journalctl -t seeddesk -o cat",
    )
    border_sides = ("above", "below", "left", "right")
    # Spawned xlogo awaits attention rather than stealing focus from the terminal; walk switcher to
    # focus it so we verify its focus border both appears and vanishes on close.
    walk_switcher_to_unrequested_window(guest)
    focused = settle_frame(
        guest,
        "x11-client-focused",
        lambda frame: wears_border_bands(frame, framed, border_sides),
    )
    require(
        wears_border_bands(focused, framed, border_sides),
        "the focused X11 window does not wear a complete border before it is closed",
        "compose the focus border around every focused floating window",
        f"open {focused}; journalctl -t seeddesk -o cat",
    )

    # Reuses the still xlogo for window-recording verification: stacks an occluding bright-green
    # window and moves the selected identity while ensuring the recording stays the black-and-white
    # X logo.
    verify_active_window_recording_is_isolated_and_tracks_identity(guest, display)
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout

    # Xwayland must outlive xlogo since the owning terminal still runs. Closing just after a
    # wall-clock tick (~1s before the next) ensures the first absent frame drops the focus border
    # immediately rather than via a tick redraw.
    unmapped = journal.count('"event":"application_unmapped"')
    terminal_display = int(display.removeprefix(":"))
    terminal_server_stopped = re.compile(
        rf'"event":"xwayland_stopped"[^\n]*'
        rf'"application_id":"{SEEDTERM_APPLICATION_ID}"[^\n]*'
        rf'"display_number":{terminal_display}(?![0-9])'
    )
    terminal_stops = len(terminal_server_stopped.findall(journal))
    foreground.close_after_tick(deadline=deadline)
    restored = settle_frame(
        guest,
        "x11-client-closed",
        lambda frame: changed_pixels_above_the_bar(drawn, frame) > window_pixels,
        interval=0.02,
    )
    removed = changed_pixels_above_the_bar(drawn, restored)
    require(
        removed > window_pixels,
        f"closing the X11 window changed only {removed} pixels, so it is still on screen",
        "stop drawing an X11 window once its client is gone",
        f"open {drawn}; open {restored}",
    )
    require(
        not any(
            wears_border_bands(restored, framed, (side,)) for side in border_sides
        ),
        "the closed X11 window's focus border survived the client into the next frame",
        "reconcile generation-owned window chrome in the same loop turn that removes a client window",
        f"open {drawn}; open {restored}; journalctl -t seeddesk -o cat",
    )
    journal, closed = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_unmapped"') > unmapped,
        15.0,
    )
    require(
        closed,
        "the destroyed X11 window stayed on the desktop",
        "drop a canonical window when its X11 window is unmapped or destroyed",
        "journalctl -t seeddesk -o cat",
    )
    require(
        len(terminal_server_stopped.findall(journal)) == terminal_stops,
        "the X server was stopped while the application it belongs to is still running",
        "stop an application's X server when that application ends, and not before",
        "journalctl -t seeddesk -o cat",
    )
    # Keep shell/child waits after the first absent-frame border assertion:
    # neither a resumed prompt nor eventual reaping can prove timely pixels.
    foreground.finish(deadline=deadline)

    # wl_keyboard focus alone can reach Xwayland without selecting an X11 window as input recipient;
    # verify key delivery across an EWMH fullscreen transition via a real X client's event log.
    input_log = "/home/seedtest/x11-keyboard-events.log"
    mapped = journal.count('"event":"application_mapped"')
    guest.ssh(
        f"rm -f {input_log}; DISPLAY={display} setsid -f"
        " stdbuf -oL xev -name SeedDeskInputProbe -event keyboard"
        f" </dev/null >{input_log} 2>&1"  # atomic-write: exempt live xev log, read after its key arrived
    )
    journal, input_window = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_mapped"') > mapped,
        15.0,
    )
    require(
        input_window,
        "the X11 keyboard probe never became a canonical window",
        "map the X11 input window before assigning keyboard focus to it",
        f"cat {input_log}; journalctl -t seeddesk -o cat | grep application_mapped",
    )

    fullscreen_requests = len(
        re.findall(r'"event":"window_state_requested"[^\n]*"Fullscreen"', journal)
    )
    requested = guest.ssh(
        f"DISPLAY={display} wmctrl -r SeedDeskInputProbe -b add,fullscreen",
        check=False,
    )
    require(
        requested.returncode == 0,
        f"wmctrl could not ask the X11 input window to go fullscreen: "
        f"{requested.stdout.strip()!r} {requested.stderr.strip()!r}",
        "send the EWMH fullscreen request to the mapped X11 window",
        f"DISPLAY={display} wmctrl -lx; DISPLAY={display} xprop -root _NET_SUPPORTED",
    )
    journal, fullscreen_requested = wait_for_journal(
        guest,
        journal,
        lambda log: len(
            re.findall(r'"event":"window_state_requested"[^\n]*"Fullscreen"', log)
        )
        > fullscreen_requests,
        15.0,
    )
    require(
        fullscreen_requested,
        "the X11 client's fullscreen request never reached the desktop generation",
        "translate the EWMH fullscreen request into the canonical window-state request",
        "journalctl -t seeddesk -o cat | grep window_state_requested",
    )
    state = None
    with bounded_wait(MarginKind.WINDOW_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the X11 window's fullscreen state")) as wait:
        while not wait.expired:
            state = guest.ssh(
                f"DISPLAY={display} xprop -name SeedDeskInputProbe _NET_WM_STATE",
                check=False,
            )
            if "_NET_WM_STATE_FULLSCREEN" in state.stdout:
                wait.matched = True
                break
            time.sleep(0.2)
    state_output = state.stdout if state is not None else ""
    state_error = state.stderr if state is not None else ""
    require(
        "_NET_WM_STATE_FULLSCREEN" in state_output,
        f"the X11 window was not granted fullscreen: "
        f"{state_output.strip()!r} {state_error.strip()!r}",
        "declare the generation's fullscreen decision back to the X11 client",
        f"DISPLAY={display} xprop -name SeedDeskInputProbe _NET_WM_STATE",
    )

    press_key(guest, "w")
    key_events = ""
    with bounded_wait(MarginKind.INPUT_TRANSITION,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the fullscreen X11 client's W key")) as wait:
        while not wait.expired:
            key_events = guest.ssh(f"cat {input_log}", check=False).stdout
            if "(keysym 0x77, w)" in key_events:
                wait.matched = True
                break
            time.sleep(0.2)
    require(
        "(keysym 0x77, w)" in key_events,
        "the focused fullscreen X11 client received no W key event",
        "focus the X11 window through the seat's X11 keyboard target so its server selects an input recipient",
        f"cat {input_log}; DISPLAY={display} xprop -name SeedDeskInputProbe _NET_WM_STATE",
    )

    unmapped = journal.count('"event":"application_unmapped"')
    guest.ssh("pkill -x xev", check=False)
    journal, input_window_closed = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_unmapped"') > unmapped,
        15.0,
    )
    require(
        input_window_closed,
        "the closed X11 keyboard probe stayed on the desktop",
        "drop the canonical window after its X11 client exits",
        "journalctl -t seeddesk -o cat | grep application_unmapped",
    )
    require(
        await_terminal_shell(guest, "seeddeskx11focusreturned"),
        "keyboard focus did not return to the terminal after its fullscreen X11 window closed",
        "restore the next canonical keyboard target after an X11 focus target disappears",
        "journalctl -t seeddesk -o cat | grep keyboard_focus",
    )


def terminal_x_displays(guest: Guest) -> list[str]:
    return running_xwayland_displays(guest)


def verify_two_terminal_runtime_directories(guest: Guest, journal: str, first: str, second: str, *, started_before: int, deadline) -> None:
    from .journal import journal_events
    from .operation import operation_scope

    launches = journal_events(journal, "application_process_started")[started_before:]
    processes = []
    for display in (first, second):
        matches = [record for record in launches
                   if record.get("application_id") == SEEDTERM_APPLICATION_ID
                   and str(record.get("x_display")) == display.removeprefix(":")
                   and str(record.get("pid", "")).isdigit() and int(record["pid"]) > 0]
        require(len(matches) == 1,
                f"display {display} has {len(matches)} positive terminal launch records",
                "retain one exact launcher process identity for each live terminal",
                "journalctl -t seeddesk -o cat | grep application_process_started")
        processes.append(int(matches[0]["pid"]))
    require(processes[0] != processes[1],
            f"both terminal launch records name the same process {processes[0]}",
            "give every terminal launch its own process",
            "journalctl -t seeddesk -o cat | grep application_process_started")
    directories = []
    with operation_scope(deadline, guest=guest):
        for pid in processes:
            environment = guest.ssh(f"tr '\\0' '\\n' < /proc/{pid}/environ").stdout
            values = dict(line.split("=", 1) for line in environment.splitlines() if "=" in line)
            runtime = values.get("XDG_RUNTIME_DIR", "")
            require(private_launch_runtime(runtime),
                    f"terminal process {pid} has no private launch runtime: {runtime!r}",
                    "give each terminal its own launch runtime directory",
                    f"cat /proc/{pid}/environ")
            # Resolve the path through this exact process's mount namespace
            # before comparing inodes: the text alone proves no directory.
            named = shlex.quote(f"/proc/{pid}/root{runtime}")
            identity = guest.ssh(f"sudo test -d {named} && sudo stat -Lc '%d %i' {named}").stdout.strip()
            require(re.fullmatch(r"[0-9]+ [0-9]+", identity) is not None,
                    f"terminal runtime {runtime!r} has no device/inode identity: {identity!r}",
                    "retain each live launch's runtime directory",
                    f"stat {named}")
            directories.append(identity)
    require(directories[0] != directories[1],
            f"the two terminal launches share runtime directory identity {directories[0]}",
            "allocate separate underlying runtime directories for each launch",
            f"cat /proc/{processes[0]}/environ; cat /proc/{processes[1]}/environ")


def verify_the_clipboard_crosses_display_servers(guest: Guest, *, started_before: int, deadline) -> None:
    """Cross-client X11/Wayland clipboard routing is covered in headless tests (x11_clipboard.rs);
    this VM check verifies a desktop-composed screen scanout copy reaches the first terminal's X11
    clipboard byte-for-byte, alongside launching a second isolated-X terminal.
    """
    displays = terminal_x_displays(guest)
    require(
        len(displays) == 1,
        f"the desktop is running {len(displays)} X-declaring terminals, not the one this starts from",
        "let each launch settle before the clipboard is carried across servers",
        f"pgrep -a -U seedtest -f '{SEEDTERM_PROCESS_PATTERN}'",
    )
    first = displays[0]

    # What the desktop itself copied, read by an X11 client. The bytes are the
    # broker's own composition of the screen. Read the original seat selection
    # independently through Wayland, then compare the complete X11 payload.
    captured_size = int(copy_one_screen(guest))
    captured = wayland_clipboard_png(guest, captured_size)
    require(len(captured) == captured_size,
        "the original seat selection did not contain the whole copied screen",
        "serve the complete composed screen selection", "journalctl -t seeddesk -o cat")
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    offered, detail = x_clipboard(guest, first, "-t TARGETS -o")
    require(
        "image/png" in offered,
        f"the X11 clipboard of the focused application offers {offered!r},"
        f" not the copied screen; {detail}",
        "carry the seat's selection and its media types onto the X server of the launch being worked in",
        f"DISPLAY={first} xclip -selection clipboard -t TARGETS -o",
    )
    served = x11_clipboard_png(guest, first)
    require(
        served == captured,
        "an X11 client received different bytes from the original copied screen",
        "serve the complete original PNG selection through Xwayland",
        f"DISPLAY={first} xclip -selection clipboard -t image/png -o",
    )

    journal, second_terminal = start_terminal_from_structured_desktop_entry(
        guest, journal
    )
    require(
        second_terminal,
        "the Terminal=true desktop entry opened no second SeedTerm",
        "route installed terminal commands through SeedTerm's structured launch contract",
        f"open {guest.work}/terminal-desktop-action-menu.ppm;"
        " journalctl -t seeddesk -o cat | grep xwayland",
    )
    displays = terminal_x_displays(guest)
    second = next((display for display in displays if display != first), "")
    require(
        re.fullmatch(r":\d+", second) is not None,
        f"the second terminal shares the first one's display: {displays!r}",
        "give every launch its own X server",
        f"pgrep -a -U seedtest -f '{SEEDTERM_PROCESS_PATTERN}'",
    )
    verify_two_terminal_runtime_directories(
        guest, journal, first, second, started_before=started_before, deadline=deadline)
    # Typing is what proves the new window really holds the keyboard, which is
    # what the launch-scoped checks below type into.
    guest.ssh("rm -f /home/seedtest/seeddesksecondterminal")
    type_terminal_command(guest, "touch seeddesksecondterminal")
    with bounded_wait(MarginKind.GUEST_PATH,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the second terminal's marker")) as wait:
        while not wait.expired:
            if guest.ssh(
                "test -e /home/seedtest/seeddesksecondterminal", check=False
            ).returncode == 0:
                wait.matched = True
                break
            time.sleep(0.25)
    require(
        guest.ssh("test -e /home/seedtest/seeddesksecondterminal", check=False).returncode == 0,
        "the second terminal never took the keyboard, so nothing below is being asked of a focused application",
        "focus a window the desktop has just mapped",
        "journalctl -t seeddesk -o cat",
    )
    # Simulates another login session leaving a single-instance handoff file in host /tmp (read back
    # by terminal 1 at the end), while clearing LAUNCH_TEMPORARY_FILE from both /tmp and session
    # /tmp first.
    guest.ssh(
        f"rm -f /tmp/{LAUNCH_TEMPORARY_FILE}"
        f" && sudo sh -c 'rm -f {SESSION_TEMPORARY_DIRECTORY}/{LAUNCH_TEMPORARY_FILE}'"
        f" && touch /tmp/{MACHINE_TEMPORARY_FILE}"
    )
    second_temporary_directory = record_temporary_directory_of_focused_launch(
        guest, "tmpsecond", leave_a_file=True
    )
    journal = verify_a_hardcoded_x11_display_stays_with_its_launch(
        guest, journal, first, second
    )
    # Straight after it, because it needs exactly what that left standing: two
    # X servers of two launches at once, which is the only arrangement in which
    # one application's window can be given another one's surface.
    journal = verify_two_x_servers_pair_their_own_surfaces(
        guest, journal, first, second
    )
    # Leave the desktop as it was found: one terminal, holding the keyboard.
    unmapped = journal.count('"event":"application_unmapped"')
    focused_before = journal.count('"event":"keyboard_focus_changed"')
    guest.ssh("pkill -x xclip", check=False)
    # This is fixture cleanup, not the crash this layer tests later. Let the
    # focused shell and its --wait launch finish normally so the automatic
    # crash reporter does not correctly prepare an unrelated investigation.
    type_terminal_command(guest, "exit")
    journal, closed = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_unmapped"') > unmapped,
        20.0,
    )
    require(
        closed,
        "the second terminal's window stayed on the desktop after its process was gone",
        "drop a canonical window when its client is gone",
        "journalctl -t seeddesk -o cat",
    )
    # Desktop logs keyboard_focus_changed before the receiving client acts on it; typing immediately
    # drops leading chars (e.g. ouch for touch). Wait for shell readiness and one non-retried
    # command after handover.
    journal, took = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"keyboard_focus_changed"') > focused_before,
        15.0,
    )
    require(
        took,
        "the terminal this started from never took the keyboard back",
        "focus a remaining window when the focused one closes",
        "journalctl -t seeddesk -o cat | grep keyboard_focus_changed",
    )
    typed = await_terminal_shell(guest, "seeddeskfirstterminal")
    require(
        typed,
        "the terminal this started from never ran what was typed into it after "
        "the keyboard came back",
        "deliver a whole command to the window the keyboard has just moved to",
        "journalctl -t seeddesk -o cat",
    )
    first_temporary_directory = record_temporary_directory_of_focused_launch(
        guest, "tmpfirst", leave_a_file=False
    )
    verify_one_temporary_directory_belongs_to_the_whole_session(
        second_temporary_directory, first_temporary_directory
    )
    guest.ssh(f"rm -f /tmp/{MACHINE_TEMPORARY_FILE}", check=False)

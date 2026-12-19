from __future__ import annotations

from pathlib import Path
from collections.abc import Callable
import contextlib
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .configuration import (
    INSTALLED_X_SERVER,
    INSTALLED_X_SERVER_PATH_COMPONENTS,
    X_SERVER_BUILD,
    X_SERVER_VERSION,
)
from .causal_wait import await_condition
from .operation import current_deadline, event_seconds, suspend_operation
from .core import (
    require,
    sha256_file,
)
from .journal import journal_events, wait_for_guest_path
from .keyboard import walk_switcher_to_unrequested_window
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_left,
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    latest_wayland_socket,
    move_mouse_relative,
    place_pointer_absolutely,
    send_pointer_motion,
    steer_pointer,
)
from .touch_input import park_pointer_on_the_desktop, verify_touchscreen_and_touchpad_input
from .visual import (
    CURSOR_PROBE_WINDOW_COLOR,
    POINTER_LOCK_COMPANION_WINDOW_COLOR,
    POINTER_LOCK_CURSOR_HINT,
    POINTER_LOCK_PROBE_WINDOW_COLOR,
    color_bounds,
    cursor_tip,
    ppm_color_count,
    ppm_image,
    settle_frame,
)
from .visual_constants import ACTION_OUTCOME_TIMEOUT, MENU_BAR_HEIGHT
from .wayland import require_no_system_x_server_ran
import atomic_file
import private_directories


def verify_the_managed_x_server_is_the_one_seeddesk_built(guest: Guest) -> None:
    """
    Must run SeedDesk's pinned Xwayland rather than Ubuntu Noble's older package, which lacks
    `linux-drm-syncobj-v1` and causes stale repaint frames in X11 apps (e.g. Steam) on drivers
    without implicit fences.
    Verifies byte-exact binary, root/account-only path ownership, running executable path, and that
    no other `Xwayland` binary executed.
    """
    listing = guest.ssh(
        "stat -c '%n %a %U %F' " + " ".join(INSTALLED_X_SERVER_PATH_COMPONENTS)
    ).stdout.splitlines()
    require(
        len(listing) == len(INSTALLED_X_SERVER_PATH_COMPONENTS),
        f"the managed X server path is incomplete: {listing!r}",
        "install the managed X server below the account artifact directory",
        f"namei -l {INSTALLED_X_SERVER}",
    )
    for index, line in enumerate(listing):
        name, mode, owner, kind = line.split(" ", 3)
        final = index == len(INSTALLED_X_SERVER_PATH_COMPONENTS) - 1
        require(
            name == INSTALLED_X_SERVER_PATH_COMPONENTS[index]
            and owner == ("root" if name in ("/", "/home") else "seedtest")
            and int(mode, 8) & 0o022 == 0
            and kind == ("regular file" if final else "directory"),
            f"the managed X server path component {line!r} has the wrong owner or is not an "
            f"{'executable file' if final else 'directory'} that only its owner may write",
            "install the managed X server account-owned and unwritable by group or other "
            "along its whole path; the broker refuses to start any other",
            f"namei -l {INSTALLED_X_SERVER}",
        )
    mode = int(listing[-1].split(" ")[1], 8)
    require(
        mode & 0o111 != 0,
        f"the installed managed X server is not executable: mode {mode:o}",
        "install it mode 0755 so the desktop user the launcher drops to can execute it",
        f"stat -c %a {INSTALLED_X_SERVER}",
    )

    installed_digest = guest.ssh(f"sha256sum {INSTALLED_X_SERVER}").stdout.split()[0]
    built_digest = sha256_file(guest.args.xwayland)
    require(
        installed_digest == built_digest,
        f"the installed X server hashes to {installed_digest}, not to the {built_digest} "
        "this gate built and validated",
        "carry the exact built X server through the artifact handoff and the privileged "
        "installation without rebuilding or substituting it",
        f"sha256sum {guest.args.xwayland}; sha256sum {INSTALLED_X_SERVER}",
    )

    # Executed as the desktop account, which is who the launcher drops to, so
    # this also proves the installed path is reachable by the user that runs it.
    reported = guest.ssh(f"{INSTALLED_X_SERVER} -version 2>&1 || true").stdout
    require(
        f"Xwayland Version {X_SERVER_VERSION}" in reported,
        f"the installed X server reports {reported.strip()!r}, not the pinned {X_SERVER_VERSION}",
        "install the X server this repository pins and builds",
        f"{INSTALLED_X_SERVER} -version",
    )
    require(
        X_SERVER_BUILD in {line.strip() for line in reported.splitlines()},
        f"the installed X server reports {reported.strip()!r} without SeedDesk's "
        "X11 cursor support",
        "install the managed X server this repository built rather than an "
        "unmodified server of the same upstream release",
        f"{INSTALLED_X_SERVER} -version",
    )

    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    require(
        re.search(
            r'"event":"xwayland_launcher_installed"[^\n]*"version":"'
            + re.escape(X_SERVER_VERSION)
            + '"',
            journal,
        )
        is not None,
        "the broker did not record which X server it made the only startable one",
        "verify the installed X server's release through its own launcher before any "
        "application can ask for a display",
        "journalctl -t seeddesk -o cat | grep xwayland_launcher_installed",
    )

    servers = guest.ssh("pgrep -x Xwayland", check=False).stdout.split()
    require(
        bool(servers),
        "no X server is running, so nothing can be said about which one it is",
        "start one X server per launch of an application declaring an X display",
        "pgrep -a -x Xwayland; journalctl -t seeddesk -o cat | grep xwayland",
    )
    for pid in servers:
        executable = guest.ssh(f"sudo readlink /proc/{pid}/exe").stdout.strip()
        require(
            executable == INSTALLED_X_SERVER,
            f"a running X server executes {executable!r} rather than the installed "
            f"{INSTALLED_X_SERVER}",
            "start the installed X server by absolute path, never one found on a search path",
            "sudo readlink /proc/$(pgrep -x Xwayland | head -1)/exe",
        )
    require_no_system_x_server_ran(guest, "the desktop hosted its X11 applications")


#: What the sandbox inspection prints for one running X server: its process,
#: its parent's command name, what it sees in the desktop user's home folder
#: and in `/run`, and its `HOME`. A server that ended meanwhile says `gone`.
X_SERVER_SANDBOX_REPORT = r"""
for pid in $(pgrep -x Xwayland); do
  parent=$(ps -o ppid= -p "$pid" | tr -d ' ')
  parent_name=$(ps -o comm= -p "$parent" 2>/dev/null)
  home=$(sudo ls -A /proc/"$pid"/root{home} 2>/dev/null | tr '\n' ' ')
  run=$(sudo ls -A /proc/"$pid"/root/run 2>/dev/null | tr '\n' ' ')
  environment_home=$(sudo cat /proc/"$pid"/environ 2>/dev/null | tr '\0' '\n' | sed -n 's/^HOME=//p')
  state=$(ps -o stat= -p "$pid" 2>/dev/null)
  case "$state" in ''|Z*) echo "gone $pid"; continue ;; esac
  printf 'server %s\t%s\t%s\t%s\t%s\n' "$pid" "$parent_name" "$home" "$run" "$environment_home"
done
"""

X_SERVER_SANDBOX_RUN = ["x-server"]


def x_server_sandbox_problems(report: str, home_entries: list[str], server: str,
                              home: str) -> tuple[int, list[str]]:
    """
    Each X server must be a Bubblewrap child seeing only its executable path in home, only its
    private dir in `/run` (no `/run/user`), and private `/tmp` as HOME.
    The real home folder must contain other entries, otherwise seeing nothing else proves nothing.
    """
    allowed = {Path(server).relative_to(home).parts[0]}
    problems = []
    if not set(home_entries) - allowed:
        problems.append(f"the home folder {home} holds nothing to hide: {home_entries!r}")
    live = 0
    for line in report.splitlines():
        if not line.startswith("server "):
            continue
        fields = line[len("server "):].split("\t")
        if len(fields) != 5:
            problems.append(f"an unreadable sandbox report line: {line!r}")
            continue
        pid, parent, seen_home, seen_run, environment_home = fields
        live += 1
        if parent.strip() != "bwrap":
            problems.append(f"X server {pid} is a child of {parent.strip()!r}, not of Bubblewrap")
        visible = set(seen_home.split()) - allowed
        if visible:
            problems.append(f"X server {pid} sees {sorted(visible)!r} in {home}")
        if seen_run.split() != X_SERVER_SANDBOX_RUN:
            problems.append(f"X server {pid} sees {seen_run.split()!r} in /run")
        if environment_home.strip() != "/tmp":
            problems.append(f"X server {pid} has HOME={environment_home.strip()!r}")
    return live, problems


def x_server_acceleration_problems(journal: str) -> list[str]:
    """
    Every ready X server must have a start check matching the broker's GPU policy: hardware render
    device when present, or software rendering with no user notice when absent.
    No server may fail to start or emit an acceleration notice.
    """
    problems = []
    ready = journal_events(journal, "xwayland_ready")
    judged = journal_events(journal, "x_server_acceleration")
    policy = journal_events(journal, "gpu_policy")
    if not policy:
        return ["the broker recorded no GPU policy to judge X servers by"]
    graphics_card = policy[-1].get("render_devices", "0") != "0"
    if not ready:
        problems.append("no X server became ready")
    if len(judged) < len(ready):
        problems.append(f"{len(ready)} X servers became ready but only {len(judged)} were judged")
    expected = "accelerated" if graphics_card else "no_graphics_card"
    for record in judged:
        if record.get("verdict") != expected or record.get("graphics_card") != str(graphics_card).lower():
            problems.append(f"an X server was judged {record!r}, expected verdict {expected}")
    for event in ("x_server_acceleration_unavailable", "xwayland_start_failed"):
        if journal_events(journal, event):
            problems.append(f"the journal records {event}")
    return problems


def verify_the_x_server_runs_in_its_sandbox(guest: Guest) -> None:
    """
    X server runs in Bubblewrap (devices + read-only system files, no home or session sockets)
    because it reads untrusted X11 client input; requires the real installed graphics stack.
    Must run after the X11 app check observes the server ready, so all facts are already settled
    without waiting.
    """
    home = INSTALLED_X_SERVER_PATH_COMPONENTS[2]
    report = guest.ssh(X_SERVER_SANDBOX_REPORT.replace("{home}", home), check=False).stdout
    home_entries = guest.ssh(f"sudo ls -A {shlex.quote(home)}").stdout.split()
    live, problems = x_server_sandbox_problems(report, home_entries, INSTALLED_X_SERVER, home)
    require(
        live > 0 and not problems,
        f"{live} running X servers; sandbox problems: {problems!r}",
        "start every launch's X server through Bubblewrap with only its own executable, "
        "a private /run and HOME=/tmp",
        "for p in $(pgrep -x Xwayland); do ps -o ppid=,comm= -p $p; "
        f"sudo ls -A /proc/$p/root{home} /proc/$p/root/run; done",
    )
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    problems = x_server_acceleration_problems(journal)
    require(
        not problems,
        f"the X servers' start checks are wrong: {problems!r}",
        "judge every X server's acceleration by whether it offers DRI3, against the "
        "broker's GPU policy, and tell the person only when a card is present and unused",
        "journalctl -t seeddesk -o cat | grep -E 'x_server_acceleration|gpu_policy|xwayland_'",
    )


def _pointer_click_fence(guest: Guest, state: str, events: Callable[[], list[str]],
                         baseline: list[str]) -> list[str]:
    """One same-device click fences owed motion through the client connection."""
    cursor = len(baseline)
    click_left_after_guest_acknowledges(guest)

    def observe() -> list[str]:
        lines = events()
        require(not any(line == "leave" or line.startswith("leave ") for line in lines[cursor:]),
                "the pointer left the probe while waiting for its click fence",
                "keep the pointer inside the probe through motion and its confirming click",
                f"cat {state}/events.log")
        live = guest.ssh(f"sudo test ! -e {state}/status", check=False)
        require(live.returncode == 0, "the pointer lock probe exited while waiting for its click fence",
                "keep the probe connected until the complete gesture is observed",
                f"cat {state}/status; cat {state}/probe.log")
        return lines

    def complete(lines: list[str]) -> bool:
        new = lines[cursor:]
        try:
            down = new.index("button_down 272")
            new.index("button_up 272", down + 1)
        except ValueError:
            return False
        return True

    deadline = current_deadline()
    return await_condition(observe, complete, boundary="pointer lock client click fence",
                           seconds=deadline.remaining if deadline is not None else ACTION_OUTCOME_TIMEOUT)


def verify_a_client_can_hold_the_pointer(guest: Guest) -> None:
    """
    Exercises Wayland pointer lock + relative motion using both seat devices (absolute for
    placement, relative for hand travel) on an ordinary window so surrounding desktop frames remain
    readable.
    Escape path does not rely on client cooperation: the second unrequested window is denied
    keyboard focus on open, so the switcher walk breaks the lock and restores the pointer at the
    client's cursor hint.
    """
    socket_path = latest_wayland_socket(guest)
    state = "/tmp/seeddesk-pointer-lock-probe"
    guest.ssh(
        f"sudo rm -rf {state}; "
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(state, owner="seedtest:seedtest"))
    )
    command = (
        f"env XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe --pointer-lock "
        f"--state-directory {state}; "
        "status=$?; printf '%s\\n' \"$status\" > "  # atomic-write: exempt only its existence is tested (await_marker's stop_path)
        f"{state}/status"
    )
    guest.ssh(
        "sudo -u seedtest sh -c "
        f"{shlex.quote(command)} > {state}/probe.log 2>&1 < /dev/null &"  # atomic-write: exempt captured child output, read only as a diagnostic
    )

    def await_marker(name: str, seconds: float = 20.0) -> bool:
        return wait_for_guest_path(
            guest,
            f"{state}/{name}",
            present=True,
            seconds=seconds,
            stop_path=f"{state}/status",
            interval=0.05,
        )

    event_log = guest.work / "pointer-lock-events.log"

    def events() -> list[str]:
        read = guest.ssh(f"sudo cat {state}/events.log", check=False)
        require(read.returncode == 0, "the pointer lock probe's event log cannot be read",
                "keep the probe and its observation transport available",
                f"cat {state}/events.log; cat {state}/probe.log")
        lines = read.stdout.splitlines()
        # Kept beside the frames. The guest this is read out of does not
        # outlive a failing run, and it is the first thing a repair reads.
        atomic_file.write_text(event_log, "\n".join(lines) + "\n")
        return lines

    def hand_travel(lines: list[str]) -> tuple[int, float, float]:
        reports = [line.split() for line in lines if line.startswith("relative ")]
        return (
            len(reports),
            sum(float(report[1]) for report in reports),
            sum(float(report[2]) for report in reports),
        )

    def raw_hand_travel(lines: list[str]) -> tuple[float, float]:
        """Sum unaccelerated raw device deltas (fields 3/4) rather than pointer-accelerated deltas
        (fields 1/2), which have the compositor's unknown speed curve applied and cannot be compared
        to sent packets.
        """
        reports = [line.split() for line in lines if line.startswith("relative ")]
        return (
            sum(float(report[3]) for report in reports),
            sum(float(report[4]) for report in reports),
        )

    def last_position(lines: list[str]) -> tuple[float, float] | None:
        for line in reversed(lines):
            if line.startswith(("enter ", "motion ")):
                parts = line.split()
                return (float(parts[1]), float(parts[2]))
        return None

    try:
        require(
            await_marker("mapped"),
            "the pointer lock probe never mapped a window to hold the pointer in",
            "keep the probe connected through its first xdg-shell configure and buffer "
            "commit, and offer zwp_pointer_constraints_v1 and "
            "zwp_relative_pointer_manager_v1, which it binds before that",
            f"cat {state}/probe.log; journalctl -t seeddesk -o cat",
        )
        mapped = settle_frame(
            guest,
            "pointer-lock-mapped",
            lambda frame: ppm_color_count(frame, POINTER_LOCK_PROBE_WINDOW_COLOR) > 10_000,
        )
        window = color_bounds(mapped, POINTER_LOCK_PROBE_WINDOW_COLOR)
        require(
            window is not None,
            "the pointer lock probe's window never reached the display",
            "commit and render the probe's first wl_shm buffer",
            f"open {mapped}; cat {state}/probe.log",
        )
        assert window is not None
        width, height, _ = ppm_image(mapped)
        screen = (0, 0, width - 1, height - MENU_BAR_HEIGHT - 1)
        # Target the window's upper-left (1/6 inset) rather than its center so the down-right
        # calibration walk stays inside the window regardless of pixel-per-packet scaling.
        inside = (
            window[0] + max(40, (window[2] - window[0]) // 6),
            window[1] + max(40, (window[3] - window[1]) // 6),
        )
        # Position via the absolute device rather than relative steps so the starting coordinate is
        # exact; both devices share one seat, so relative motion starts from here.
        outputs, bounds = guest_pointer_space(guest)
        place_pointer_absolutely(guest, desktop_point(outputs, 0, inside), bounds)
        stated_frame = settle_frame(
            guest,
            "pointer-lock-placed",
            lambda frame: cursor_tip(
                frame, (inside[0] - 6, inside[1] - 6, inside[0] + 6, inside[1] + 6)
            )
            is not None,
        )
        stated = cursor_tip(
            stated_frame,
            (inside[0] - 60, inside[1] - 60, inside[0] + 60, inside[1] + 60),
        )
        require(
            stated is not None
            and abs(stated[0] - inside[0]) <= 2
            and abs(stated[1] - inside[1]) <= 2,
            f"the pointer stands on {stated} after the absolute pointing device was told "
            f"to put it on {inside}",
            "give the guest an absolute pointing device beside its relative one, and map "
            "it over the combined logical desktop the outputs describe",
            f"open {stated_frame}; /opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        # The keyboard has to be on this window before the desktop will let its
        # program hold the pointer, and a press inside a window is how this
        # desktop is told to put it there.
        opening = _pointer_click_fence(guest, state, events, events())

        # Libinput's pixel gain for an emulated mouse is unknown outside the compositor, so measure
        # unlocked travel against window positions first to calibrate the held-pointer shove.
        calibration = 80
        started_at = last_position(opening)
        require(
            started_at is not None,
            "the program under the pointer was never told the pointer was on it",
            "deliver wl_pointer enter and motion to the surface under the pointer",
            f"open {event_log}",
        )
        assert started_at is not None
        before_free = hand_travel(opening)
        move_mouse_relative(guest, calibration, calibration)
        free = _pointer_click_fence(guest, state, events, opening)
        require(
            "leave" not in free[len(opening) :],
            f"the pointer left the window during a calibration walk of {calibration} raw "
            "packets, so one packet is worth far more than a pixel here",
            "shorten the calibration walk, or give the probe a window large enough to "
            "hold it at this device's resolution",
            f"open {event_log}",
        )
        after_free = hand_travel(free)
        ended_at = last_position(free)
        assert ended_at is not None
        free_travel = (
            after_free[1] - before_free[1],
            after_free[2] - before_free[2],
        )
        # Two pixels of slack for the rounding a fixed-point wire format and a
        # logical position both do.
        require(
            abs(free_travel[0] - (ended_at[0] - started_at[0])) <= 2
            and abs(free_travel[1] - (ended_at[1] - started_at[1])) <= 2,
            f"the hand's reported travel {free_travel} is not the distance the pointer "
            f"itself covered, {(ended_at[0] - started_at[0], ended_at[1] - started_at[1])}",
            "report the same motion through zwp_relative_pointer_v1 that the pointer "
            "position was moved by, in the desktop's own logical pixels",
            f"open {event_log}",
        )
        require(
            free_travel[0] > 1 and free_travel[1] > 1,
            f"a mouse moved down and to the right reported {free_travel}",
            "report the hand's motion with the sign and the axis the device gave it",
            f"open {event_log}",
        )
        settled = guest.work / "pointer-lock-settled.ppm"
        guest.hmp(f"screendump {settled}")
        landed = cursor_tip(settled, screen)
        require(
            landed is not None,
            "the desktop's own arrow is nowhere on the screen before the pointer is held",
            "draw the desktop's own cursor wherever no program has named another",
            f"open {settled}",
        )
        assert landed is not None

        guest.ssh(f"sudo -u seedtest touch {state}/hold-the-pointer")
        held = await_marker("held")
        # A miss may have spent what was left of the operation; the event log
        # is then its evidence, kept from outside it.
        with contextlib.nullcontext() if held else suspend_operation():
            events()
        require(
            held,
            "the desktop never let the program under the pointer hold it",
            "offer zwp_pointer_constraints_v1, and grant a lock on the surface under the "
            "pointer while its own window holds the keyboard",
            f"open {event_log}; cat {state}/probe.log; journalctl -t seeddesk -o cat",
        )
        # Let anything the pointer was already owed arrive before the log is
        # read, so a position sent just before the hold began is not counted
        # against the hold.
        time.sleep(0.4)

        held_log = events()
        before = hand_travel(held_log)
        positions_before = len(
            [line for line in held_log if line.startswith("motion ")]
        )
        # Twice the calibrated movement, and far enough that a pointer nothing
        # held would be against the far edge of the display long before it
        # ended.
        shove = calibration * 2
        move_mouse_relative(guest, shove, 0)
        move_mouse_relative(guest, 0, shove)
        shoved_log = _pointer_click_fence(guest, state, events, held_log)
        held_frame = guest.work / "pointer-lock-held.ppm"
        guest.hmp(f"screendump {held_frame}")
        near = (landed[0] - 80, landed[1] - 80, landed[0] + 80, landed[1] + 80)
        resting = cursor_tip(held_frame, near)
        require(
            resting is not None
            and abs(resting[0] - landed[0]) <= 2
            and abs(resting[1] - landed[1]) <= 2,
            f"the pointer stands on {resting} after a shove of {shove} raw packets in "
            f"each axis, having been held at {landed}",
            "apply a granted pointer lock on the thread that follows the mouse, so a "
            "motion never reaches the position at all",
            f"open {held_frame}; open {event_log}",
        )

        after = hand_travel(shoved_log)
        positions_after = len(
            [line for line in shoved_log if line.startswith("motion ")]
        )
        require(
            after[0] > before[0],
            "the program holding the pointer was told nothing about the hand that moved "
            f"{shove} raw packets in each axis",
            "deliver zwp_relative_pointer_v1 motion for every report of a relative "
            "pointing device, including the reports that move the pointer nowhere",
            f"open {event_log}",
        )
        # Exact delta comparison for the held pointer runs below via signed `send_pointer_motion`
        # and exhaustively in headless `a_program_holds_the_pointer_and_the_keyboard_takes_it_back`.
        require(
            positions_after == positions_before,
            f"the program holding the pointer was still given "
            f"{positions_after - positions_before} new positions",
            "a held pointer has no new position to give, so nothing must be sent",
            f"open {event_log}",
        )

        # The QEMU relative mouse device may split or coalesce reports (bracketed distance only),
        # whereas `send_pointer_motion` injects exact signed deltas for direct comparison.
        exact_movements = ((37, -11), (-58, 24), (5, 5))
        sent = (
            sum(movement[0] for movement in exact_movements),
            sum(movement[1] for movement in exact_movements),
        )
        opening_exact = events()
        before_exact = raw_hand_travel(opening_exact)
        positions_before_exact = len(
            [line for line in opening_exact if line.startswith("motion ")]
        )
        for movement in exact_movements:
            send_pointer_motion(guest, *movement)
            time.sleep(0.1)
        # Wait with a deadline instead of sleeping, since under VM load motion delivery can exceed
        # any fixed sleep and a timeout preserves whatever partial total arrived.
        with bounded_wait(MarginKind.POINTER_STATE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the held pointer's reported travel")) as wait:
            while True:
                exact_log = events()
                after_exact = raw_hand_travel(exact_log)
                reported = (
                    after_exact[0] - before_exact[0],
                    after_exact[1] - before_exact[1],
                )
                if (
                    abs(reported[0] - sent[0]) < 0.01
                    and abs(reported[1] - sent[1]) < 0.01
                ):
                    wait.matched = True
                    break
                if wait.expired:
                    break
                time.sleep(0.1)
        require(
            abs(reported[0] - sent[0]) < 0.01 and abs(reported[1] - sent[1]) < 0.01,
            f"the program holding the pointer was told the hand moved {reported} for a "
            f"device that was handed exactly {sent}",
            "report every relative pointing device's own reading unchanged, and give the "
            "guest a relative device that carries the value it was handed",
            f"open {event_log}",
        )
        positions_after_exact = len(
            [line for line in exact_log if line.startswith("motion ")]
        )
        require(
            positions_after_exact == positions_before_exact,
            f"the held pointer was given {positions_after_exact - positions_before_exact} "
            "new positions while the hand moved",
            "a held pointer has no new position to give, so nothing must be sent",
            f"open {event_log}",
        )
        # The program has already been told about the whole movement, so a
        # pointer that was going to answer it has answered it; this is only the
        # frame after that.
        time.sleep(0.3)
        exact_frame = guest.work / "pointer-lock-exact.ppm"
        guest.hmp(f"screendump {exact_frame}")
        still = cursor_tip(exact_frame, near)
        require(
            still is not None
            and abs(still[0] - landed[0]) <= 2
            and abs(still[1] - landed[1]) <= 2,
            f"the pointer stands on {still} after an exactly stated {sent}, having been "
            f"held at {landed}",
            "hold the pointer against every relative pointing device on the seat, not "
            "only the one a check happened to use first",
            f"open {exact_frame}; open {event_log}",
        )

        # Where the program says it has been drawing its own cursor all this
        # time, which is where the pointer belongs when the program stops
        # holding it.
        guest.ssh(f"sudo -u seedtest touch {state}/hint-the-cursor")
        time.sleep(0.5)

        # A window opened while another holds focus waits instead of stealing keyboard focus, so a
        # window-switcher walk is required to move keyboard focus away and break the pointer lock.
        def mapped_windows() -> list[dict]:
            return [
                window
                for window in guest.observe_desktop().get("windows", [])
                if window.get("mapped")
            ]

        before = {window["id"] for window in mapped_windows()}
        guest.ssh(f"sudo -u seedtest touch {state}/open-another-window")
        require(
            await_marker("companion"),
            "the probe never opened the second window the keyboard was to move to",
            "keep serving a second xdg-shell window on the same connection",
            f"open {event_log}; cat {state}/probe.log",
        )
        # Query `observe_desktop()` instead of waiting on screen pixels: the focus-denied second
        # window spawns behind the active window with only its bar button lit.
        await_condition(
            mapped_windows,
            lambda windows: len([w for w in windows if w["id"] not in before]) == 1,
            boundary="the probe's second window joins the desktop",
            seconds=ACTION_OUTCOME_TIMEOUT,
            interval=0.1,
        )
        walk_switcher_to_unrequested_window(guest)
        released = await_marker("released")
        with contextlib.nullcontext() if released else suspend_operation():
            events()
        require(
            released,
            "the program kept the pointer after the keyboard moved to another window",
            "release a granted pointer constraint as soon as its own window stops being "
            "the one the desktop points the keyboard at",
            f"open {event_log}; journalctl -t seeddesk -o cat",
        )
        hinted = (
            window[0] + POINTER_LOCK_CURSOR_HINT[0],
            window[1] + POINTER_LOCK_CURSOR_HINT[1],
        )
        placed_frame = settle_frame(
            guest,
            "pointer-lock-released",
            lambda frame: cursor_tip(
                frame,
                (hinted[0] - 10, hinted[1] - 10, hinted[0] + 10, hinted[1] + 10),
            )
            is not None,
        )
        placed = cursor_tip(
            placed_frame,
            (hinted[0] - 40, hinted[1] - 40, hinted[0] + 40, hinted[1] + 40),
        )
        require(
            placed is not None
            and abs(placed[0] - hinted[0]) <= 4
            and abs(placed[1] - hinted[1]) <= 4,
            f"the pointer reappeared on {placed} rather than on {hinted}, where the "
            "program said it had been drawing its own cursor",
            "read the released lock's cursor position hint and place the pointer there",
            f"open {placed_frame}; open {event_log}",
        )
        # Re-send the same relative movement on the same device after unlock to prove the compositor
        # stopped absorbing relative motion and restored normal pointer movement.
        def pointer_left(frame: Path) -> bool:
            tip = cursor_tip(frame, screen)
            return tip is not None and (
                abs(tip[0] - placed[0]) > 40 or abs(tip[1] - placed[1]) > 40
            )

        send_pointer_motion(guest, 140, 90)
        freed_frame = settle_frame(guest, "pointer-lock-freed", pointer_left)
        freed = cursor_tip(freed_frame, screen)
        require(
            freed is not None
            and (abs(freed[0] - placed[0]) > 40 or abs(freed[1] - placed[1]) > 40),
            f"the pointer stands on {freed} after a movement of (140, 90), having "
            f"reappeared at {placed} when the hold ended",
            "clear the granted constraint on the thread that follows the mouse when the "
            "desktop takes the pointer back",
            f"open {freed_frame}; open {placed_frame}",
        )
    finally:
        guest.ssh(
            "sudo pkill -u seedtest -f "
            + shlex.quote("seeddesk-wayland-probe --pointer-lock"),
            check=False,
        )
    # The frames after this are read against a desktop this window is not on,
    # and the walks after it start from the desktop's own arrow.
    gone = settle_frame(
        guest,
        "pointer-lock-gone",
        lambda frame: ppm_color_count(frame, POINTER_LOCK_PROBE_WINDOW_COLOR) == 0
        and ppm_color_count(frame, POINTER_LOCK_COMPANION_WINDOW_COLOR) == 0,
    )
    require(
        ppm_color_count(gone, POINTER_LOCK_PROBE_WINDOW_COLOR) == 0
        and ppm_color_count(gone, POINTER_LOCK_COMPANION_WINDOW_COLOR) == 0,
        "a pointer lock probe window is still drawn after its program ended",
        "remove a canonical window when the client behind it goes away",
        f"open {gone}",
    )

    # Reset pointer to the primary corner because newly launched windows spawn on the pointer;
    # leaving it in a bottom corner clamps the next window against the bar and clips its focus ring.
    clamp_pointer_into_the_primary_corner(guest)


def verify_touch_devices_reach_a_client(guest: Guest) -> None:
    """
    Tests real touchscreen and uinput touchpad input routed through libinput and the broker into
    Wayland touch/gesture events (unavailable in headless).
    Cursor naming/hotspot drawing is covered in headless
    `a_program_names_the_cursor_over_its_window_and_the_desktop_draws_it`.
    """
    socket_path = latest_wayland_socket(guest)
    state = "/tmp/seeddesk-cursor-probe"
    guest.ssh(
        f"sudo rm -rf {state}; "
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(state, owner="seedtest:seedtest"))
    )
    command = (
        f"env XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe --cursor-shape text "
        f"--state-directory {state}; "
        "status=$?; printf '%s\\n' \"$status\" > "  # atomic-write: exempt only its existence is tested (await_marker's stop_path)
        f"{state}/status"
    )
    guest.ssh(
        "sudo -u seedtest sh -c "
        f"{shlex.quote(command)} > {state}/probe.log 2>&1 < /dev/null &"  # atomic-write: exempt captured child output, read only as a diagnostic
    )

    def await_marker(name: str, seconds: float = 20.0) -> bool:
        return wait_for_guest_path(
            guest,
            f"{state}/{name}",
            present=True,
            seconds=seconds,
            stop_path=f"{state}/status",
            interval=0.05,
        )

    try:
        require(
            await_marker("mapped"),
            "the touch probe never mapped a window to be touched",
            "keep the probe connected through its first xdg-shell configure and buffer "
            "commit, and offer the globals it binds before that",
            f"cat {state}/probe.log; journalctl -t seeddesk -o cat",
        )
        mapped = settle_frame(
            guest,
            "touch-probe-mapped",
            lambda frame: ppm_color_count(frame, CURSOR_PROBE_WINDOW_COLOR) > 10_000,
        )
        window = color_bounds(mapped, CURSOR_PROBE_WINDOW_COLOR)
        require(
            window is not None,
            "the touch probe's window never reached the display",
            "commit and render the probe's first wl_shm buffer",
            f"open {mapped}; cat {state}/probe.log",
        )
        assert window is not None
        width, height, _ = ppm_image(mapped)
        screen = (0, 0, width - 1, height - MENU_BAR_HEIGHT - 1)
        # The middle of the probe's own window: clear of the resize band around
        # its border, where the shell's own affordance would answer instead. A
        # touchpad's gestures go to the surface under the pointer.
        landed = steer_pointer(
            guest,
            "touch-probe-approach",
            screen,
            ((window[0] + window[2]) // 2, (window[1] + window[3]) // 2),
        )

        verify_touchscreen_and_touchpad_input(
            guest, state, landed, (width, height)
        )

        # Onto the empty desktop, where the desktop's own arrow has to be
        # standing for every later walk.
        park_pointer_on_the_desktop(guest, (width, height), "touch-probe-left")
    finally:
        guest.ssh(
            "sudo pkill -u seedtest -f "
            + shlex.quote("seeddesk-wayland-probe --cursor-shape"),
            check=False,
        )

    # Restore the deterministic launch position the checks that follow expect,
    # and give the probe window time to unmap after its process ends.
    clamp_pointer_into_the_primary_corner(guest)

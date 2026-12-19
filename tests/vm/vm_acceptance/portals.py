from __future__ import annotations

from collections.abc import Callable
import json
from pathlib import Path
import shlex
import time
from typing import TYPE_CHECKING
import uuid

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .core import require
from .causal_wait import await_condition
from .pointer import (
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
)
from capture_marker import CaptureMarker

from .portal_stream import StreamMarker, StreamObservations
from .process_retirement import process_retired
from .operation import current_deadline, event_seconds, operation_scope
from host_pressure import timeout_report
from .visual import (
    changed_pixels_above_the_bar,
    ppm_image,
    ppm_region_color_count,
    scanout_area_above_the_bar,
    settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    PORTAL_PICKER_BUTTON_HEIGHT,
    PORTAL_PICKER_CARD_GAP,
    PORTAL_PICKER_CARD_HEIGHT,
    PORTAL_PICKER_HEADER,
    PORTAL_PICKER_INSET,
    PORTAL_PICKER_PADDING,
    PORTAL_PICKER_PANEL_MAX_HEIGHT,
    PORTAL_PICKER_PANEL_MAX_WIDTH,
    SHELL_TEXT_COLOR,
    WINDOW_FOCUSED_BUTTON_COLOR,
)
import atomic_file

#: Matches `pid start-time bus-address` lines; field 22 of `/proc/<pid>/stat` (field 20 after `)` to
#: skip comm spaces) matches `pgrep -n` ordering.
_MATCHED_BUS_ADDRESSES = (
    "for pid in $(pgrep -U seedtest -f {pattern}); do "
    "started=$(sed 2>/dev/null -e 's/.*) //' \"/proc/$pid/stat\" | cut -d' ' -f20); "
    "address=$(tr 2>/dev/null '\\0' '\\n' < \"/proc/$pid/environ\" "
    "| sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p'); "
    "[ -n \"$started\" ] && printf '%s %s %s\\n' \"$pid\" \"$started\" \"$address\"; "
    "done; true"
)


def application_bus_address(guest: Guest, process_pattern: str) -> str:
    """Surveys all matches in one command and picks the newest carrying a private bus, avoiding
    transient `app-<id>` generation-probe bursts (which lack a private bus) and the TOCTOU race of
    reading a PID after it exits.
    """
    survey = guest.ssh(
        _MATCHED_BUS_ADDRESSES.format(pattern=shlex.quote(process_pattern)),
        check=False,
    ).stdout
    matched = []
    for line in survey.splitlines():
        process, _, remainder = line.partition(" ")
        started, _, address = remainder.partition(" ")
        if process.isdigit():
            matched.append(
                (int(started) if started.isdigit() else 0, int(process), address.strip())
            )
    require(
        matched,
        f"no launched process matched {process_pattern!r} for a portal call",
        "keep the portal client on a broker-authenticated application bus",
        f"ps -U seedtest -u seedtest -o pid,args | grep {shlex.quote(process_pattern)}",
    )
    on_a_private_bus = [match for match in matched if match[2]]
    require(
        on_a_private_bus,
        f"none of the {len(matched)} processes matching {process_pattern!r} inherited a "
        "session-bus address, so the launch never entered its private bus",
        "pass the launch's private D-Bus address to every process in that launch",
        f"ps -U seedtest -u seedtest -o pid,args | grep {shlex.quote(process_pattern)}",
    )
    _, process, address = max(on_a_private_bus)
    return _require_private_bus_address(address, process)


def process_bus_address(guest: Guest, process: int) -> str:
    read = guest.ssh(
        f"tr 2>/dev/null '\\0' '\\n' < /proc/{process}/environ", check=False
    )
    require(
        read.returncode == 0,
        f"process {process} was gone before its private bus address could be read",
        "read a launched process's environment while that launch is still standing",
        f"tr '\\0' '\\n' < /proc/{process}/environ",
    )
    environment = read.stdout
    address = next(
        (
            line.removeprefix("DBUS_SESSION_BUS_ADDRESS=")
            for line in environment.splitlines()
            if line.startswith("DBUS_SESSION_BUS_ADDRESS=")
        ),
        "",
    )
    return _require_private_bus_address(address, process)


def _require_private_bus_address(address: str, process: int) -> str:
    require(
        address.startswith("unix:path=/run/user/") and "/seeddesk/bus/" in address,
        f"the launched process inherited an invalid private bus address {address!r}",
        "pass the launch's private D-Bus address to every process in that launch",
        f"tr '\\0' '\\n' < /proc/{process}/environ | grep DBUS_SESSION_BUS_ADDRESS",
    )
    return address


def read_portal_client_state(guest: Guest, client: dict[str, str]) -> dict[str, object]:
    owned = client.get("stream_source")
    if owned is not None:
        deadline = current_deadline()
        if deadline is None:
            raise RuntimeError("owned capture observations require the operation deadline")
        return owned.read(deadline)
    snapshotter = getattr(type(guest), "json_state_snapshot", None)
    if callable(snapshotter):
        return _portal_client_observation(client, snapshotter(guest, client["state"]))
    result = guest.ssh(f"cat {shlex.quote(client['state'])}", check=False)
    if result.returncode != 0 or not result.stdout.strip():
        return {}
    try:
        state = json.loads(result.stdout)
    except json.JSONDecodeError:
        return {}
    return _portal_client_observation(client, state if isinstance(state, dict) else {})


def _portal_client_observation(client, state):
    source = client.get("stream_observations")
    return source.observe(state) if source is not None else state


# Reads best-effort debug logs from `crates/seeddesk-portal-service/src/portal.rs` (under each app's
# runtime dir in `/run`) when a capture stalls or fails.
MEDIA_HELPER_LOG_TAIL_BYTES = 131072
MEDIA_HELPER_LOGS_COMMAND = (
    "sudo find /run -path '*/seeddesk-portal-media/capture-*.log*' -type f "
    "-printf '%T@ %p\\n' 2>/dev/null | sort -n | tail -n 6 | cut -d' ' -f2- | "
    "while read -r log; do echo \"--- $log\"; "
    f"sudo tail -c {MEDIA_HELPER_LOG_TAIL_BYTES} \"$log\"; done"
)
MEDIA_THREADS_COMMAND = (
    "for p in $(pgrep -f 'portal-media-producer|gst-launch-1.0|/usr/bin/pipewire|wireplumber|portal-client'); do "
    "echo \"== $p $(tr '\\0' ' ' </proc/$p/cmdline | cut -c1-160)\"; "
    "for t in /proc/$p/task/*; do "
    "echo \"-- $(cat $t/comm) state=$(cut -d' ' -f3 $t/stat) wchan=$(cat $t/wchan)\"; "
    "sudo cat $t/stack 2>/dev/null; done; done"
)
# A stream that delivered nothing new for this long while streaming has its
# threads recorded once. It is evidence only: the wait goes on unchanged.
MEDIA_STALL_SNAPSHOT_SECONDS = 15.0
# How long a portal client takes to publish a state on a machine doing one thing at a time: a caller that names no
# bound of its own waits what is left of its operation, or this made generous outside one (`event_seconds`).
PORTAL_STATE_SECONDS = 150.0


def retain_media_diagnostics(guest: Guest, name: str, *, threads: bool) -> str | None:
    try:
        commands = [MEDIA_HELPER_LOGS_COMMAND] + ([MEDIA_THREADS_COMMAND] if threads else [])
        result = guest.ssh("; ".join(commands), check=False)
        target = guest.work / name
        atomic_file.write_text(target, result.stdout + result.stderr)
        return target.name
    except Exception:
        return None


def await_portal_client(
    guest: Guest,
    client: dict[str, str],
    accepts: Callable[[dict[str, object]], bool],
    description: str,
    timeout: float | None = None,
    *,
    nominal_seconds: float = PORTAL_STATE_SECONDS,
) -> dict[str, object]:
    # Inside an operation the wait takes what is left of it; outside one, the nominal made generous is a stall
    # budget, and running past it is reported as a stall.
    stall = None
    if timeout is None:
        timeout = event_seconds(nominal_seconds, description)
        if current_deadline() is None:
            stall = timeout_report("the portal client's state", nominal_seconds, timeout)
    if client.get("stream_source") is not None:
        deadline = current_deadline()
        if deadline is None:
            raise RuntimeError("owned capture waits require the operation deadline")

        delivery = {"frames": None, "since": 0.0, "recorded": False}

        def reached(value):
            if accepts(value):
                return True
            now = deadline.clock.monotonic()
            if value.get("phase") != "streaming" or value.get("frames") != delivery["frames"]:
                delivery.update(frames=value.get("frames"), since=now)
            elif (not delivery["recorded"]
                    and now - delivery["since"] >= MEDIA_STALL_SNAPSHOT_SECONDS):
                delivery["recorded"] = True
                retain_media_diagnostics(guest, "screencast-stall-media.txt", threads=True)
            if value.get("phase") == "closed":
                # A closed session never resumes: waiting on would only spend
                # the rest of the case on a known outcome.
                raise RuntimeError(
                    f"the ScreenCast session closed after {value.get('frames')} delivered "
                    f"samples before {description}")
            return False

        return await_condition(lambda: read_portal_client_state(guest, client), reached,
                               boundary=description, seconds=min(timeout, deadline.remaining))
    last: dict[str, object] = {}
    waiter = getattr(type(guest), "wait_for_json_state", None)
    if callable(waiter):
        last, reached = waiter(
            guest,
            client["state"],
            lambda state: state.get("phase") == "failed"
            or accepts(_portal_client_observation(client, state)),
            timeout,
        )
        last = _portal_client_observation(client, last)
        if reached and accepts(last):
            return last
    else:
        with bounded_wait(MarginKind.PORTAL_STATE, timeout) as wait:
            while True:
                last = read_portal_client_state(guest, client)
                if last.get("phase") == "failed":
                    break
                if accepts(last):
                    wait.matched = True
                    return last
                remaining = wait.remaining
                if remaining <= 0:
                    break
                time.sleep(min(0.05, remaining))
    log = guest.ssh(
        f"cat {shlex.quote(client['log'])}", check=False
    ).stdout.strip()
    require(
        False,
        f"the public portal client did not reach {description}{'; ' + stall if stall else ''}: "
        f"state={last!r}, log={log!r}",
        "inspect the public portal method sequence, consent response, and PipeWire graph",
        f"cat {client['state']}; cat {client['log']}; journalctl -t seeddesk -o cat",
    )
    raise AssertionError("unreachable")


def portal_stream_is_ready(
    state: dict[str, object], *, require_changing_pixels: bool
) -> bool:
    """Recognize a live stream without inventing motion in a static source."""
    return (
        state.get("phase") == "streaming"
        and int(state.get("frames", 0)) >= 3
        and (
            not require_changing_pixels
            or int(state.get("distinct_frames", 0)) >= 2
        )
    )


def start_portal_client(
    guest: Guest,
    desktop_uid: str,
    address: str,
    arguments: list[str],
    *,
    command_prefix: list[str] | None = None,
    state_directory: str | None = None,
    mount_namespace_pid: int | None = None,
    runtime_directory: str | None = None,
) -> dict[str, str]:
    if mount_namespace_pid is not None and (
        type(mount_namespace_pid) is not int or mount_namespace_pid <= 0
    ):
        raise ValueError("portal client setup needs a live application namespace")
    nonce = uuid.uuid4().hex
    state_root = state_directory or f"/run/user/{desktop_uid}"
    state = f"{state_root}/seeddesk-portal-vm-{nonce}.json"
    log = f"{state}.log"
    command = [
        *(command_prefix or []),
        "/opt/seeddesk/portal-client",
        "--address",
        address,
        "--state",
        state,
        *arguments,
    ]
    invoked = " ".join(shlex.quote(part) for part in command)
    runtime = runtime_directory or f"/run/user/{desktop_uid}"
    background = (
        f"XDG_RUNTIME_DIR={shlex.quote(runtime)} nohup {invoked} "
        f">{shlex.quote(log)} 2>&1 </dev/null &"  # atomic-write: exempt captured child output, read only as a failure diagnostic
    )
    if mount_namespace_pid is None:
        guest.ssh(f"sudo -u seedtest sh -c {shlex.quote(background)}")
    else:
        # Join only the fixture application's filesystem view, then drop to
        # the ordinary account before executing any client or shell body.
        guest.ssh(
            f"sudo nsenter --mount=/proc/{mount_namespace_pid}/ns/mnt -- "
            f"runuser -u seedtest -- sh -c {shlex.quote(background)}"
        )
    client = {"state": state, "log": log}
    if arguments and arguments[0] == "screencast":
        client["stream_observations"] = StreamObservations()
    observer = getattr(type(guest), "observe_json_state", None)
    if callable(observer):
        observer(guest, state)
    await_portal_client(
        guest,
        client,
        lambda value: bool(value),
        "its first bounded state publication",
        nominal_seconds=10.0,
    )
    return client


def portal_pointer_on_primary(guest: Guest, name: str) -> tuple[Path, int, int]:
    # Prior scenarios may leave the shared seat on either display or over arbitrary cursor artwork;
    # place the pointer directly on primary instead of measuring relative motion or recognizing
    # client artwork.
    frame = guest.work / f"{name}-before.ppm"
    guest.hmp(f"screendump {frame}")
    width, height, _ = ppm_image(frame)
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest,
        desktop_point(outputs, 0, (width // 2, height // 2)),
        pointer_bounds,
        settle=0.2,
    )
    guest.hmp(f"screendump {frame}")
    return frame, width, height


def portal_picker_frame(
    guest: Guest, client: dict[str, str], baseline: Path, name: str
) -> Path:
    await_portal_client(
        guest,
        client,
        lambda value: value.get("phase") == "picker",
        "the application-requested consent picker",
    )
    above = scanout_area_above_the_bar(baseline)
    # The picker settles before it takes input and draws its source cards
    # inactive meanwhile: a press is made only on a frame showing them enabled.
    picker = settle_frame(
        guest,
        name,
        lambda frame: changed_pixels_above_the_bar(baseline, frame) > above // 4
        and portal_picker_cards_enabled(frame),
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        changed_pixels_above_the_bar(baseline, picker) > above // 4
        and portal_picker_cards_enabled(picker),
        "a public portal request reached policy but drew no modal consent curtain",
        "compose the SeedDesk-owned source picker above applications before approval",
        f"open {baseline}; open {picker}; cat {client['state']}",
    )
    return picker


def _portal_picker_panel(width: int, height: int) -> tuple[int, int, int, int, int]:
    """The picker panel's x, y, width, height and padding on a `width` by
    `height` frame, as the generation lays it out."""
    inset = min(PORTAL_PICKER_INSET, max(min(width, height) // 8, 2))
    panel_width = min(max(width - 2 * inset, 1), PORTAL_PICKER_PANEL_MAX_WIDTH)
    panel_height = min(max(height - 2 * inset, 1), PORTAL_PICKER_PANEL_MAX_HEIGHT)
    panel_x = (width - panel_width) // 2
    panel_y = (height - panel_height) // 2
    padding = min(PORTAL_PICKER_PADDING, max(panel_width // 10, 2))
    return panel_x, panel_y, panel_width, panel_height, padding


# The first source card's mark and label in the shell's text colour: while the
# question settles they are drawn in the unavailable text colour instead.
PORTAL_PICKER_ENABLED_CARD_PIXELS = 40


def portal_picker_cards_enabled(frame: Path) -> bool:
    width, height, _ = ppm_image(frame)
    panel_x, panel_y, panel_width, _, padding = _portal_picker_panel(width, height)
    top = panel_y + PORTAL_PICKER_HEADER
    return (
        ppm_region_color_count(
            frame,
            SHELL_TEXT_COLOR,
            left=panel_x + padding,
            top=top,
            right=panel_x + panel_width - padding,
            bottom=top + PORTAL_PICKER_CARD_HEIGHT,
            tolerance=2,
        )
        > PORTAL_PICKER_ENABLED_CARD_PIXELS
    )


def _portal_picker_button(
    width: int, height: int, *, grant: bool
) -> tuple[tuple[int, int], int]:
    panel_x, panel_y, panel_width, panel_height, padding = _portal_picker_panel(
        width, height
    )
    gap = PORTAL_PICKER_CARD_GAP
    button_width = max(1, (panel_width - 2 * padding - gap) // 2)
    left = panel_x + padding + (button_width + gap if grant else 0)
    half_width = button_width // 2
    centre = (
        left + half_width,
        panel_y + panel_height - padding - PORTAL_PICKER_BUTTON_HEIGHT // 2,
    )
    return centre, half_width


# The grant button's lit face, well inside its edge and around its label.
PORTAL_PICKER_LIT_GRANT_PIXELS = 1_000


def portal_picker_grant_lit(frame: Path) -> bool:
    """Whether the picker's grant button shows its lit face: armed, and no
    longer standing inactive while the question settles."""
    width, height, _ = ppm_image(frame)
    (x, y), half_width = _portal_picker_button(width, height, grant=True)
    half_height = PORTAL_PICKER_BUTTON_HEIGHT // 2
    return (
        ppm_region_color_count(
            frame,
            WINDOW_FOCUSED_BUTTON_COLOR,
            left=x - half_width + 4,
            top=y - half_height + 3,
            right=x + half_width - 4,
            bottom=y + half_height - 3,
            tolerance=2,
        )
        > PORTAL_PICKER_LIT_GRANT_PIXELS
    )


def grant_portal_picker(guest: Guest, frame: Path) -> None:
    _click_picker_button(guest, frame, grant=True)


def cancel_portal_picker(guest: Guest, frame: Path) -> None:
    """Click Cancel with the pointer instead of sending Escape: an Escape ack only proves the
    keyboard saw the key, whereas the desktop may still withhold it from a newly enabled question.
    """
    _click_picker_button(guest, frame, grant=False)


def _click_picker_button(guest: Guest, frame: Path, *, grant: bool) -> None:
    width, height, _ = ppm_image(frame)
    centre, _ = _portal_picker_button(width, height, grant=grant)
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(
        guest, desktop_point(outputs, 0, centre), pointer_bounds, settle=0.2
    )
    click_left_after_guest_acknowledges(guest)


def approve_portal_picker(guest: Guest, picker: Path, choice: int = 0) -> None:
    width, height, _ = ppm_image(picker)
    panel_x, panel_y, panel_width, panel_height, padding = _portal_picker_panel(
        width, height
    )
    card = (
        panel_x + padding + (panel_width - 2 * padding) // 2,
        panel_y
        + PORTAL_PICKER_HEADER
        + choice * (PORTAL_PICKER_CARD_HEIGHT + PORTAL_PICKER_CARD_GAP)
        + PORTAL_PICKER_CARD_HEIGHT // 2,
    )
    outputs, pointer_bounds = guest_pointer_space(guest)
    # Uses known picker geometry directly instead of relative-steering screendumps: on a loaded
    # two-card picker, per-step monitor screendumps stalled the guest past the generation exchange
    # deadline and test tablet ordering rather than consent.
    place_pointer_with_relative_mouse(
        guest, desktop_point(outputs, 0, card), pointer_bounds, settle=0.2
    )
    click_left_after_guest_acknowledges(guest)
    # Selection alone is deliberately not consent. Leave one scanned-out
    # frame standing between the card and the separate confirmation press.
    selected = guest.work / f"portal-selected-{uuid.uuid4().hex}.ppm"
    guest.hmp(f"screendump {selected}")
    confirm, _ = _portal_picker_button(width, height, grant=True)
    place_pointer_with_relative_mouse(
        guest, desktop_point(outputs, 0, confirm), pointer_bounds, settle=0.2
    )
    click_left_after_guest_acknowledges(guest)


def begin_approved_screencast(
    guest: Guest,
    desktop_uid: str,
    address: str,
    *,
    source_types: int = 1,
    choice: int = 0,
    accept_transport_close: bool = False,
    require_changing_pixels: bool = True,
    owner=None,
    bridge=None,
    name: str,
) -> tuple[dict[str, str], dict[str, object]]:
    baseline, _, _ = portal_pointer_on_primary(guest, name)
    arguments = [
            "screencast",
            "--types",
            str(source_types),
            "--cursor-mode",
            "2",
            *(["--accept-transport-close"] if accept_transport_close else []),
        ]
    if owner is None:
        client = start_portal_client(guest, desktop_uid, address, arguments)
    else:
        deadline = current_deadline()
        if deadline is None or bridge is None:
            raise RuntimeError("owned ScreenCast startup requires its bridge and operation deadline")
        client = owner.start(bridge, address, arguments, deadline=deadline)
    picker = portal_picker_frame(guest, client, baseline, f"{name}-picker")
    state = read_portal_client_state(guest, client)
    require(
        state.get("preapproval_remote_refused") is True,
        "OpenPipeWireRemote succeeded before the user approved a source",
        "create no PipeWire graph or remote until the Start picker is confirmed",
        f"cat {client['state']}",
    )
    approve_portal_picker(guest, picker, choice)
    streaming = await_portal_client(
        guest,
        client,
        lambda value: portal_stream_is_ready(
            value, require_changing_pixels=require_changing_pixels
        ),
        (
            "a negotiated, changing PipeWire stream"
            if require_changing_pixels
            else "a negotiated PipeWire stream of a possibly static source"
        ),
    )
    identity = client["stream_observations"].require_identity(streaming)
    identity.producer.require_current(guest)
    return client, streaming


def arm_screencast_marker(guest, client, *, deadline):
    """Arm one fresh marker before its caller issues the terminal print."""
    with operation_scope(deadline, guest=guest):
        before = read_portal_client_state(guest, client)
        if before.get("phase") != "streaming":
            raise RuntimeError("a capture marker requires the standing approved stream")
        identity = client["stream_observations"].require_identity(before)
        marker = StreamMarker(identity, CaptureMarker(uuid.uuid4().hex), before["frames"])
        path = client["state"] + ".marker"
        guest.ssh("sudo -u seedtest sh -c " + shlex.quote(
            "umask 077; printf %s " + shlex.quote(marker.token) + " > " + shlex.quote(path + ".new")
            + " && mv -- " + shlex.quote(path + ".new") + " " + shlex.quote(path)))
        await_portal_client(guest, client,
            lambda value: value.get("marker_armed") == marker.token and value.get("marker_match") is None,
            "the original capture consumer arming the fresh marker", timeout=deadline.remaining)
        return marker


def await_screencast_marker(guest, client, marker, *, deadline):
    with operation_scope(deadline, guest=guest):
        return await_portal_client(guest, client, marker.observed,
            "a newly produced sample containing the post-outcome marker", timeout=deadline.remaining)


def close_portal_session(guest: Guest, client: dict[str, str]) -> dict[str, object]:
    prepare_portal_stream_teardown(guest, client)
    guest.ssh(f"touch {shlex.quote(client['state'] + '.close')}")
    closed = await_portal_client(
        guest,
        client,
        lambda value: value.get("phase") == "closed",
        "Session.Close and its one Closed signal",
    )
    observations = client.get("stream_observations")
    if observations is not None:
        identity = observations.require_identity(closed)
        deadline = current_deadline()
        await_condition(lambda: process_retired(guest, identity.producer), bool,
            boundary="the original ScreenCast consumer being reaped after Session.Closed",
            seconds=deadline.remaining if deadline is not None else ACTION_OUTCOME_TIMEOUT)
        # Closed precedes the GStreamer finally block. Re-read only after the
        # exact birth is reaped, so a failure during teardown stays a failure.
        final = read_portal_client_state(guest, client)
        if final.get("phase") != "closed" or observations.require_identity(final) != identity:
            raise RuntimeError("the original ScreenCast consumer has no final closed publication")
        return final
    return closed


def prepare_portal_stream_teardown(
    guest: Guest, client: dict[str, str]
) -> dict[str, object]:
    """Keep consuming while finishing any native pixel access before teardown."""
    guest.ssh(f"touch {shlex.quote(client['state'] + '.drain')}")
    return await_portal_client(
        guest,
        client,
        lambda value: value.get("draining") is True,
        "its media consumer becoming safe to tear down",
    )

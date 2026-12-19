from __future__ import annotations

from . import account_locations as locations

from pathlib import Path
from vm_transport import ACKNOWLEDGED_QCODE_TO_EVDEV, RelativeInputIdentity
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .application_operations import ProcessIdentity
from .journal import journal_events, wait_for_journal
from .operation import Deadline, operation_scope
from .keyboard import (
    press_key_after_guest_acknowledges,
    press_print,
)
from .pointer import send_pointer_motion
from .visual import (
    changed_pixels_above_the_bar,
    frames_differ_beyond_the_caret_and_clock,
    scanout_area_above_the_bar,
    settle_frame,
)
from .visual_constants import ACTION_OUTCOME_TIMEOUT

PICTURE_SAVER = "picture-saver"
BROKER_READY = re.compile(r'"event"\s*:\s*"ready"')
PICTURE_SAVE = re.compile(r"\bpicture_save_(started|ended) capture=([0-9]+)\b")


def picture_saves_in_flight(journal: str) -> set[str]:
    """Tracks active Print saves from decision through saver exit (busy guests may launch the saver
    only after logging the copy). Ignores lines before the latest BROKER_READY because a restarted
    broker never logged exits for prior savers.
    """
    lines = journal.splitlines()
    ready = [index for index, line in enumerate(lines) if BROKER_READY.search(line)]
    current = "\n".join(lines[ready[-1] + 1:] if ready else lines)
    def pids(event):
        return {record.get("pid", "") for record in journal_events(current, event)
                if record.get("application_id") == PICTURE_SAVER}
    saves = {"started": set(), "ended": set()}
    for match in PICTURE_SAVE.finditer(current):
        saves[match.group(1)].add("capture " + match.group(2))
    return ((pids("application_process_started") - pids("application_process_exited"))
            | (saves["started"] - saves["ended"]))


def await_picture_saves_finished(guest: Guest) -> None:
    """Waits until no Print saver is running, because Print ignores requests while its held frame
    belongs to an active saver (which can outlive the tool UI on busy guests; batch logging records
    saver start before the encoded copy).
    """
    journal, settled = wait_for_journal(
        guest, "", lambda value: not picture_saves_in_flight(value), ACTION_OUTCOME_TIMEOUT)
    require(
        settled,
        f"picture save {sorted(picture_saves_in_flight(journal))} never ended, so Print"
        " cannot open the snipping tool again",
        "inspect the picture saver and the broker's held-frame capture",
        "journalctl -t seeddesk -o cat | grep picture-saver",
    )


def open_snipping_tool(
    guest: Guest,
    *,
    baseline: Path | None = None,
    name: str | None = None,
    interval: float = 0.5,
    deadline_seconds: float = ACTION_OUTCOME_TIMEOUT,
) -> Path:
    """Waits for the modal veil scanout after press_print: evdev ack only proves USB keyboard
    delivery, whereas rendering is async and keyboard/pointer queues are independent so later input
    could otherwise overtake the shortcut.
    """
    await_picture_saves_finished(guest)
    if baseline is None:
        sequence = getattr(guest, "snipping_tool_sequence", 0)
        guest.snipping_tool_sequence = sequence + 1
        if name is None:
            name = f"snipping-tool-open-{sequence}"
        baseline = guest.work / f"{name}-before.ppm"
        guest.hmp(f"screendump {baseline}")
    elif name is None:
        name = "snipping-tool-open"
    above_the_bar = scanout_area_above_the_bar(baseline)
    press_print(guest)
    visible = settle_frame(
        guest,
        name,
        lambda frame: changed_pixels_above_the_bar(baseline, frame)
        > above_the_bar // 4,
        interval=interval,
        deadline_seconds=deadline_seconds,
    )
    changed = changed_pixels_above_the_bar(baseline, visible)
    require(
        changed > above_the_bar // 4,
        f"the Print key changed only {changed} of {above_the_bar} pixels, so it drew no"
        " snipping tool over the screen",
        "inspect the generation's Print shortcut and the veil its scene declares",
        f"open {baseline} and {visible}",
    )
    return visible


def press_snipping_key(guest: Guest, key: str) -> None:
    """Press one modal tool key without mixing transports into typed text."""
    evdev_code = ACKNOWLEDGED_QCODE_TO_EVDEV.get(key)
    require(
        evdev_code is not None,
        f"the VM harness has no acknowledged snipping-tool key named {key}",
        "add its QEMU qcode and Linux evdev position together",
        "inspect ACKNOWLEDGED_QCODE_TO_EVDEV",
    )
    assert evdev_code is not None
    press_key_after_guest_acknowledges(guest, key, evdev_code)


def press_snipping_key_before_pointer(
    guest: Guest,
    key: str,
    baseline: Path,
    name: str,
) -> Path:
    """Apply a modal key and fence its redraw before another device acts."""
    press_snipping_key(guest, key)
    visible = settle_frame(
        guest,
        name,
        lambda frame: frames_differ_beyond_the_caret_and_clock(baseline, frame),
    )
    require(
        frames_differ_beyond_the_caret_and_clock(baseline, visible),
        f"the snipping tool did not visibly apply key {key} before pointer input",
        "redraw the selected snipping mode after handling its physical key",
        f"open {baseline} and {visible}",
    )
    return visible


def probe_inactive_pointer_then_reactivate(
    guest: Guest, delta_x: int, delta_y: int, *, deadline: Deadline,
    logind_session: str | None = None,
    input_identity: RelativeInputIdentity | None = None,
) -> None:
    """Fences the inactive mouse packet via the guest observer's separate evdev reader (HMP only
    acks QEMU's queue, while the observer stays alive across libinput release) before activating
    SeedDesk's exact logind session (parallel desktop owns keyboard).
    """
    if logind_session is not None and (
            type(logind_session) is not str or re.fullmatch(r"[A-Za-z0-9_-]+", logind_session) is None):
        raise ValueError("reactivation requires one exact retained logind session")

    def require_observer():
        if input_identity is not None:
            guest.input_state_follower.require_relative_identity(input_identity)
            ProcessIdentity(input_identity.pid, input_identity.start_ticks).require_current(guest)

    with operation_scope(deadline, guest=guest) as bound:
        require_observer()
        send_pointer_motion(guest, delta_x, delta_y)
        available, delivered = guest.wait_for_relative_pointer_delivery(bound.remaining)
        require(
            available and delivered,
            "the guest kernel did not acknowledge the inactive relative-mouse probe",
            "inspect the persistent evdev observer before reactivating SeedDesk",
            "inspect input-state-stream.log and the retained QEMU serial log",
        )
        require_observer()
        if logind_session is None:
            guest.ssh(
                locations.expand("scope=$(sudo cat @LOGIN_SESSION_PATH@); "
                'unit=${scope##*/}; session=${unit#session-}; session=${session%.scope}; '
                'sudo loginctl activate "$session"')
            )
        else:
            guest.ssh("sudo loginctl activate -- " + shlex.quote(logind_session))


def snip(guest: Guest, mode: str) -> None:
    """Opens snipping tool and drives non-rectangle modes by key (rectangle drags live in
    full_shell_input_experiments.py). In vkms mode there is no QEMU display device so HMP screendump
    is a static placeholder; keeping Print, mode key, and Return on the same physical keyboard uses
    FIFO order as the fence.
    """
    modes = {"region": "1", "window": "2", "screen": "3", "everything": "4"}
    if getattr(getattr(guest, "args", None), "mode", None) == "vkms":
        await_picture_saves_finished(guest)
        press_print(guest)
    else:
        open_snipping_tool(guest)
    press_snipping_key(guest, modes[mode])
    press_snipping_key(guest, "ret")


# How long the bar says what became of a recording, mirrored from the
# generation's RECORDING_NOTICE_SECONDS.
RECORDING_NOTICE_SECONDS = 6

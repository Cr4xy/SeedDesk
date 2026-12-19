"""Interactive guest exchange primitives shared with the Mutator VM lab."""

from __future__ import annotations

import base64
from collections.abc import Callable
from dataclasses import dataclass
import json
from pathlib import Path
import shlex
import time
_REAL_TIME = time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from host_pressure import dilated
import atomic_file
import private_directories
from vm_transport import TransportMetrics, timed_step

from .margins import MarginKind, bounded_wait
from .operation import Deadline, OperationExpired, current_deadline, operation_scope, suspend_operation
from .semantic_operations import AimedPoint, Navigator, PressReceipt, Selector
from .application_operations import ApplicationInstance, ApplicationObserver
from .causal_trace import ActionDeadline
from .causal_wait import await_condition
from .core import require
from .configuration import Clock, SYSTEM_CLOCK
from .journal import journal_snapshot, wait_for_guest_path, wait_for_journal
from .keyboard import (RELEASE_READ, await_broker_read_pointer_buttons, search_start_menu, press_key,
                       type_text)
from .pointer import (
    click_left_after_guest_acknowledges,
    click_pointer_button_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    latest_wayland_socket,
    prepare_pointer_at,
)
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .visual import await_dialog_settled_after_pick, settle_frame, widget_picker_caption
from .wait_evidence import wait_evidence


# Collector rejects torn inventories if visible sources or windows change mid-read; temporary by
# construction, so retry only this refusal (fail fast on all others).
INVENTORY_COLLECTION_RACE = (
    "the visible semantic UI source set changed while it was being collected"
)
# Broker collects one inventory at a time and bounds the wait; the slot frees as soon as the rival
# reader leaves.
INVENTORY_COLLECTION_BUSY = "another semantic UI inventory is already being collected"
# End of the bounded wait when the generation never answered (starved guest); must stay named
# distinctly from BUSY so callers do not wait on a rival collection.
INVENTORY_COLLECTION_EXPIRED = (
    "the active desktop generation did not answer this semantic UI inventory within"
)
# Per-CLI call timeout (dilated by contention); display-change layout on a starved guest can exceed
# 10 s and get killed with no answer, so retry.
INVENTORY_CALL_SECONDS = 10.0
# How long one read may spend riding out those temporary answers before it
# reports that the inventory is unavailable.
INVENTORY_READ_SECONDS = 30.0
TIMEOUT_EXIT_STATUS = 124


def semantic_ui_inventory(
    guest: Guest,
    deadline_seconds: float = INVENTORY_READ_SECONDS,
    *,
    within_seconds: float | None = None,
) -> dict:
    """Retries the 4 temporary states (race, busy, expired, call timeout) and fails immediately on
    any other exit. `deadline_seconds` is dilated for host pressure, whereas `within_seconds` is an
    already-dilated outer remainder used verbatim to avoid double-stretching.
    """
    budget = (
        dilated(deadline_seconds) if within_seconds is None else max(0.0, within_seconds)
    )
    with bounded_wait(MarginKind.SEMANTIC_UI, budget) as wait:
        attempts = 0
        while True:
            # Keep the full dilated per-call timeout rather than clamping to the caller's remaining
            # window; shortening it kills a slow but healthy collector with no answer.
            call_seconds = max(1, round(dilated(INVENTORY_CALL_SECONDS)))
            with timed_step(guest, "semantic_ui_read"):
                answer = guest.ssh(
                    f"timeout {call_seconds} /opt/seeddesk/seeddeskctl ui-inventory",
                    check=False,
                )
            metrics = getattr(guest, "transport_metrics", None)
            if isinstance(metrics, TransportMetrics):
                metrics.semantic_ui_read_bytes += len(answer.stdout or "")
            attempts += 1
            try:
                inventory = json.loads(answer.stdout) if answer.returncode == 0 else {}
            except json.JSONDecodeError:
                inventory = {}
            if answer.returncode == 0 and isinstance(inventory, dict):
                wait.matched = True
                return inventory
            stderr = answer.stderr or ""
            unanswered = (
                answer.returncode == TIMEOUT_EXIT_STATUS
                and not (answer.stdout or "").strip()
                and not stderr.strip()
            )
            temporary = (
                INVENTORY_COLLECTION_RACE in stderr
                or INVENTORY_COLLECTION_BUSY in stderr
                or INVENTORY_COLLECTION_EXPIRED in stderr
                or unanswered
            )
            if not temporary or wait.expired:
                break
            time.sleep(0.2)
    detail = answer.stderr or answer.stdout
    if unanswered:
        detail = (
            f"the generation did not answer within the {call_seconds} second call "
            "bound, and the deadline for waiting on it has passed"
        )
    require(
        False,
        f"the installed semantic UI inventory returned no JSON snapshot in {attempts} "
        f"collection(s): {detail!r}",
        "carry one bounded generation/provider inventory through the broker control socket",
        "/opt/seeddesk/seeddeskctl ui-inventory; journalctl -t seeddesk -o cat",
    )
    raise AssertionError("require did not raise")


def desktop_label_matches(node_label: object, wanted: str) -> bool:
    """Matches exact shell labels or "<wanted>: <current value>" for bar system-status buttons whose
    reading changes dynamically.
    """
    return node_label == wanted or (
        isinstance(node_label, str) and node_label.startswith(f"{wanted}: ")
    )


def inventory_node_pointer(
    guest: Guest, node: dict
) -> tuple[tuple[int, int], tuple[int, int, int, int]]:
    spans = node.get("region", {}).get("spans", [])
    require(
        bool(spans),
        "the press-capable semantic node carried no provider region",
        "retain the exact nonempty region the point provider reports",
        "/opt/seeddesk/seeddeskctl ui-inventory",
    )
    rectangle = spans[0].get("rectangle", {})
    scene_x = int(rectangle.get("x", 0)) + int(rectangle.get("width", 0)) // 2
    scene_y = int(rectangle.get("y", 0)) + int(rectangle.get("height", 0)) // 2
    return scene_pointer(guest, scene_x, scene_y)


def _rectangles(node: dict) -> list[tuple[int, int, int, int]]:
    return [(int(rectangle.get("x", 0)), int(rectangle.get("y", 0)),
             int(rectangle.get("width", 0)), int(rectangle.get("height", 0)))
            for span in (node.get("region") or {}).get("spans") or []
            for rectangle in (span.get("rectangle") or {},)]


#: The closest the points tried for a neutral point come to one another, in
#: scene units (eight pixels): a free place narrower or lower than this is
#: not looked for.
NEUTRAL_FINEST_STEP = 8 * 1024

#: How many shell nodes and how many application sources the refusal of a
#: desktop without a neutral point names, and how much of each label.
NEUTRAL_REFUSAL_SHOWN = 16
NEUTRAL_REFUSAL_LABEL = 40


def _listed(shell_nodes: list[dict], applications: list[dict]) -> str:
    """Formats surfaces in pixels (width x height + left + top) because failed runs keep no
    inventory, leaving the refusal as the only record.
    """
    def pixels(rectangle: tuple[int, int, int, int]) -> str:
        left, top, width, height = (value // 1024 for value in rectangle)
        return f"{width}x{height}+{left}+{top}"

    def some(entries: list[str]) -> str:
        more = len(entries) - NEUTRAL_REFUSAL_SHOWN
        return (", ".join(entries[:NEUTRAL_REFUSAL_SHOWN]) or "nothing") + (f" and {more} more" if more > 0 else "")

    shell = []
    for node in shell_nodes:
        rectangles = _rectangles(node)
        shell.append(f"{node.get('role')} {str(node.get('label'))[:NEUTRAL_REFUSAL_LABEL]!r} "
                     + (pixels(rectangles[0]) if rectangles else "without a region"))
    windows = []
    for source in applications:
        nodes = source.get("nodes", [])
        rectangles = [rectangle for node in nodes for rectangle in _rectangles(node)]
        entry = f"{source.get('application_id')} window {source.get('window')} with {len(nodes)} node(s)"
        if rectangles:
            left = min(rectangle[0] for rectangle in rectangles)
            top = min(rectangle[1] for rectangle in rectangles)
            right = max(rectangle[0] + rectangle[2] for rectangle in rectangles)
            bottom = max(rectangle[1] + rectangle[3] for rectangle in rectangles)
            entry += " within " + pixels((left, top, right - left, bottom - top))
        windows.append(entry)
    return f"the shell listed {some(shell)}; the applications listed {some(windows)}"


def neutral_scene_point(inventory: dict) -> tuple[int, int]:
    """Finds a deterministic point outside all app nodes (including behind curtains) and shell
    controls so apps do not freeze hovered lists and modals are not hit; windows are never ground.
    Searches bar, background, overlay, and output grounds coarse-to-fine down to
    NEUTRAL_FINEST_STEP.
    """
    shell = [source for source in inventory.get("sources", [])
             if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    applications = [source for source in inventory.get("sources", [])
                    if source.get("application_id") != "seeddesk-desktop"]
    shell_nodes = [node for source in shell for node in source.get("nodes", [])]
    grounds = {"output", "background", "bar", "overlay"}
    outputs = {rectangle for node in shell_nodes if node.get("role") == "output"
               for rectangle in _rectangles(node)}
    occupied = [rectangle for node in shell_nodes if node.get("role") not in grounds
                for rectangle in _rectangles(node)
                if node.get("role") == "window" or rectangle not in outputs]
    occupied += [rectangle for source in applications for node in source.get("nodes", [])
                 for rectangle in _rectangles(node)]

    def free(x: int, y: int) -> bool:
        return not any(left <= x < left + width and top <= y < top + height
                       for left, top, width, height in occupied)

    def points(closer: int):
        seen = set()
        for role in ("bar", "background", "overlay", "output"):
            for node in shell_nodes:
                if node.get("role") != role:
                    continue
                for left, top, width, height in _rectangles(node):
                    step = max(1024, min(width, height) // 2) // closer
                    # An output and its background are one rectangle, and so
                    # are an output and its overlay: that grid is tried once.
                    grid = (role == "bar", left, top, width, height)
                    if (closer > 1 and step < NEUTRAL_FINEST_STEP) or grid in seen:
                        continue
                    seen.add(grid)
                    rows = (top + height // 2,) if role == "bar" else range(top + step // 2, top + height, step)
                    for y in rows:
                        for x in range(left + step // 2, left + width, step):
                            yield x, y

    closer = 1
    while True:
        tried = False
        for x, y in points(closer):
            tried = True
            if free(x, y):
                return x, y
        if not tried:
            break
        closer *= 2
    require(
        False,
        "no point of the desktop lies outside every application window and shell control, "
        f"so the pointer cannot be taken off the control it rests on ({_listed(shell_nodes, applications)})",
        "leave part of a shell bar or of the desktop background uncovered while a case presses controls",
        "/opt/seeddesk/seeddeskctl ui-inventory",
    )
    raise AssertionError("require did not raise")


def _withdraw_pointer(guest: Guest) -> None:
    """Moves the pointer to neutral_scene_point because applications hold lists still while hovered,
    preventing controls from updating during waits.
    """
    with timed_step(guest, "pointer_withdrawal"):
        inventory = semantic_ui_inventory(guest, within_seconds=_interaction_deadline().remaining)
        point, bounds = scene_pointer(guest, *neutral_scene_point(inventory))
        prepare_pointer_at(guest, point, bounds)


def scene_pointer(
    guest: Guest, scene_x: int, scene_y: int
) -> tuple[tuple[int, int], tuple[int, int, int, int]]:
    """Map one desktop scene point (1/1024 pixel units) to the real absolute pointer."""
    outputs, pointer_bounds = guest_pointer_space(guest)
    for output, space in outputs.items():
        left, top, width, height = space["guest_rectangle"]
        left *= 1024
        top *= 1024
        right = left + width * 1024
        bottom = top + height * 1024
        if left <= scene_x < right and top <= scene_y < bottom:
            _, _, snapshot_width, snapshot_height = space["snapshot"]
            x = (scene_x - left) * snapshot_width // max(width * 1024, 1)
            y = (scene_y - top) * snapshot_height // max(height * 1024, 1)
            return desktop_point(outputs, output, (x, y)), pointer_bounds
    require(
        False,
        "the provider region for a visible semantic node lies outside every output",
        "translate application regions through the canonical window origin into desktop scene space",
        "/opt/seeddesk/seeddeskctl ui-inventory; "
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
    )
    raise AssertionError("require did not raise")


def wait_inventory_node(guest: Guest, app: str, role: str, label: str,
                        **state: bool) -> dict:
    return wait_control(guest, Selector(app, role, label), **state)


def wait_control(guest: Guest, selector: Selector, **state: bool) -> dict:
    with operation_scope(_interaction_deadline(), guest=guest) as deadline:
        return _semantic_navigator(guest).control(selector, deadline, **state)


def inventory_controls(guest: Guest, app: str, *, role: str | None = None,
                       window: int | None = None, within_seconds: float | None = None) -> list[dict]:
    deadline = _interaction_deadline()
    if within_seconds is not None:
        deadline = deadline.cap(within_seconds, dilate=False)
    with operation_scope(deadline, guest=guest) as deadline:
        return _semantic_navigator(guest).controls(app, deadline, role=role, window=window)


def _interaction_deadline() -> Deadline:
    default_clock = SYSTEM_CLOCK if time is _REAL_TIME else Clock(time.monotonic, time.sleep)
    return current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT, clock=default_clock)


def _semantic_navigator(guest: Guest) -> Navigator:
    authority = getattr(guest, "observation_authority", None)
    return Navigator(lambda deadline: semantic_ui_inventory(
        guest, within_seconds=deadline.remaining
    ), observation=authority.capture() if authority is not None else None)


def _navigation_click(guest: Guest, physical_button: str, deadline: Deadline) -> None:
    """Waits until the desktop reads the button release before returning, because pointer withdrawal
    uses another device and moving early turns the press into a drag or misses the control. On
    timeout, leaves the pointer on the control and fails with the operation deadline.
    """
    with timed_step(guest, "navigation_click"):
        _deliver_navigation_click(guest, physical_button, deadline)
        # A wait cannot start on a spent budget, and the pointer may not leave
        # on a release nobody saw read.
        remaining, unread = deadline.remaining, None
        if remaining > 0:
            try:
                await_broker_read_pointer_buttons(guest, remaining)
                return
            except ActionDeadline as error:
                unread = error
        raise OperationExpired(f"operation deadline expired at {RELEASE_READ}") from unread


def _deliver_navigation_click(guest: Guest, physical_button: str, deadline: Deadline) -> None:
    if physical_button == "left":
        click_left_after_guest_acknowledges(guest, deadline_seconds=deadline.remaining)
    elif physical_button == "right":
        click_pointer_button_after_guest_acknowledges(
            guest, 2, 0x111, "BTN_RIGHT", deadline_seconds=deadline.remaining
        )
    else:
        raise ValueError("navigation requires a left or right physical button")


def _point_confirmation(guest: Guest, app: str, node: dict, deadline: Deadline,
                        inventory: dict | None = None) -> bool:
    with timed_step(guest, "point_confirmation"):
        return _confirm_point(guest, app, node, deadline, inventory)


@dataclass(frozen=True)
class PickMarkers:
    """Probe state files: `finished` signals completion while `cancelled` (desktop event) or `error`
    (probe failure) gives the reason. All three must be named and read together (enforced by
    scripts/widget_pick_check.py in make tree-check).
    """
    finished: str
    cancelled: str
    error: str


def pick_markers(state: str) -> PickMarkers:
    return PickMarkers(f"{state}/finished", f"{state}/cancelled", f"{state}/error")


@dataclass(frozen=True)
class PickOutcome:
    finished: bool
    cancelled: str | None
    error: str | None

    def reason(self) -> str:
        reasons = []
        if self.cancelled is not None:
            reasons.append("SeedDesk cancelled the pick: " + (self.cancelled or "it gave no reason"))
        if self.error is not None:
            reasons.append(self.error or "the probe failed without a reason")
        return "; ".join(reasons)


def read_pick_outcome(guest: Guest, markers: PickMarkers) -> PickOutcome:
    """Reads `finished`, `cancelled`, and `error` in one SSH call; probe writes `cancelled`/`error`
    before `finished`, so seeing `finished` guarantees its reason is already present.
    """
    answer = guest.ssh(
        "for path in " + " ".join(shlex.quote(path) for path in
                                  (markers.finished, markers.cancelled, markers.error))
        + "; do if test -f \"$path\"; then printf 'present '; head -c 512 \"$path\" | base64 -w0; fi; echo; done",
        check=False).stdout or ""
    lines = (answer.splitlines() + ["", "", ""])[:3]

    def text(line: str) -> str | None:
        if not line.startswith("present"):
            return None
        return base64.b64decode(line.removeprefix("present").strip() or b"").decode("utf-8", "replace").strip()

    finished, cancelled, error = (text(line) for line in lines)
    return PickOutcome(finished is not None, cancelled, error)


def require_pick_permitted(inventory: dict) -> None:
    """Fails fast if the desktop is locked (shell `authentication` != `inactive`) or showing a
    polkit/keyring auth modal, since the interaction route forbids point picks then.
    """
    shells = [source for source in inventory.get("sources", [])
              if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    if len(shells) != 1 or not isinstance(shells[0].get("authentication"), dict):
        raise RuntimeError("the desktop's inventory does not say whether it is locked, so a point pick "
                           "cannot be started on it")
    phase = shells[0]["authentication"].get("phase")
    if phase != "inactive":
        raise RuntimeError(f"the desktop is locked (its lock screen is {phase}), and a locked desktop "
                           "refuses every point pick; something locked it during the case")
    for node in shells[0].get("nodes", []):
        modal = (node.get("value") or {}).get("modal") if isinstance(node.get("value"), dict) else None
        identity = modal.get("identity") if isinstance(modal, dict) else None
        if isinstance(identity, str) and identity.startswith(("polkit:", "keyring:")):
            raise RuntimeError(f"the desktop is asking for authentication ({modal.get('title')!r}), and it "
                               "refuses every point pick until that is answered")


#: How soon a point confirmation looks for the picker's caption again after
#: missing it; later looks back off to `settle_frame`'s ordinary interval.
PICKER_FIRST_INTERVAL_SECONDS = 0.05
PICKER_FINISH_POLL_SECONDS = 0.02
PICKER_HIERARCHY_ANSWERED = "widget_pick_hierarchy_answered"


def _confirm_point(guest: Guest, app: str, node: dict, deadline: Deadline,
                   inventory: dict | None = None) -> bool:
    require_pick_permitted(inventory if inventory is not None else
                           semantic_ui_inventory(guest, within_seconds=deadline.remaining))
    # Every click looks the socket up again; the barrier a synchronized read
    # crosses cost 290 ms of each and learns nothing a restart changes.
    socket = latest_wayland_socket(guest, synchronized=False)
    environment = (f"env XDG_RUNTIME_DIR={shlex.quote(str(socket.parent))} "
                   f"WAYLAND_DISPLAY={shlex.quote(socket.name)}")
    uid = guest.ssh("id -u").stdout.strip()
    state = f"/run/user/{uid}/seeddesk-vm-inventory-pick"
    markers = pick_markers(state)
    # An application pick opens on generation-owned window context. Its
    # caption proves modal ownership before the asynchronous client reply
    # supplies any controls. Fence earlier answers before starting this pick.
    answered_before = (journal_snapshot(guest).count(PICKER_HIERARCHY_ANSWERED)
                       if app != "seeddesk-desktop" else None)
    failure = None
    try:
        # Tie probe timeout to deadline.remaining; its 20 s default expired after a 20 s host pause,
        # cancelling the pick and leaving this wait stuck until deadline for a caption that could
        # not arrive.
        probe_seconds = max(1, int(deadline.remaining))
        # Runs via sudo because SeedDesk only permits widget picks from Mutator, Task Manager, or an
        # administrator; records stay readable to the account and cleanup signals via sudo.
        guest.ssh(f"rm -rf {state}; {private_directories.private_directory_command(state)}; "
                  f"setsid sudo -n {environment} /opt/seeddesk/seeddesk-wayland-probe "
                  f"--widget-pick --state-directory {state} --timeout-seconds {probe_seconds} "
                  f"</dev/null >{state}/log 2>&1 & echo $! >{state}/pid")  # atomic-write: exempt the log is the probe's live output; the pid is read only by cleanup, after this command returned
        # wait_for_guest_path dilates the 10 s budget (capped by the operation) because a
        # disk-stalled generation took >5 s just to finish a picker confirmation.
        require(wait_for_guest_path(guest, f"{state}/ready", present=True, seconds=10.0),
                "the inventory reconfirmation picker did not become ready",
                "start point inspection before confirming its selection",
                f"cat {state}/log")
        # The probe's file only acknowledges flushing its request. The caption
        # is rendered by the generation after it acquired modal input ownership.
        # A refused/cancelled picker cannot authorize a confirmation gesture.
        def require_running_picker():
            outcome = read_pick_outcome(guest, markers)
            if outcome.finished:
                reason = outcome.reason()
                raise RuntimeError("the point picker ended before acquiring input"
                                   + (f": {reason}" if reason else ""))

        def picker_owns_input(frame):
            require_running_picker()
            return widget_picker_caption(frame) is not None

        # The caption usually shows within a tenth of a second: a first look
        # half a second later cost every click that half second.
        shown = settle_frame(guest, "inventory-picker-ready", picker_owns_input,
                             deadline_seconds=deadline.remaining,
                             first_interval=PICKER_FIRST_INTERVAL_SECONDS)
        if not picker_owns_input(shown):
            raise RuntimeError("the point picker never acquired visible input ownership")
        if answered_before is not None:
            def hierarchy_answers():
                require_running_picker()
                return journal_snapshot(guest, synchronized=False).count(PICKER_HIERARCHY_ANSWERED)
            await_condition(hierarchy_answers, lambda count: count > answered_before,
                boundary="the pointed application's widget hierarchy",
                seconds=deadline.remaining)
        # Confirm with Return rather than pointer click because secondary-button clicks cancel the
        # picker and Mouse Control can swap physical primary/secondary buttons.
        press_key(guest, "ret")
        # Polled inside the guest, so a fine interval costs one `test` a look.
        if not wait_for_guest_path(guest, markers.finished, present=True, seconds=5.0,
                                   interval=PICKER_FINISH_POLL_SECONDS):
            raise RuntimeError("the point picker did not finish after confirmation")
        ended = read_pick_outcome(guest, markers)
        if ended.cancelled is not None or ended.error is not None:
            raise RuntimeError("the point picker ended without a selection after confirmation: "
                               + ended.reason())
        raw = guest.ssh(f"cat {state}/selection.json", check=False).stdout
        try:
            selection = json.loads(raw)
        except json.JSONDecodeError as error:
            raise RuntimeError("the point provider returned a malformed selection") from error
        if inventory_selection_matches(app, node, selection):
            return True
        # The press that asked for this confirmation repeats it until its
        # deadline; what disagreed is the evidence that press is reported with.
        try:
            reason = inventory_selection_mismatch(app, node, selection)
        except Exception as error:
            reason = f"the difference could not be described: {error}"
        # A later transport timeout can replace the wait's final evidence.
        # Retain the last distinct refusal separately, without field values or
        # another observation/input, so the failed point can still be diagnosed.
        try:
            work = getattr(guest, "work", None)
            if isinstance(work, Path):
                keys = (*SELECTION_MATCH_KEYS, "control_id", "interactive")
                candidates = selection_candidates(app, selection)
                diagnostic = {
                    "reason": reason,
                    "expected_provider": {"application": app, "window": node.get("provider_window"),
                                          "build": node.get("provider_build_id")},
                    "picked_provider": {"application": selection.get("inspection", {}).get("application_id"),
                                        "window": selection.get("window"),
                                        "build": selection.get("inspection", {}).get("build_id")},
                    "expected": {key: node.get(key) for key in keys},
                    "picked": [{key: candidate.get(key) for key in keys} for candidate in candidates[:8]],
                    "picked_omitted": max(0, len(candidates) - 8),
                }
                encoded = json.dumps(diagnostic, sort_keys=True)
                if encoded != getattr(guest, "_inventory_point_mismatch", None):
                    atomic_file.write_text(work / "inventory-point-mismatch.json", encoded)
                    guest._inventory_point_mismatch = encoded
                    # Successful guests retire their artifacts. Keep the same
                    # bounded refusal in the run log even if a later pick works.
                    print(f"VM point confirmation refused: {str(reason)[:2048]}", flush=True)
        except Exception:
            pass  # Diagnostics must preserve the original refusal and deadline.
        wait_evidence("the point picker's pick did not match the hovered control: "
                      + (reason or "no single difference was found"))
        return False
    except BaseException as error:
        failure = error
        raise
    finally:
        # Resource cleanup still runs when the operation's observation budget
        # expires. It never grants another opportunity to send an action.
        try:
            with suspend_operation(), operation_scope(Deadline.after(5.0, clock=deadline.clock)):
                guest.ssh(f"test ! -f {state}/pid || sudo -n kill $(cat {state}/pid) 2>/dev/null || true")
        except BaseException as cleanup_error:
            if failure is None:
                raise
            failure.add_note(f"point picker cleanup also failed: {cleanup_error}")


def _position_control(guest: Guest, node: dict) -> AimedPoint:
    with timed_step(guest, "pointer_positioning"):
        point, bounds = inventory_node_pointer(guest, node)
        prepare_pointer_at(guest, point, bounds)
    # The mapper rounds through the output pixel grid. Retaining the region's
    # ideal centre instead would authorize a later layout the pointer misses.
    return AimedPoint.from_pointer(point)


#: The status line File Explorer's window shows while it answers a program's
#: file question, naming the program that asked.
FILE_QUESTION_STATUS_PREFIX = "Asked for by "


def file_question_window(node: dict, inventory: dict | None) -> int | None:
    window = node.get("provider_window")
    if window is None or inventory is None:
        return None
    for source in inventory.get("sources", []):
        if source.get("application_id") != "file-explorer" or source.get("window") != window:
            continue
        if any(item.get("role") == "status"
               and str(item.get("label", "")).startswith(FILE_QUESTION_STATUS_PREFIX)
               for item in source.get("nodes", [])):
            return int(window)
    return None


class PickedTarget:
    """Waits out post-pick settlement before returning: the picker takes keyboard focus, causing
    File Explorer file dialogs to hold pointer/touch/pen input and desktop pickers (print, share,
    screenshot, wallpaper) to render inactive until settled, losing immediate presses.
    """

    def __init__(self, guest: Guest, application: str, deadline: Deadline,
                 navigator: Navigator):
        self._guest = guest
        self._application = application
        self._deadline = deadline
        self._navigator = navigator

    def confirm(self, node: dict) -> bool:
        return self.settled(node, _point_confirmation(self._guest, self._application, node,
                                                      self._deadline,
                                                      inventory=self._navigator.latest))

    def settled(self, node: dict, confirmed: bool) -> bool:
        if not confirmed:
            return False
        window = file_question_window(node, self._navigator.latest)
        if window is not None:
            await_dialog_settled_after_pick(self._guest, window, "question-settled-after-pick",
                                            deadline_seconds=self._deadline.remaining)
        elif self._application == "seeddesk-desktop":
            selector = Selector.from_node(self._application, node)
            await_condition(
                lambda: self._navigator.current(selector, self._deadline,
                                                enabled=True, supports_press=True),
                lambda found: found is not None,
                boundary=f"the desktop's {node.get('role')} {node.get('label')!r} "
                         "offering its press again once the point pick ended",
                seconds=self._deadline.remaining)
        return True


def _press_selected_control(guest: Guest, selector: Selector, deadline: Deadline,
                            *, complete=None, describe=None,
                            physical_button="left") -> dict | PressReceipt:
    navigator = _semantic_navigator(guest)
    picked = PickedTarget(guest, selector.application, deadline, navigator)
    return navigator.press(
        selector, deadline, position=lambda node: _position_control(guest, node),
        confirm=picked.confirm,
        withdraw=lambda: _withdraw_pointer(guest),
        inject=lambda: _navigation_click(guest, physical_button, deadline),
        complete=complete, describe=describe,
    )


def press_control(guest: Guest, selector: Selector, *,
                  complete: Callable[[dict, dict], bool],
                  describe: Callable[[dict], str] | None = None,
                  physical_button: str = "left") -> dict:
    with operation_scope(_interaction_deadline(), guest=guest) as deadline:
        result = _press_selected_control(guest, selector, deadline, complete=complete,
                                         describe=describe, physical_button=physical_button)
        assert isinstance(result, dict)
        return result


def type_into_control(guest: Guest, selector: Selector, text: str, *, replace: bool = False) -> None:
    with operation_scope(_interaction_deadline(), guest=guest) as deadline:
        node = _semantic_navigator(guest).control(selector, deadline,
                                                 enabled=True, supports_press=True)
        selected = Selector.from_node(selector.application, node)
        _press_selected_control(
            guest, selected, deadline,
            complete=lambda before, after: bool(selected.matching(after, focused=True)),
        )
        _require_canonical_keyboard_focus(guest, selected, deadline)
        if replace:
            press_key(guest, "ctrl-a")
            _require_canonical_keyboard_focus(guest, selected, deadline)
        type_text(guest, text)


def _require_canonical_keyboard_focus(guest: Guest, selected: Selector, deadline: Deadline) -> None:
    """Refuses a known-wrong destination when canonical window focus disagrees with provider-local
    focus; does not reserve input or prevent focus changes during typing.
    """
    if selected.observation is not None:
        selected.observation.check()
    if selected.window is None:
        # Shell fields have no canonical application window. Its modal input
        # ownership is not represented by the desktop window observation.
        return
    observe = getattr(guest, "observe_desktop", None)
    if not callable(observe):
        raise ValueError("keyboard input to an application control requires canonical window observation")
    deadline.check("checking the canonical keyboard destination")
    value = observe()
    deadline.check("receiving the canonical keyboard destination")
    if selected.observation is not None:
        selected.observation.check()
    if (value.get("schema") != 1 or value.get("windows_complete") is not True
            or value.get("windows_total") != len(value.get("windows", []))):
        raise ValueError("keyboard input requires a complete canonical window observation")
    if value.get("session_id") != selected.session:
        raise RuntimeError("the broker session changed before keyboard input to the selected control")
    windows = [window for window in value["windows"] if window.get("id") == selected.window]
    if (len(windows) != 1 or windows[0].get("application_id") != selected.application
            or windows[0].get("mapped") is not True or windows[0].get("focused") is not True):
        raise RuntimeError("the selected control's canonical window does not have keyboard focus")


def _application_from_menu(guest: Guest, query: str, application: str, *,
                           new_launch: bool, require_window: bool,
                           complete: Callable[[ApplicationInstance, str, str], bool] | None,
                           ready: Callable[[ApplicationInstance], bool] | None,
                           seconds: float) -> tuple[str, ApplicationInstance]:
    if not isinstance(application, str) or not application:
        raise ValueError("an application request requires its canonical application identity")
    deadline = current_deadline() or Deadline.after(
        seconds, clock=Clock(time.monotonic, time.sleep))
    with operation_scope(deadline.cap(seconds), guest=guest) as deadline:
        baseline = journal_snapshot(guest)
        observer = ApplicationObserver(guest)
        before = observer.read(deadline)
        excluded = frozenset(launch["serial"] for launch in before["launches"]) if new_launch else frozenset()
        existing = [] if new_launch else observer.candidates(before, application, require_window=require_window)
        if not existing:
            search_start_menu(guest, query)
        current_journal = baseline

        def observed():
            nonlocal current_journal
            value = observer.read(deadline)
            candidates = observer.candidates(value, application, excluding=excluded, require_window=require_window)
            if not candidates:
                return None
            instance = candidates[0]
            if ready is not None and not ready(instance):
                return None
            current_journal = journal_snapshot(guest, synchronized=False)
            if complete is not None and not complete(instance, baseline, current_journal):
                return None
            # A readiness callback can run SSH/inventory and cross an epoch or
            # close its window. Never accept the identity captured before it.
            return observer.refresh(instance, deadline)

        instance = await_condition(observed, lambda result: result is not None,
                                   boundary=f"observing {application} {'new launch' if new_launch else 'availability'}",
                                   seconds=deadline.remaining, clock=deadline.clock.monotonic,
                                   sleep=deadline.clock.sleep)
        assert instance is not None
        return current_journal, instance


def observe_new_launch_from_menu(guest: Guest, query: str, application: str, *,
                                require_window: bool = True,
                                complete: Callable[[ApplicationInstance, str, str], bool] | None = None,
                                ready: Callable[[ApplicationInstance], bool] | None = None,
                                seconds: float = ACTION_OUTCOME_TIMEOUT) -> tuple[str, ApplicationInstance]:
    """Launches via menu and waits for a new canonical serial (requiring a mapped window of that
    serial unless headless); does not exclude concurrent uncorrelated launches.
    """
    return _application_from_menu(guest, query, application, new_launch=True,
                                  require_window=require_window, complete=complete,
                                  ready=ready, seconds=seconds)


def ensure_application_available(guest: Guest, query: str, application: str, *,
                                 ready: Callable[[ApplicationInstance], bool] | None = None,
                                 seconds: float = ACTION_OUTCOME_TIMEOUT) -> tuple[str, ApplicationInstance]:
    return _application_from_menu(guest, query, application, new_launch=False,
                                  require_window=True, complete=None, ready=ready, seconds=seconds)


# Wait 5 s per dialog close press before re-aiming (up to 3 presses); the final press keeps the
# remaining interaction budget so a broken close control fails on the interaction deadline.
DIALOG_CLOSE_SETTLE_SECONDS = 5.0
DIALOG_CLOSE_PRESSES = 3


def selection_candidates(app: str, selection: dict) -> list[dict]:
    """Slices reply nodes by `desktop_ancestors` so app picks exclude leading shell-owned controls
    (shell buttons, consent curtains, print dialog) and cannot misconfirm them.
    """
    inspection = selection.get("inspection", {})
    nodes = inspection.get("nodes", [])
    ancestors = inspection.get("desktop_ancestors", 0)
    return nodes[:ancestors] if app == "seeddesk-desktop" else nodes[ancestors:]


def selection_provider_matches(app: str, node: dict, selection: dict) -> bool:
    inspection = selection.get("inspection", {})
    return (inspection.get("application_id") == app
            and selection.get("window") == node.get("provider_window")
            and inspection.get("build_id") == node.get("provider_build_id"))


SELECTION_MATCH_KEYS = ("label", "role", "sources", "region")


def inventory_selection_matches(app: str, node: dict, selection: dict) -> bool:
    return selection_provider_matches(app, node, selection) and any(
        candidate.get("interactive") is True
        and all(candidate.get(key) == node.get(key) for key in SELECTION_MATCH_KEYS)
        for candidate in selection_candidates(app, selection)
    )


def inventory_selection_mismatch(app: str, node: dict, selection: dict) -> str | None:
    inspection = selection.get("inspection", {})
    if not selection_provider_matches(app, node, selection):
        return ("it came from {} window {} build {}, not {} window {} build {}".format(
            inspection.get("application_id"), selection.get("window"), inspection.get("build_id"),
            app, node.get("provider_window"), node.get("provider_build_id")))
    interactive = [candidate for candidate in selection_candidates(app, selection)
                   if candidate.get("interactive") is True]
    if not interactive:
        return "it named no interactive control"
    if any(all(candidate.get(key) == node.get(key) for key in SELECTION_MATCH_KEYS)
           for candidate in interactive):
        return None
    closest = max(interactive, key=lambda candidate: sum(
        candidate.get(key) == node.get(key) for key in SELECTION_MATCH_KEYS))
    return "; ".join(
        f"{key} is {json.dumps(closest.get(key), sort_keys=True, default=str)} in the pick "
        f"but {json.dumps(node.get(key), sort_keys=True, default=str)} in the inventory"
        for key in SELECTION_MATCH_KEYS if closest.get(key) != node.get(key))

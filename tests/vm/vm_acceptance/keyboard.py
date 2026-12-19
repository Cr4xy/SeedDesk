from __future__ import annotations

from collections.abc import Callable
from contextlib import contextmanager
from pathlib import Path
from vm_transport import ACKNOWLEDGED_QCODE_TO_EVDEV, TransportMetrics
import time
from typing import TYPE_CHECKING
import weakref

from .core import require
from .margins import MarginKind, bounded_wait
from .configuration import Clock, SYSTEM_CLOCK
from .visual import settle_frame
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .operation import bounded_seconds, cleanup_on_failure, own_resource, release_resource

if TYPE_CHECKING:
    from .guest import Guest

# Default physical hold duration for explicit unacknowledged key taps.
DEFAULT_KEY_HOLD_SECONDS = 0.02

# Wait 200 ms before one early retry so an unhanded QEMU transition can still release before the
# desktop's 600 ms repeat delay. Balanced short presses queue both edges via virtio instead.
INPUT_STATE_EARLY_RETRY_SECONDS = 0.2

# Linux evdev buffers 64 events per reader before SYN_DROPPED discards them (a 52 ms broker stall
# once lost 19 keys); capping at 32 leaves room for another chord. Also wait for routed generation
# answers so typing cannot outrun client delivery.
BROKER_UNREAD_KEY_EVENTS = 32

# How long typing waits for the desktop to read and answer what it already
# typed before going on without that evidence, as a stall budget.
BROKER_KEY_READ_SECONDS = 10.0

# How far before the newest typed edge the broker's newest event from that
# keyboard may lie and still count as having read it: the realtime edge's
# monotonic estimate is bracketed to a millisecond.
BROKER_KEY_READ_TOLERANCE_NS = 1_000_000


def open_start_menu(guest: Guest) -> dict:
    """Send one Super tap and verify the live search control is enabled, since only the menu-routing
    generation state enables it (unlike device delivery or bar pixels). Conformance cases still call
    press_key directly.
    """
    from .interactive import _semantic_navigator
    from .operation import Deadline, current_deadline, operation_scope
    from .semantic_operations import Selector

    deadline = current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT)
    with operation_scope(deadline, guest=guest) as deadline:
        navigator = _semantic_navigator(guest)
        selector = Selector("seeddesk-desktop", "text_field", "Search programs")
        navigator.snapshot(deadline)  # bind the observation session before input
        press_key(guest, "meta_l")
        return navigator.control(selector, deadline, enabled=True, supports_press=True)


def search_start_menu(guest: Guest, query: str) -> None:
    from .operation import Deadline, current_deadline, operation_scope

    deadline = current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT)
    with operation_scope(deadline, guest=guest):
        open_start_menu(guest)
        type_text(guest, query)
        press_key(guest, "ret")


def type_text(guest: Guest, text: str) -> None:
    """Maps characters to physical QEMU positions for the desktop's German (de) QWERTZ xkbcommon
    layout (y/z swapped, brackets via alt_r, dead keys ^ and ` followed by spc). Non-ASCII scalars
    intentionally use Linux Ctrl+Shift+U so the focused client decides support.
    """
    key_names = {
        " ": "spc",
        "!": "shift-1",
        "\"": "shift-2",
        "#": "backslash",
        "$": "shift-4",
        "%": "shift-5",
        "&": "shift-6",
        "'": "shift-backslash",
        "(": "shift-8",
        ")": "shift-9",
        "*": "shift-bracket_right",
        "+": "bracket_right",
        ",": "comma",
        "-": "slash",
        ".": "dot",
        "/": "shift-7",
        ":": "shift-dot",
        ";": "shift-comma",
        "<": "less",
        "=": "shift-0",
        ">": "shift-less",
        "?": "shift-minus",
        "@": "alt_r-q",
        "[": "alt_r-8",
        "\\": "alt_r-minus",
        "]": "alt_r-9",
        "^": "grave_accent spc",
        "_": "shift-slash",
        "`": "shift-equal spc",
        "{": "alt_r-7",
        "|": "alt_r-less",
        "}": "alt_r-0",
        "~": "alt_r-bracket_right",
        "y": "z",
        "Y": "shift-z",
        "z": "y",
        "Z": "shift-y",
    }
    for character in text:
        require(
            character.isprintable(),
            f"VM typed text contains control character {character!r}",
            "send a named physical key for controls",
            "inspect type_text",
        )
        if not character.isascii():
            send_key_transition(guest, "ctrl", True)
            send_key_transition(guest, "shift", True)
            try:
                tap_key(guest, "u")
            finally:
                send_key_transition(guest, "shift", False)
                send_key_transition(guest, "ctrl", False)
            for digit in f"{ord(character):x}":
                press_key(guest, digit)
            press_key(guest, "ret")
            continue
        keys = key_names.get(character, f"shift-{character.lower()}" if character.isupper() else character)
        require(
            character.isalpha() or character.isdigit() or character in key_names,
            f"VM typed text contains unsupported character {character!r}",
            "extend the one explicit HMP key mapping",
            "inspect type_text",
        )
        for key in keys.split():
            press_key(guest, key)


def press_key(guest: Guest, key: str, times: int = 1) -> None:
    """Sends a key or `-`-joined chord via QMP input-send-event (acknowledged evdev down/up when
    input_state_follower is active, balanced unacknowledged otherwise). Leaves already-held
    positions alone so an active hold is not broken.
    """
    for _ in range(times):
        positions = key.split("-")
        if getattr(guest, "input_state_follower", None) is not None:
            unacknowledged = [
                position
                for position in positions
                if position not in ACKNOWLEDGED_QCODE_TO_EVDEV
            ]
            require(
                not unacknowledged,
                f"the VM harness cannot acknowledge QEMU key position(s) "
                f"{unacknowledged!r}",
                "add every position's Linux evdev code before using it",
                "inspect ACKNOWLEDGED_QCODE_TO_EVDEV",
            )
            press_key_chord_after_guest_acknowledges(guest, positions)
            continue
        held_keys = getattr(guest, "held_keys", set())
        fresh = [position for position in positions if position not in held_keys]
        _send_unacknowledged_chord(guest, fresh)


def routed_input_answered(observation: dict) -> bool:
    """Returns whether the desktop generation has adopted answers for all routed broker input
    (settled prefix reaches newest routed event), since broker read precedes focus/routing
    decisions. Returns True when input evidence is absent or unordered.
    """
    value = observation.get("input")
    if not isinstance(value, dict) or not value.get("ordered", False):
        return True
    events = value.get("events") or []
    if not events:
        return True
    latest = (events[-1].get("event") or {}).get("serial")
    settled = (value.get("settled") or {}).get("serial")
    return isinstance(latest, int) and isinstance(settled, int) and settled >= latest


def await_routed_input_answered(guest: Guest, seconds: float) -> bool:
    """Joins the kernel observer's newest key edge to broker device progress before waiting for
    routed answers, because the observer reads evdev independently of libinput. Timeout is non-fatal
    and leaves final judgment to caller evidence.
    """
    from .causal_wait import ConditionExpired, await_condition
    from .operation import Deadline, OperationExpired, current_deadline, operation_scope

    if not callable(getattr(type(guest), "observe_desktop", None)):
        return True

    def answered() -> bool:
        # An ordering aid rather than a check: an observation it cannot read
        # leaves the judgment to the caller's own evidence, as before it.
        try:
            return routed_input_answered(guest.observe_desktop())
        except Exception:
            return True

    parent = current_deadline()
    deadline = (parent.cap(seconds, dilate=False) if parent is not None
                else Deadline.after(seconds, dilate=False))
    try:
        with operation_scope(deadline):
            follower = getattr(guest, "input_state_follower", None)
            if callable(getattr(type(follower), "newest_key_edge", None)):
                edge = follower.newest_key_edge(tuple(ACKNOWLEDGED_QCODE_TO_EVDEV.values()))
                if edge is not None and not await_broker_read_key_edge(guest, *edge, seconds):
                    return False
            await_condition(
                answered, bool,
                boundary="the desktop answering the input already routed",
                seconds=seconds, interval=0.05,
            )
    except (ConditionExpired, OperationExpired):
        return False
    return True


def broker_read_key_edge(observation: dict, kernel_input_id: int, monotonic_ns: int) -> bool | None:
    """Returns whether the broker's newest event for kernel_input_id reached monotonic_ns (on
    libinput's kernel clock), or None if the device is absent from the observation.
    """
    value = observation.get("input") if isinstance(observation, dict) else None
    if not isinstance(value, dict) or not isinstance(value.get("devices"), list):
        return None
    for progress in value["devices"]:
        event = progress.get("event") if isinstance(progress, dict) else None
        if (not isinstance(event, dict) or event.get("kernel_input_id") != kernel_input_id
                or event.get("kind") == "device_removed"):
            continue
        micros = event.get("source_micros")
        return (isinstance(micros, int)
                and micros * 1000 >= monotonic_ns - BROKER_KEY_READ_TOLERANCE_NS)
    return None


def await_broker_read_key_edge(guest: Guest, kernel_input_id: int, monotonic_ns: int,
                               seconds: float) -> bool:
    """Best-effort wait (up to seconds) for broker_read_key_edge; unreadable observations or missing
    devices end the wait, and timeout leaves caller evidence untouched.
    """
    from .causal_wait import ConditionExpired, await_condition

    def read() -> bool:
        try:
            answer = broker_read_key_edge(guest.observe_desktop(), kernel_input_id, monotonic_ns)
        except Exception:
            return True
        return True if answer is None else answer

    try:
        await_condition(
            read, bool,
            boundary="the broker reading the keys already typed",
            seconds=seconds, interval=0.02, max_interval=0.25,
        )
    except ConditionExpired:
        return False
    return True


#: What a press waits for before the pointer may leave its control.
RELEASE_READ = "the desktop reading the release of the press"


def _broker_newest_record(observation: dict, kernel_input_id: int) -> dict | None:
    """Return the broker's newest record for kernel_input_id, or None if missing or removed."""
    value = observation.get("input") if isinstance(observation, dict) else None
    if not isinstance(value, dict) or not isinstance(value.get("devices"), list):
        return None
    for progress in value["devices"]:
        event = progress.get("event") if isinstance(progress, dict) else None
        if (not isinstance(event, dict) or event.get("kernel_input_id") != kernel_input_id
                or event.get("kind") == "device_removed"):
            continue
        return event
    return None


def broker_read_past(observation: dict, kernel_input_id: int, monotonic_ns: int) -> bool | None:
    """Returns whether the device's newest broker record exceeds monotonic_ns in whole microseconds
    (no tolerance). A device whose newest record is its arrival has no stamp (read nothing since);
    returns None if absent or removed.
    """
    event = _broker_newest_record(observation, kernel_input_id)
    if event is None:
        return None
    micros = event.get("source_micros")
    return isinstance(micros, int) and micros > monotonic_ns // 1000


class _ReleaseLook:
    """Holds one poll verdict and diagnostic text for release waits; on a raised or deadline-cut
    look, prepends the last answered observation before the error because wait evidence truncates
    from the end and the error alone omits prior desktop state.
    """

    __slots__ = ("verdict", "saw")

    def __init__(self, verdict: bool | None, saw: str) -> None:
        self.verdict = verdict
        self.saw = saw

    def __str__(self) -> str:
        return self.saw

    @classmethod
    def of(cls, observation: dict, kernel_input_id: int, monotonic_ns: int) -> _ReleaseLook:
        event = _broker_newest_record(observation, kernel_input_id)
        if event is None:
            saw = f"the desktop names no record of kernel input {kernel_input_id}, or shows it removed"
        else:
            saw = (f"the desktop's newest record of kernel input {kernel_input_id}: kind {event.get('kind')!r}, "
                   f"source_micros {event.get('source_micros')!r}; the release is stamped after the press's "
                   f"receipt, {monotonic_ns // 1000}")
        return cls(broker_read_past(observation, kernel_input_id, monotonic_ns), saw)

    @classmethod
    def raised(cls, error: Exception, answered: _ReleaseLook | None) -> _ReleaseLook:
        if answered is None:
            return cls(False, f"the look at the desktop raised {type(error).__name__}: {error}")
        return cls(False, f"{answered}; the look at the desktop then raised {type(error).__name__}: {error}")


def await_broker_read_pointer_buttons(guest: Guest, seconds: float) -> None:
    """Waits for the broker to read the last click's release before a subsequent move on the
    separate tablet device can reorder with it. Thresholds on press_receipt_of_newest_release;
    missing tracking falls back with a metric, while deadline, stale, or refused errors propagate.
    """
    from input_state_observer import ACKNOWLEDGED_POINTER_BUTTON_CODES

    from .causal_trace import ActionDeadline
    from .causal_wait import await_condition
    from .operation import StaleObservation
    from .scenario_transport import TransportRefused

    if not callable(getattr(type(guest), "observe_desktop", None)):
        return
    follower = getattr(guest, "input_state_follower", None)
    click = (follower.press_receipt_of_newest_release(ACKNOWLEDGED_POINTER_BUTTON_CODES)
             if callable(getattr(type(follower), "press_receipt_of_newest_release", None)) else None)
    if follower is None:
        reason = "the guest has no input follower"
    elif click is None:
        reason = "its input follower keeps no press before the newest release of a pointer button"
    else:
        answered = None

        def read() -> _ReleaseLook:
            nonlocal answered
            try:
                observation = guest.observe_desktop()
            except (ActionDeadline, StaleObservation, TransportRefused):
                # The operation's deadline, a retired guest and a refused
                # grant are not looks that could succeed when asked again.
                raise
            except Exception as error:
                return _ReleaseLook.raised(error, answered)
            answered = _ReleaseLook.of(observation, *click)
            return answered

        look = await_condition(
            read, lambda look: look.verdict is True or look.verdict is None,
            boundary=RELEASE_READ, seconds=seconds, interval=0.02, max_interval=0.25,
        )
        if look.verdict is True:
            return
        reason = "the desktop's observation names no such input device, or shows it removed"
    metrics = getattr(guest, "transport_metrics", None)
    if isinstance(metrics, TransportMetrics):
        metrics.navigation_clicks_unfenced += 1
    print(f"VM press: the pointer leaves without the desktop having shown the release read: {reason}.",
          flush=True)


# Kernel events each input follower has acknowledged since its desktop was last
# seen to have read and answered them. A replaced follower starts again from none.
_unread_key_events: weakref.WeakKeyDictionary = weakref.WeakKeyDictionary()


def pace_typed_keys(guest: Guest, codes: tuple[int, ...], events: int) -> None:
    """Throttles typing once BROKER_UNREAD_KEY_EVENTS kernel events accumulate per reader, waiting
    until the broker reads the newest edge and the generation answers the routed prefix; no-op if
    the guest/follower lacks observers.
    """
    follower = getattr(guest, "input_state_follower", None)
    if (not callable(getattr(type(follower), "newest_key_edge", None))
            or not callable(getattr(type(guest), "observe_desktop", None))):
        return
    unread = _unread_key_events.get(follower, 0) + events
    if unread < BROKER_UNREAD_KEY_EVENTS:
        _unread_key_events[follower] = unread
        return
    _unread_key_events[follower] = 0
    edge = follower.newest_key_edge(codes)
    if edge is None:
        return
    if not await_routed_input_answered(guest, BROKER_KEY_READ_SECONDS):
        print(
            f"The desktop had not answered the keys typed so far within "
            f"{BROKER_KEY_READ_SECONDS:g} seconds; typing on without that evidence.",
            flush=True,
        )


def walk_switcher_to(
    guest: Guest,
    reached: Callable[[], bool],
    *,
    attempts: int = 4,
    seconds: float = ACTION_OUTCOME_TIMEOUT,
    settle_seconds: float = 10.0,
) -> bool:
    """Presses Alt+Tab with a per-press journal barrier so delayed keyboard_focus_changed records
    are not miscredited to the next press (which would toggle back). Stops if neither target nor
    focus record arrives in budget, and polls target evidence briefly after a move.
    """
    from .causal_wait import ConditionExpired, await_condition
    from .journal import journal_snapshot
    from .operation import Deadline, OperationExpired, current_deadline, operation_scope

    focused = '"event":"keyboard_focus_changed"'

    def settled() -> bool:
        parent = current_deadline()
        deadline = (parent.cap(settle_seconds) if parent is not None
                    else Deadline.after(settle_seconds, dilate=False))
        try:
            with operation_scope(deadline):
                await_condition(
                    reached, bool, boundary="switcher walk target",
                    seconds=settle_seconds, interval=0.2,
                )
        except (ConditionExpired, OperationExpired):
            # Nested observers raise OperationExpired at this wait's boundary; swallow only local
            # deadline expiry while propagating parent or shorter observer failures.
            if parent is not None:
                parent.check("switcher walk target")
            if not deadline.expired:
                raise
            return False
        return True

    # Wait for prior input (e.g. a click moving focus) to be answered before checking reached(),
    # otherwise stale focus can skip the walk and misroute subsequent keys.
    if not await_routed_input_answered(guest, seconds):
        return False
    if reached():
        return True
    for _ in range(attempts):
        journal = journal_snapshot(guest)
        before = journal.count(focused)
        press_key(guest, "alt-tab")
        # Wait for the chord to be read and answered before judging focus, so a window arriving
        # while Alt+Tab is queued does not look like the chord's effect before it switches back.
        if not await_routed_input_answered(guest, seconds):
            return False

        def outcome() -> tuple[bool, bool]:
            target = reached()
            moved = journal_snapshot(guest, synchronized=False).count(focused) > before
            return target, moved

        # Preserve the journal wait's watchdog while inheriting any shorter
        # scenario deadline. await_condition otherwise dilates a nested budget.
        parent = current_deadline()
        deadline = (parent.cap(seconds, dilate=False) if parent is not None
                    else Deadline.after(seconds, dilate=False))
        try:
            with operation_scope(deadline):
                target, _ = await_condition(
                    outcome, any, boundary="switcher walk outcome",
                    seconds=seconds, interval=0.2,
                )
        except (ConditionExpired, OperationExpired):
            if parent is not None:
                parent.check("switcher walk outcome")
            if not deadline.expired:
                raise
            return reached()
        if target:
            return True
        if settled():
            return True
    return reached()


def walk_switcher_to_unrequested_window(guest: Guest, attempts: int = 2) -> bool:
    """Uses newest mapped window (avoiding window_became_showable, which X-over-SSH can omit or
    stale) and exits early if already focused—pressing Alt+Tab then produces no focus record and
    once stalled a 60 s drag-and-drop fixture. Return value is advisory.
    """

    def mapped_windows() -> list[dict]:
        return [
            item for item in guest.observe_desktop().get("windows", [])
            if item.get("mapped")
        ]

    arrival = max((int(item["id"]) for item in mapped_windows()), default=None)
    if arrival is None:
        return False

    def keyboard_on_arrival() -> bool:
        return any(
            int(item["id"]) == arrival and bool(item.get("focused"))
            for item in mapped_windows()
        )

    return walk_switcher_to(guest, keyboard_on_arrival, attempts=attempts)


def press_backspace(guest: Guest, times: int) -> None:
    press_key(guest, "backspace", times)


def press_print(guest: Guest) -> None:
    """Press the Print key, which opens the snipping tool over every screen."""
    if getattr(guest, "input_state_follower", None) is not None:
        press_key_after_guest_acknowledges(
            guest, "print", ACKNOWLEDGED_QCODE_TO_EVDEV["print"]
        )
        return
    _send_unacknowledged_chord(guest, ["print"])
    time.sleep(0.4)


@contextmanager
def held_key(guest: Guest, key: str):
    """Holds a physical key until the caller's fence passes using explicit transitions after Linux
    acknowledges the press; QEMU sendkey uses a host timer that can collapse press and release into
    one kernel poll on a loaded guest. Always releases in finally.
    """
    evdev_code = ACKNOWLEDGED_QCODE_TO_EVDEV.get(key)
    require(
        evdev_code is not None,
        f"the VM harness has no acknowledged held key named {key}",
        "add its QEMU qcode and Linux evdev position together",
        "inspect ACKNOWLEDGED_QCODE_TO_EVDEV",
    )
    require(
        getattr(guest, "input_state_follower", None) is not None,
        "the VM tried to hold a key before its guest input observer was ready",
        "start the persistent evdev observer before interactive acceptance begins",
        "inspect input-state-stream.log",
    )
    assert evdev_code is not None

    def release() -> None:
        send_key_transition_after_guest_acknowledges(guest, key, evdev_code, False)

    with cleanup_on_failure(release):
        release()
        send_key_transition_after_guest_acknowledges(guest, key, evdev_code, True)
        yield
        release()


def hold_key(guest: Guest, key: str, seconds: float) -> None:
    if getattr(guest, "input_state_follower", None) is None:
        send_key_transition(guest, key, True, settle=0)
        try:
            time.sleep(seconds)
        finally:
            send_key_transition(guest, key, False, settle=0)
        return
    with held_key(guest, key):
        time.sleep(seconds)


def hold_key_after_client_acknowledges(
    guest: Guest,
    key: str,
    seconds: float,
    acknowledge: Callable[[], None],
) -> None:
    require(
        getattr(guest, "input_state_follower", None) is not None,
        "the client-acknowledged hold has no persistent guest input observer",
        "start the VM input observer before exercising client-side key repetition",
        "inspect the retained input-state stream and VM setup",
    )
    with held_key(guest, key):
        acknowledge()
        time.sleep(seconds)


def hold_key_until_frame(
    guest: Guest,
    key: str,
    minimum_seconds: float,
    name: str,
    shows_update: Callable[[Path], bool],
    *,
    interval: float = 0.2,
    deadline_seconds: float = 20.0,
    clock: Clock = SYSTEM_CLOCK,
) -> Path:
    """Holds a key until a displayed repeat frame settles, because a loaded UI may coalesce stale
    repeat debt into bursts so release must follow the frame fence rather than racing an event-loop
    turn.
    """
    with held_key(guest, key):
        clock.sleep(minimum_seconds)
        return settle_frame(
            guest,
            name,
            shows_update,
            interval=interval,
            deadline_seconds=deadline_seconds,
        )


def send_key_transition(
    guest: Guest, key: str, down: bool, *, settle: float = 0.05
) -> None:
    """Sends a standalone press or release because monitor sendkey auto-releases on its own timer
    and cannot hold modifiers across transitions. Tracks held state on guest to govern subsequent
    press_key transport.
    """
    identity = (id(guest), "key", key)

    def release() -> None:
        _release_key_positions(guest, [key])

    if down:
        own_resource(identity, release)
    with cleanup_on_failure(release):
        _dispatch_key_packet(guest, [(key, down)])
        if down:
            guest.held_keys.add(key)
        else:
            guest.held_keys.discard(key)
            release_resource(identity)
        if settle:
            time.sleep(bounded_seconds(settle, "key pacing"))


def press_key_after_guest_acknowledges(
    guest: Guest,
    qcode: str,
    evdev_code: int,
    *,
    deadline_seconds: float = 10.0,
) -> None:
    """Submits down and up together into the virtio keyboard queue before waiting for ordered evdev
    acks, so a descheduled vCPU or delayed SSH observer cannot stretch the physical hold into key
    repeat.
    """

    follower = getattr(guest, "input_state_follower", None)
    if follower is None:
        _send_unacknowledged_chord(guest, [qcode])
        return

    _press_key_positions_after_guest_acknowledges(
        guest, [(qcode, evdev_code)], deadline_seconds
    )


def send_key_transition_after_guest_acknowledges(
    guest: Guest,
    qcode: str,
    evdev_code: int,
    held: bool,
    deadline_seconds: float = 10.0,
) -> None:
    with cleanup_on_failure(lambda: _release_key_positions(guest, [qcode])):
        send_key_transition(guest, qcode, held, settle=0)
        require_guest_key_state(guest, qcode, evdev_code, held, deadline_seconds)


def require_guest_key_state(
    guest: Guest,
    qcode: str,
    evdev_code: int,
    held: bool,
    deadline_seconds: float,
) -> None:
    """Waits for Linux to sample a held/released level, allowing one early idempotent resubmission
    (INPUT_STATE_EARLY_RETRY_SECONDS) to recover a stalled emulated-device handoff without altering
    intended hold duration.
    """
    first_wait = min(deadline_seconds, INPUT_STATE_EARLY_RETRY_SECONDS)
    available, reached = guest.wait_for_input_state(evdev_code, held, first_wait)
    state = "held" if held else "released"
    attempts = 1
    if available and not reached and first_wait < deadline_seconds:
        attempts += 1
        print(
            f"The guest did not report {qcode} {state} within "
            f"{first_wait:g} seconds; resubmitting the same physical "
            "state once.",
            flush=True,
        )
        send_key_transition(guest, qcode, held, settle=0)
        available, reached = guest.wait_for_input_state(
            evdev_code, held, deadline_seconds - first_wait
        )
    require(
        available,
        f"the guest exposes no keyboard advertising {qcode}",
        "restore QEMU's virtio keyboard and the guest's Linux input devices",
        "grep -A8 -B2 -F 'Handlers=' /proc/bus/input/devices",
    )
    require(
        reached,
        f"the guest kernel never reported {qcode} {state} within "
        f"{deadline_seconds:g} seconds after {attempts} attempt(s)",
        "inspect the guest's virtio keyboard delivery and the host load "
        "the run held its acceptance slot under",
        "inspect the retained QEMU serial log and /proc/bus/input/devices",
    )


def _key_packet(transitions: list[tuple[str, bool]]) -> dict[str, object]:
    return {
        "events": [
            {
                "type": "key",
                "data": {
                    "down": held,
                    "key": {"type": "qcode", "data": qcode},
                },
            }
            for qcode, held in transitions
        ]
    }


def _dispatch_key_packet(guest: Guest, transitions: list[tuple[str, bool]]) -> None:
    reply = guest.qmp("input-send-event", _key_packet(transitions))
    if isinstance(reply, dict):
        require("error" not in reply, f"QMP rejected a keyboard packet: {reply.get('error')}",
                "inspect QEMU's refusal before changing the held-key state",
                "inspect the retained QMP causal trace and QEMU serial log")


def _send_unacknowledged_chord(guest: Guest, positions: list[str]) -> None:
    if not positions:
        return
    downs = [(position, True) for position in positions]
    ups = [(position, False) for position in reversed(positions)]
    qmp_many = getattr(type(guest), "qmp_many", None)
    if callable(qmp_many):
        def cleanup() -> None:
            _release_key_positions(guest, positions)

        for key in positions:
            own_resource((id(guest), "key", key), cleanup)
        with cleanup_on_failure(cleanup):
            responses = guest.qmp_many(
                [
                    ("input-send-event", _key_packet(downs)),
                    ("input-send-event", _key_packet(ups)),
                ],
                _profile_category="input_action",
            )
            require(
                all("error" not in response for response in responses),
                f"QMP rejected a balanced keyboard press: {responses}",
                "restore the declared virtio keyboard and its input event route",
                "inspect the retained QEMU serial log",
            )
            held_keys = getattr(guest, "held_keys", None)
            for key in positions:
                if isinstance(held_keys, set):
                    held_keys.discard(key)
                release_resource((id(guest), "key", key))
        return
    for position in positions:
        send_key_transition(guest, position, True, settle=0)
    for position in reversed(positions):
        send_key_transition(guest, position, False, settle=0)


def _release_key_positions(guest: Guest, positions: list[str]) -> None:
    _dispatch_key_packet(guest, [(key, False) for key in reversed(positions)])
    for key in positions:
        guest.held_keys.discard(key)
        release_resource((id(guest), "key", key))


def send_key_batch_after_guest_acknowledges(
    guest: Guest,
    transitions: list[tuple[str, bool]],
    deadline_seconds: float,
) -> None:
    if not transitions:
        return
    with cleanup_on_failure(lambda: _release_key_positions(guest, [key for key, _ in transitions])):
        send_key_batch(guest, transitions)
        for qcode, held in transitions:
            require_guest_key_state(
                guest,
                qcode,
                ACKNOWLEDGED_QCODE_TO_EVDEV[qcode],
                held,
                deadline_seconds,
            )


def send_key_batch(
    guest: Guest,
    transitions: list[tuple[str, bool]],
) -> None:
    if not transitions:
        return
    def cleanup() -> None:
        _release_key_positions(guest, [key for key, _ in transitions])

    for key, held in transitions:
        if held:
            own_resource((id(guest), "key", key), cleanup)
    with cleanup_on_failure(cleanup):
        _dispatch_key_packet(guest, transitions)
        for qcode, held in transitions:
            if held:
                guest.held_keys.add(qcode)
            else:
                guest.held_keys.discard(qcode)
                release_resource((id(guest), "key", qcode))


def _press_key_positions_after_guest_acknowledges(
    guest: Guest,
    positions: list[tuple[str, int]],
    deadline_seconds: float,
) -> None:

    if not positions:
        return
    follower = guest.input_state_follower

    # Pre-releases fresh positions to establish a known baseline; QMP ordering keeps this ahead of
    # the press batch, and a release is safe to leave standing if ack is delayed.
    send_key_batch_after_guest_acknowledges(
        guest,
        [(qcode, False) for qcode, _evdev_code in positions],
        deadline_seconds,
    )
    cursor = follower.transition_cursor()
    downs = [(qcode, True) for qcode, _evdev_code in positions]
    ups = [(qcode, False) for qcode, _evdev_code in reversed(positions)]

    def cleanup() -> None:
        _release_key_positions(guest, [key for key, _ in positions])

    for key, _ in positions:
        own_resource((id(guest), "key", key), cleanup)
    with cleanup_on_failure(cleanup):
        # Submit both requests together, but retain ownership until the releases
        # are proven. A broken socket can still deliver a prefix of a balanced batch.
        responses = guest.qmp_many(
            [
                ("input-send-event", _key_packet(downs)),
                ("input-send-event", _key_packet(ups)),
            ],
            _profile_category="input_action",
        )
        require(
            all("error" not in response for response in responses),
            f"QMP rejected a balanced keyboard press: {responses}",
            "restore the declared virtio keyboard and its input event route",
            "inspect the retained QEMU serial log",
        )

        phases = [
            [(qcode, evdev_code, True) for qcode, evdev_code in positions],
            [
                (qcode, evdev_code, False)
                for qcode, evdev_code in reversed(positions)
            ],
        ]
        # One budget covers both ordered phases, so the margin recorded here is
        # what was left of it after the last release was reported rather than what
        # each individual transition happened to take.
        with bounded_wait(MarginKind.INPUT_TRANSITION, deadline_seconds) as wait:
            for phase in phases:
                sequences = []
                for qcode, evdev_code, held in phase:
                    available, sequence = follower.wait_for_transition(
                        evdev_code,
                        held,
                        cursor,
                        wait.remaining,
                    )
                    state = "press" if held else "release"
                    require(
                        available,
                        f"the guest exposes no keyboard advertising {qcode}",
                        "restore QEMU's virtio keyboard and the guest's Linux input devices",
                        "grep -A8 -B2 -F 'Handlers=' /proc/bus/input/devices",
                    )
                    require(
                        sequence is not None,
                        f"the guest kernel never reported the queued {qcode} {state} "
                        f"within {deadline_seconds:g} seconds",
                        "inspect the phase-ordered virtio keyboard events and the observer channel",
                        "inspect input-state-stream.log and the retained QEMU serial log",
                    )
                    assert sequence is not None
                    sequences.append(sequence)
                # QEMU synchronizes one input-send-event list as a phase, but the
                # guest may expose sibling transitions from that list in either
                # order. Only the boundary matters: every release must follow
                # every press.
                cursor = max(sequences)
            wait.matched = True
        for key, _ in positions:
            guest.held_keys.discard(key)
            release_resource((id(guest), "key", key))
    # The down and the up batch, each its key events and one synchronization.
    pace_typed_keys(guest, tuple(code for _, code in positions), 2 * (len(positions) + 1))


def press_key_chord_after_guest_acknowledges(
    guest: Guest,
    positions: list[str],
    *,
    deadline_seconds: float = 10.0,
) -> None:
    """Sends all downs in one QMP batch and reversed ups in one batch—separate submissions let the
    compositor observe a key before applying Shift/AltGr despite kernel ordering. Queuing both in
    one exchange prevents observer lag from causing key repeat.
    """
    fresh = [position for position in positions if position not in guest.held_keys]
    _press_key_positions_after_guest_acknowledges(
        guest,
        [
            (position, ACKNOWLEDGED_QCODE_TO_EVDEV[position])
            for position in fresh
        ],
        deadline_seconds,
    )


def switch_display_vt(
    guest: Guest, chord: str, deadline_seconds: float = ACTION_OUTCOME_TIMEOUT
) -> None:
    """Sends a VT-switch chord via QMP virtio-keyboard and waits for kernel press and release acks
    before returning so no modifier stays held across the VT switch.
    """
    chord_positions = chord.split("-")
    positions = [
        (position, ACKNOWLEDGED_QCODE_TO_EVDEV[position])
        for position in chord_positions
        if position in ACKNOWLEDGED_QCODE_TO_EVDEV
    ]
    follower = getattr(guest, "input_state_follower", None)
    # Require a fresh press for positions sampled as released, then fresh
    # releases after the whole press phase. An already held position cannot
    # produce another press edge, so only its release is required.
    fresh = (
        [(position, code) for position, code in positions
         if follower.acknowledged_state(code) == (True, False)]
        if follower is not None else []
    )
    cursor = follower.transition_cursor() if follower is not None else 0
    _send_unacknowledged_chord(guest, chord_positions)
    if follower is None:
        return
    with bounded_wait(MarginKind.INPUT_TRANSITION, deadline_seconds) as wait:
        presses = [cursor]
        for position, code in fresh:
            available, sequence = follower.wait_for_transition(
                code, True, cursor, wait.remaining
            )
            require(
                sequence is not None or not available,
                f"the guest never reported the queued {position} press within "
                f"{deadline_seconds:g} seconds after {chord} was queued",
                "wait for the virtio keyboard chord to finish before sending the next key",
                "inspect the retained input-state stream and the host load",
            )
            if sequence is not None:
                presses.append(sequence)
        release_cursor = max(presses)
        for position, code in reversed(positions):
            available, sequence = follower.wait_for_transition(
                code, False, release_cursor, wait.remaining
            )
            require(
                sequence is not None or not available,
                f"the guest still held {position} {deadline_seconds:g} seconds "
                f"after {chord} was queued",
                "wait for the virtio keyboard chord to release before sending the next key",
                "inspect the retained input-state stream and the host load the "
                "run held its acceptance slot under",
            )
        wait.matched = True


def tap_key(guest: Guest, key: str, seconds: float = DEFAULT_KEY_HOLD_SECONDS) -> None:
    if (
        getattr(guest, "input_state_follower", None) is not None
        and key in ACKNOWLEDGED_QCODE_TO_EVDEV
        and seconds == DEFAULT_KEY_HOLD_SECONDS
    ):
        press_key_after_guest_acknowledges(
            guest, key, ACKNOWLEDGED_QCODE_TO_EVDEV[key]
        )
        return
    send_key_transition(guest, key, True)
    time.sleep(seconds)
    send_key_transition(guest, key, False)

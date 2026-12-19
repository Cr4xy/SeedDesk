"""Steering the pointer onto a position in the Mutator window, which answers every
probe press with the coordinates and the target it resolved, and its wheel.
"""

from __future__ import annotations

import re
import time
from typing import TYPE_CHECKING

from input_state_observer import ACKNOWLEDGED_VERTICAL_WHEEL_CODE

from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .configuration import (
    Clock,
    MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
    SYSTEM_CLOCK,
)
from .core import require
from .observation_epoch import EvidenceSlot

if TYPE_CHECKING:
    from .guest import Guest
from .journal import journal_snapshot, wait_for_journal
from .visual import ppm_image
from .pointer import (
    SIDE_BUTTON_MASK,
    _PointerDiagnostics,
    click_pointer_button_after_guest_acknowledges,
    click_right,
    desktop_point,
    guest_pointer_space,
    hold_left_after_guest_acknowledges,
    move_mouse_relative,
    place_pointer_absolutely,
    place_pointer_with_relative_mouse,
    release_left_after_guest_acknowledges,
    send_pointer_motion,
)


class _MutatorWindow:
    """
    Bind current geometry to one canonical window for one navigation (map precedes placement and
    survives movement).
    Use broker observation for coordinates; a probe can raise another Mutator with identical
    controls, so hit target alone cannot confirm identity.
    """

    def __init__(
        self,
        observation: dict,
        journal: str,
        hint: tuple[int, int, int, int] | None,
    ) -> None:
        candidates = [w for w in observation["windows"] if self.live(w)]
        require(
            bool(candidates),
            "no visible Mutator window remains to navigate",
            "wait for the intended frontend to map",
            "seeddeskctl observe-desktop",
        )
        if len(candidates) > 1:
            mapped: dict[int, tuple[int, int, int, int]] = {}
            for line in journal.splitlines():
                if ('"event":"application_mapped"' not in line
                        or '"application_id":"mutator"' not in line):
                    continue
                fields = {
                    key: int(value) for key, value in re.findall(
                        r'"(window|x|y|width|height)":(-?\d+)', line
                    )
                }
                if {"window", "x", "y", "width", "height"} <= fields.keys():
                    identifier = fields["window"]
                    mapped.pop(identifier, None)
                    mapped[identifier] = tuple(
                        fields[key] for key in ("x", "y", "width", "height")
                    )
            if hint is not None:
                candidates = [
                    w for w in candidates
                    if self.rectangle(w) == hint or mapped.get(w["id"]) == hint
                ]
            else:
                identifiers = {w["id"] for w in candidates}
                newest = next(
                    (identifier for identifier in reversed(mapped)
                     if identifier in identifiers),
                    None,
                )
                candidates = [w for w in candidates if w["id"] == newest]
        require(
            len(candidates) == 1,
            "the intended Mutator window is ambiguous",
            "supply geometry identifying the intended live window",
            "seeddeskctl observe-desktop",
        )
        self.session = observation["session_id"]
        self.identifier = candidates[0]["id"]
        self.update(observation)

    @staticmethod
    def live(window: dict) -> bool:
        return (
            window.get("application_id") == "mutator"
            and window["mapped"] and window["shown"]
        )

    @classmethod
    def observe_live(cls, guest: Guest, clock: Clock) -> dict:
        """
        Wait until a replacement frontend finishes mapping: predecessor unmap and successor map can
        leave a ~311ms unmapped gap (`application_unmapped` -> `application_mapped`).
        Waiting never authorizes a press; the client probe still does.
        """
        observation = guest.observe_desktop()
        with bounded_wait(
            MarginKind.WINDOW_STATE,
            event_seconds(MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS, "the Mutator window mapping again"),
            clock=clock.monotonic,
        ) as wait:
            while not any(cls.live(window) for window in observation["windows"]):
                if wait.expired:
                    return observation
                clock.sleep(0.1)
                observation = guest.observe_desktop()
            wait.matched = True
            return observation

    @staticmethod
    def rectangle(window: dict) -> tuple[int, int, int, int]:
        geometry = window["geometry"]
        return geometry["x"], geometry["y"], geometry["width"], geometry["height"]

    def update(self, observation: dict) -> None:
        candidates = [
            w for w in observation["windows"]
            if w["id"] == self.identifier and self.live(w)
        ]
        require(
            observation["session_id"] == self.session and len(candidates) == 1,
            "the intended Mutator window disappeared during navigation",
            "start a new navigation after frontend replacement",
            "seeddeskctl observe-desktop",
        )
        self.observation = observation
        self.window = candidates[0]

    def exposed_point(
        self,
        target: tuple[int, int],
        bounds: tuple[int, int, int, int],
    ) -> tuple[int, int]:
        """
        Choose a visible client point for an inert probe; broker windows are bottom-to-top, so
        subtract only windows above this one.
        Shell overlays are absent from the observation, so a client probe must still confirm before
        an actionable press.
        """
        x, y, width, height = self.rectangle(self.window)
        left, top, bounds_width, bounds_height = bounds
        regions = [(
            max(x, left), max(y, top),
            min(x + width, left + bounds_width),
            min(y + height, top + bounds_height),
        )]
        windows = self.observation["windows"]
        for blocker in windows[windows.index(self.window) + 1:]:
            if not blocker["mapped"] or not blocker["shown"]:
                continue
            bx, by, bw, bh = self.rectangle(blocker)
            exposed = []
            for x1, y1, x2, y2 in regions:
                l, t = max(x1, bx), max(y1, by)
                r, b = min(x2, bx + bw), min(y2, by + bh)
                if l >= r or t >= b:
                    exposed.append((x1, y1, x2, y2))
                else:
                    exposed.extend([
                        (x1, y1, x2, t), (x1, b, x2, y2),
                        (x1, t, l, b), (r, t, x2, b),
                    ])
            regions = exposed
        regions = [r for r in regions if r[2] - r[0] >= 3 and r[3] - r[1] >= 3]
        require(
            bool(regions),
            "the intended Mutator window is completely covered or offscreen",
            "expose the intended window before navigating",
            "seeddeskctl observe-desktop",
        )
        desired = (x + target[0], y + target[1])
        if any(l < desired[0] < r - 1 and t < desired[1] < b - 1
               for l, t, r, b in regions):
            return desired
        # Shell input bands can extend outside observed bounds (the terminal fixture claims 4px
        # outside its resize edge, so probing 1px beyond enters then loses the client).
        # Aim inside an exposed region instead of hugging its edge; the client probe must still
        # acknowledge it.
        points = [((l + r) // 2, (t + b) // 2) for l, t, r, b in regions]
        return min(
            points,
            key=lambda p: (p[0] - desired[0]) ** 2 + (p[1] - desired[1]) ** 2,
        )


def probe_pointer(guest: Guest) -> None:
    """
    Probe position via Mutator's press coordinates and target without triggering actions (runs up to
    ~100x per click).
    Must use an inert button because right-click opens Mutator's chat-row menu and hijacks
    subsequent probes.
    """
    # Use BTN_SIDE (0x113), which SeedDesk ignores; the middle button is kept by the desktop for
    # scrolling and never reaches clients.
    click_pointer_button_after_guest_acknowledges(
        guest,
        SIDE_BUTTON_MASK,
        0x113,
        "BTN_SIDE",
    )


def _send_relative_pointer_movements(
    guest: Guest,
    movements: list[tuple[int, int]],
    *,
    packet_gap: float,
    clock: Clock,
) -> None:

    if not movements:
        return
    qmp_many = getattr(type(guest), "qmp_many", None)
    if callable(qmp_many):
        commands: list[tuple[str, dict[str, object] | None]] = []
        for delta_x, delta_y in movements:
            events = []
            if delta_x:
                events.append(
                    {"type": "rel", "data": {"axis": "x", "value": delta_x}}
                )
            if delta_y:
                events.append(
                    {"type": "rel", "data": {"axis": "y", "value": delta_y}}
                )
            if events:
                commands.append(("input-send-event", {"events": events}))
        if not commands:
            return
        responses = guest.qmp_many(commands, _packet_gap=packet_gap)
        require(
            all("error" not in response for response in responses),
            f"QEMU refused a batched pointer movement: {responses}",
            "keep every relative pointer packet independently accepted",
            "inspect the retained QEMU serial log",
        )
        clock.sleep(packet_gap)
        return
    for delta_x, delta_y in movements:
        send_pointer_motion(guest, delta_x, delta_y)
        clock.sleep(packet_gap)


def pointer_correction(target: float, current: float) -> int:
    """Choose a bounded raw delta for a relative mouse of unknown packet worth."""
    difference = target - current
    if abs(difference) < 0.5:
        return 0
    correction = round(difference / 4)
    if correction == 0:
        correction = 1 if difference > 0 else -1
    return max(-20, min(20, correction))


def pointer_left(journal: str) -> bool:
    return journal.rfind("mutator_pointer_leave") > journal.rfind("mutator_pointer_enter ")


def pointer_lost(guest: Guest) -> tuple[str, bool]:
    """Fence the follower's journal before judging `pointer_left`: an unanswered probe's wait can
    return before the follower streams a leave event.
    """
    journal = journal_snapshot(guest)
    return journal, pointer_left(journal)


def _click_mutator_position(
    guest: Guest,
    target: tuple[int, int],
    expected_target: str,
    *,
    direct_placement: bool,
    mutator_rectangle: tuple[int, int, int, int] | None = None,
    position_tolerance: float | None = None,
    secondary: bool = False,
    trigger_diagnostic: str | None = None,
    clock: Clock = SYSTEM_CLOCK,
) -> str:
    """
    Place tablet (unless disabled for pointer-contract walks), confirm with inert probe, then send
    one actionable relative button; `position_tolerance` checks inert regions and `secondary=True`
    right-clicks directly.
    If `trigger_diagnostic` is set, the desktop withholds press/release from all clients including
    Mutator so that diagnostic is the click's sole acknowledgement.
    """
    enter_pattern = r"mutator_pointer_enter x=(-?[0-9.]+) y=(-?[0-9.]+)"
    press_pattern = r"mutator_pointer_press x=(-?[0-9.]+) y=(-?[0-9.]+) target=([^\n]+)"
    release_pattern = (
        r"mutator_pointer_release x=(-?[0-9.]+) y=(-?[0-9.]+) target=([^\n]+)"
    )
    secondary_pattern = (
        r"mutator_pointer_probe button=273 x=(-?[0-9.]+) "
        r"y=(-?[0-9.]+) target=([^\n]+)"
    )
    action_pattern = secondary_pattern if secondary else press_pattern
    probe_pattern = (
        r"mutator_pointer_probe button=[0-9]+ x=(-?[0-9.]+) "
        r"y=(-?[0-9.]+) target=([^\n]+)"
    )

    def await_live_probe(
        observed: str, *, seconds: float = 5.0
    ) -> tuple[str, tuple[float, float, str] | None]:
        """
        Hold BTN_SIDE until the kernel observes both transitions (short USB pulses drop under load),
        then await the client event on the journal follower.
        Keep the 5s wait unstretched because misses branch to the next device/column; only
        `pointer_lost` counts as walk failure, not a slow client.
        """
        prior_probes = len(re.findall(probe_pattern, observed))
        probe_pointer(guest)
        observed, answered = wait_for_journal(
            guest,
            observed,
            lambda log: len(re.findall(probe_pattern, log)) > prior_probes,
            seconds,
            clock=clock,
            branches=True,
        )
        if not answered:
            return observed, None
        x, y, target_name = re.findall(probe_pattern, observed)[-1]
        return observed, (float(x), float(y), target_name)

    def navigate_live_window(
        observed: str,
    ) -> tuple[str, tuple[float, float, str] | None, bool]:
        """Try current geometry and the button mouse before scanning columns."""
        assert live_window is not None
        _outputs, bounds = guest_pointer_space(guest, observed)
        ordinary = False
        for attempt in range(3):
            before = live_window.rectangle(live_window.window)
            desired = (before[0] + target[0], before[1] + target[1])
            point = live_window.exposed_point(target, bounds)
            for use_ordinary in ([True] if ordinary else [False, True]):
                placement_started = time.monotonic()
                if use_ordinary:
                    place_pointer_with_relative_mouse(
                        guest, point, bounds, settle=0, clock=clock
                    )
                else:
                    # End at the requested point, with a distinct preceding
                    # report. A QMP reply does not confirm client delivery.
                    left, _top, width, _height = bounds
                    nudge = (
                        point[0] - 1 if point[0] >= left + width - 1 else point[0] + 1,
                        point[1],
                    )
                    place_pointer_absolutely(
                        guest, nudge, bounds, settle=0, clock=clock
                    )
                    place_pointer_absolutely(guest, point, bounds, clock=clock)
                observed, probe = await_live_probe(observed)
                live_window.update(guest.observe_desktop())
                confirmed = probe is not None and live_window.window["focused"]
                _PointerDiagnostics.record(
                    guest, "live", attempt=attempt,
                    window=live_window.identifier, rectangle=before, point=point,
                    observed_rectangle=live_window.rectangle(live_window.window),
                    device="ordinary" if use_ordinary else "tablet", probe=probe,
                    confirmed=confirmed,
                    elapsed_seconds=time.monotonic() - placement_started,
                )
                if confirmed and before != live_window.rectangle(live_window.window):
                    ordinary = use_ordinary
                    break
                if confirmed and not use_ordinary and (
                    abs(probe[0] - (point[0] - before[0])) > 2
                    or abs(probe[1] - (point[1] - before[1])) > 2
                ):
                    # A client answer at the old point proves the requested
                    # tablet coordinate did not arrive. Use the mouse carrying
                    # the acknowledged buttons before trying a third device.
                    continue
                if confirmed:
                    ordinary = use_ordinary
                    if point != desired:
                        # The inert press raised an exposed part. Place afresh
                        # at the requested target in the now-current geometry.
                        break
                    return observed, probe, not ordinary
                point = live_window.exposed_point(target, bounds)
            else:
                return observed, None, False
        return observed, None, False

    def live_geometry_generation(observed: str) -> tuple[int, ...]:
        mapped = sum(
            '"event":"application_mapped"' in line
            and '"application_id":"mutator"' in line
            for line in observed.splitlines()
        )
        unmapped = sum(
            '"event":"application_unmapped"' in line
            and '"application_id":"mutator"' in line
            for line in observed.splitlines()
        )
        layouts = observed.count('"event":"output_layout_changed"')
        configures = observed.count("mutator_window_configure")
        return (guest.observations.history_generation(observed),
                observed.count('"event":"wayland_socket_exposed"'), mapped, unmapped, layouts, configures)

    def cached_live_rectangle(
        observed: str,
    ) -> tuple[int, int, int, int] | None:
        generation = live_geometry_generation(observed)
        cached = guest.observations.lookup(EvidenceSlot.MUTATOR_LIVE_RECTANGLE, generation)
        if cached is not None:
            _PointerDiagnostics.add(
                guest, "mutator_pointer_live_geometry_cache_hits"
            )
            return cached
        if guest.observations.contains(EvidenceSlot.MUTATOR_LIVE_RECTANGLE):
            _PointerDiagnostics.add(guest, "mutator_pointer_live_geometry_invalidations")
            guest.observations.forget(EvidenceSlot.MUTATOR_LIVE_RECTANGLE)
        return None

    def remember_live_rectangle(
        observed: str,
        global_position: tuple[int, int],
        local_position: tuple[float, float],
        size: tuple[int, int],
    ) -> None:
        rectangle = (
            round(global_position[0] - local_position[0]),
            round(global_position[1] - local_position[1]),
            size[0],
            size[1],
        )
        guest.observations.remember(EvidenceSlot.MUTATOR_LIVE_RECTANGLE,
                                    live_geometry_generation(observed), rectangle)
        _PointerDiagnostics.add(
            guest, "mutator_pointer_live_geometry_updates"
        )

    def move_many(
        movements: list[tuple[int, int]],
        packet_gap: float,
        *,
        addressed_motion: bool = False,
    ) -> None:

        del addressed_motion
        _send_relative_pointer_movements(
            guest,
            movements,
            packet_gap=packet_gap,
            clock=clock,
        )

    def place_addressed_pointer_in_column(
        global_x: int, pointer_bounds: tuple[int, int, int, int]
    ) -> None:
        """State one column using only the relative device that will scan it.

        QEMU accepts absolute-tablet reports before the guest necessarily polls
        them, and the tablet is ordered independently from the relative mouse.
        Recovery must not infer that an accepted absolute report moved the
        compositor pointer. Clamp the addressed relative device against the
        desktop's left edge, then move right on that same ordered stream. The
        following top-down walk supplies the client acknowledgement.
        """

        left, _top, width, _height = pointer_bounds
        step = 70
        clamp_packets = max(1, (max(width, 1) + step - 1) // step + 1)
        move_many(
            [(-step, 0)] * clamp_packets,
            0.005,
            addressed_motion=True,
        )
        # Give the guest one scheduling turn between reaching the edge and
        # leaving it. Even if both batches are consumed later, their events are
        # on one device and therefore retain this order.
        clock.sleep(0.2)
        remaining = max(0, min(max(width - 1, 0), global_x - left))
        movements: list[tuple[int, int]] = []
        while remaining:
            delta = min(step, remaining)
            movements.append((delta, 0))
            remaining -= delta
        move_many(movements, 0.005, addressed_motion=True)
        clock.sleep(0.2)

    def descend_from_top(
        observed: str,
        *,
        maximum_steps: int = 1000,
        addressed_motion: bool = False,
        metric_prefix: str,
    ) -> tuple[str, tuple[float, float, int] | None]:
        """Find a fresh, still-live Mutator enter in the current column."""

        descent_steps = 0

        prior_enters = len(re.findall(enter_pattern, observed))
        # Send bounded signed relative steps to clamp cleanly against the
        # screen edge before scanning downward, without risking excessive
        # pointer acceleration on a single huge report.
        move_many(
            [(0, -70)] * 20,
            0.01,
            addressed_motion=addressed_motion,
        )
        clock.sleep(0.2)
        # Do not discard enters during top clamping (a full-work-area window gets its only enter
        # there), and never probe after a leave because BTN_SIDE raises whichever window now owns
        # the pointer and breaks stacking tests.
        # Fence the follower first since the unsynchronized sample can still be missing a leave.
        observed = journal_snapshot(guest, synchronized=False)
        positions = re.findall(enter_pattern, observed)
        if len(positions) > prior_enters:
            observed = journal_snapshot(guest)
            prior_enters = len(re.findall(enter_pattern, observed))
            if observed.rfind("mutator_pointer_enter ") > observed.rfind(
                "mutator_pointer_leave"
            ):
                observed, probe = await_live_probe(observed)
                if probe is not None:
                    x, y, _target = probe
                    return observed, (x, y, 0)
        try:
            for batch_start in range(0, maximum_steps, 10):
                batch_size = min(10, maximum_steps - batch_start)
                move_many(
                    [(0, 1)] * batch_size,
                    0.005,
                    addressed_motion=addressed_motion,
                )
                descent_steps += batch_size
                observed = journal_snapshot(guest, synchronized=False)
                positions = re.findall(enter_pattern, observed)
                if len(positions) > prior_enters:
                    # Under load a guest can consume queued motion to enter and leave a narrow
                    # exposed strip before the unsynchronized snapshot returns; fence and skip
                    # probing if the enter already departed.
                    observed = journal_snapshot(guest)
                    prior_enters = len(re.findall(enter_pattern, observed))
                    if observed.rfind("mutator_pointer_enter ") <= observed.rfind(
                        "mutator_pointer_leave"
                    ):
                        continue
                    observed, probe = await_live_probe(observed)
                    if probe is not None:
                        x, y, _target = probe
                        return observed, (x, y, descent_steps)
            return observed, None
        finally:
            _PointerDiagnostics.add(
                guest, f"{metric_prefix}_descent_steps", descent_steps
            )

    def fallback_descent(
        observed: str,
    ) -> tuple[str, tuple[float, float] | None]:
        started = time.monotonic()
        outcome = "error"
        _PointerDiagnostics.add(guest, "mutator_pointer_fallback_descents")
        with _PointerDiagnostics.span(
            guest, "mutator_pointer_fallback_descent"
        ) as observation:
            try:
                observed, descended = descend_from_top(
                    observed,
                    metric_prefix="mutator_pointer_fallback",
                )
                found = (
                    None
                    if descended is None
                    else (descended[0], descended[1])
                )
                if found is None:
                    outcome = "true_timeout"
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_fallback_timeouts"
                    )
                else:
                    outcome = "matched"
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_fallback_matches"
                    )
                return observed, found
            finally:
                _PointerDiagnostics.add(
                    guest,
                    "mutator_pointer_fallback_milliseconds",
                    round((time.monotonic() - started) * 1000),
                )
                assert observation is not None
                observation.outcome = outcome

    def search_alternate_columns(
        observed: str,
    ) -> tuple[str, tuple[float, float] | None, bool]:
        """
        When an obstructing surface stops Mutator feedback, probe bounded columns using the same
        relative device that scans them (QEMU can accept tablet/motion reports without delivery
        after ordinary mouse motion).
        If all addressed columns stay silent, sweep the ordinary mouse across a row every normally
        placed Mutator window spans.
        """
        started = time.monotonic()
        outcome = "error"
        _PointerDiagnostics.add(guest, "mutator_pointer_recoveries")
        with _PointerDiagnostics.span(
            guest, "mutator_pointer_recovery"
        ) as observation:
            try:
                overview = guest.work / "mutator-reacquire-columns.ppm"
                guest.hmp(f"screendump {overview}")
                screen_width, screen_height, _ = ppm_image(overview)
                configured_width = mutator_window_width(observed)
                stride = max(min(configured_width // 2, screen_width), 1)
                columns = range(stride // 2, screen_width, stride)
                outputs, pointer_bounds = guest_pointer_space(guest, observed)
                for column in columns:
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_recovery_columns"
                    )
                    # An exhausted descent leaves the pointer clamped at the bottom, possibly over
                    # other client cursor art; re-anchor the next column against the left edge on
                    # the same addressed relative device so the top-down scan proves liveness.
                    placed = desktop_point(
                        outputs,
                        0,
                        (column, min(40, screen_height - 1)),
                    )
                    place_addressed_pointer_in_column(placed[0], pointer_bounds)
                    observed, found = descend_from_top(
                        observed,
                        maximum_steps=max(1000, screen_height + 200),
                        addressed_motion=True,
                        metric_prefix="mutator_pointer_recovery",
                    )
                    if found is not None:
                        local_x, local_y, descent_steps = found
                        remember_live_rectangle(
                            observed,
                            (
                                placed[0],
                                pointer_bounds[1] + descent_steps,
                            ),
                            (local_x, local_y),
                            (
                                configured_width,
                                mutator_window_height(observed),
                            ),
                        )
                        outcome = "matched"
                        _PointerDiagnostics.add(
                            guest, "mutator_pointer_recovery_matches"
                        )
                        return observed, (local_x, local_y), True

                # If QEMU accepts addressed relative/tablet commands without guest motion (observed
                # when the unaddressed ordinary mouse parked the pointer and stayed live), clamp
                # that ordinary mouse top-left and sweep with unit reports to bound acceleration.
                # Fresh enter and inert probe remain the authority for ownership and client-local
                # coordinates.
                prior_enters = len(re.findall(enter_pattern, observed))
                move_mouse_relative(
                    guest,
                    -(screen_width + 200),
                    -(screen_height + 200),
                    maximum_step=70,
                    packet_gap=0.01,
                    settle=0.2,
                    clock=clock,
                )
                probe_row = max(1, min(screen_height - 1, screen_height // 8))
                move_mouse_relative(
                    guest,
                    0,
                    probe_row,
                    maximum_step=1,
                    packet_gap=0.005,
                    settle=0.1,
                    clock=clock,
                )
                observed = journal_snapshot(guest, synchronized=False)
                positions = re.findall(enter_pattern, observed)
                if len(positions) > prior_enters:
                    prior_enters = len(positions)
                    observed, probe = await_live_probe(observed)
                    if probe is not None:
                        x, y, _target = probe
                        outcome = "matched"
                        _PointerDiagnostics.add(
                            guest, "mutator_pointer_recovery_matches"
                        )
                        return observed, (x, y), False

                horizontal_steps = max(1000, screen_width + 200)
                for batch_start in range(0, horizontal_steps, 10):
                    batch_size = min(10, horizontal_steps - batch_start)
                    move_mouse_relative(
                        guest,
                        batch_size,
                        0,
                        maximum_step=1,
                        packet_gap=0.005,
                        settle=0,
                        clock=clock,
                    )
                    observed = journal_snapshot(guest, synchronized=False)
                    positions = re.findall(enter_pattern, observed)
                    if len(positions) <= prior_enters:
                        continue
                    prior_enters = len(positions)
                    observed, probe = await_live_probe(observed)
                    if probe is not None:
                        x, y, _target = probe
                        outcome = "matched"
                        _PointerDiagnostics.add(
                            guest, "mutator_pointer_recovery_matches"
                        )
                        return observed, (x, y), False
                outcome = "true_timeout"
                _PointerDiagnostics.add(
                    guest, "mutator_pointer_recovery_timeouts"
                )
                return observed, None, False
            finally:
                _PointerDiagnostics.add(
                    guest,
                    "mutator_pointer_recovery_milliseconds",
                    round((time.monotonic() - started) * 1000),
                )
                assert observation is not None
                observation.outcome = outcome

    # Retain the relative pointer for button actions, motion contracts, and recovery to exercise
    # real hardware's libinput path; never treat relative reports as screen pixels.
    def at_requested_position(x: float, y: float) -> bool:
        return position_tolerance is None or (
            abs(x - float(target[0])) <= position_tolerance
            and abs(y - float(target[1])) <= position_tolerance
        )

    current_journal = journal_snapshot(guest)
    observer = getattr(type(guest), "observe_desktop", None)
    live_observation = (
        _MutatorWindow.observe_live(guest, clock)
        if direct_placement and callable(observer) else None
    )
    _PointerDiagnostics.record(
        guest, "begin", target=target, expected_target=expected_target,
        direct=direct_placement,
        windows=None if live_observation is None else live_observation["windows"],
    )
    live_window = (
        _MutatorWindow(live_observation, current_journal, mutator_rectangle)
        if direct_placement and live_observation is not None else None
    )
    position: tuple[float, float] | None = None
    pending_probe: tuple[float, float, str] | None = None
    addressed_motion = False
    direct_placement_attempted = False
    if direct_placement:
        started = time.monotonic()
        direct_outcome = "error"
        with _PointerDiagnostics.span(
            guest, "mutator_pointer_direct_placement"
        ) as direct_observation:
            try:
                # Import at call time because Mutator process helpers consume this
                # pointer module too. Both modules are fully initialized before a VM
                # scenario can navigate a window.
                from .mutator_process import surviving_mapped_window_rectangle

                if live_window is not None:
                    can_place = True
                    direct_placement_attempted = True
                    _PointerDiagnostics.add(guest, "mutator_pointer_direct_placements")
                    current_journal, pending_probe, addressed_motion = (
                        navigate_live_window(current_journal)
                    )
                else:
                    rectangle = mutator_rectangle
                    if rectangle is None:
                        rectangle = cached_live_rectangle(current_journal)
                    if rectangle is None:
                        # Closing a temporary window over long-lived Mutator leaves the newest map
                        # pointing at an undrawn rectangle while the survivor keeps its mapped
                        # geometry.
                        # Target that survivor so a blind probe does not raise whatever unrelated
                        # client sits where the retired window left the pointer.
                        rectangle = surviving_mapped_window_rectangle(
                            current_journal, "mutator"
                        )
                    can_place = rectangle is not None and callable(
                        getattr(guest, "qmp", None)
                    )
                    _PointerDiagnostics.record(guest, "map", rectangle=rectangle)
                    if can_place:
                        direct_placement_attempted = True
                        assert rectangle is not None
                        _PointerDiagnostics.add(
                            guest, "mutator_pointer_direct_placements"
                        )
                        outputs, pointer_bounds = guest_pointer_space(
                            guest, current_journal
                        )
                        x, y, _, _ = rectangle
                        absolute_target = desktop_point(
                            outputs, 0, (x + target[0], y + target[1])
                        )
                        place_pointer_absolutely(
                            guest,
                            absolute_target,
                            pointer_bounds,
                            settle=0,
                            clock=clock,
                        )
                        # QEMU suppresses an absolute tablet report equal to its previous value even
                        # when another device moved the pointer or a replacement frontend needs an
                        # enter.
                        # Send a 1px-offset coordinate first so the target report is distinct and
                        # ordered after it; the inert probe still proves ownership.
                        left, _top, width, _height = pointer_bounds
                        right = left + max(width, 1) - 1
                        refreshed_target = (
                            absolute_target[0] - 1
                            if absolute_target[0] >= right
                            else absolute_target[0] + 1,
                            absolute_target[1],
                        )
                        place_pointer_absolutely(
                            guest,
                            refreshed_target,
                            pointer_bounds,
                            clock=clock,
                        )
                        current_journal, pending_probe = await_live_probe(
                            current_journal
                        )
                        # QMP acceptance does not guarantee compositor delivery under load; cache
                        # the global/local geometry pair only when the client reports within 2px of
                        # target.
                        # Otherwise use the probe solely as feedback for the bounded relative
                        # correction below.
                        if pending_probe is not None and (
                            abs(pending_probe[0] - float(target[0])) <= 2.0
                            and abs(pending_probe[1] - float(target[1])) <= 2.0
                        ):
                            remember_live_rectangle(
                                current_journal,
                                refreshed_target,
                                (pending_probe[0], pending_probe[1]),
                                (rectangle[2], rectangle[3]),
                            )
                    else:
                        # Without placement geometry (lightweight guest double, old diagnostic log,
                        # or pointer already in Mutator), probe in place for client-local feedback;
                        # a truly lost window still falls through to recovery.
                        current_journal, pending_probe = await_live_probe(
                            current_journal
                        )
                if pending_probe is not None:
                    position = (pending_probe[0], pending_probe[1])
                    if live_window is None:
                        addressed_motion = can_place
                if not can_place:
                    direct_outcome = "acknowledged_without_geometry"
                elif pending_probe is None:
                    direct_outcome = "true_timeout"
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_direct_timeouts"
                    )
                elif pending_probe[2] == expected_target and at_requested_position(
                    pending_probe[0], pending_probe[1]
                ):
                    direct_outcome = "matched"
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_direct_matches"
                    )
                else:
                    direct_outcome = "stale_geometry"
                    _PointerDiagnostics.add(
                        guest, "mutator_pointer_direct_stale_geometry"
                    )
            finally:
                _PointerDiagnostics.add(
                    guest,
                    "mutator_pointer_direct_milliseconds",
                    round((time.monotonic() - started) * 1000),
                )
                assert direct_observation is not None
                direct_observation.outcome = direct_outcome
                _PointerDiagnostics.record(
                    guest, "direct", outcome=direct_outcome, probe=pending_probe,
                    events=[line for line in current_journal.splitlines()
                            if "mutator_pointer_" in line][-10:],
                )
    if position is None and not direct_placement_attempted:
        current_journal, position = fallback_descent(current_journal)

    if position is None:
        # A disappeared window can leave the pointer in a column wholly outside surviving Mutator;
        # scan columns spaced at half the configured window width so every visible span gets a
        # probe.
        # Column 1 stays special so stacking checks measure where the original top-down approach met
        # the window.
        current_journal, position, addressed_motion = search_alternate_columns(
            current_journal
        )

    if position is None:
        require(
            False,
            "the VM could not reacquire the Mutator window in any bounded pointer column",
            "inspect Mutator wl_pointer capability, stacking, and mapped geometry",
            "journalctl -t seeddesk -o cat",
        )
        raise AssertionError("unreachable")
    current_x, current_y = position
    reacquisitions = 0

    # Bound to 120 attempts because each step closes ~20px and bottom-anchored targets (e.g.
    # Archive) sit a full window height below the top enter; unreached targets still end in explicit
    # failure.
    for _attempt in range(120):
        if pending_probe is None:
            current_journal, probe = await_live_probe(current_journal)
        else:
            probe = pending_probe
            pending_probe = None
        if probe is None:
            # Count an unanswered probe toward `reacquisitions` only when fenced `pointer_lost`
            # confirms Mutator lost the pointer; slow client replies still recover.
            current_journal, lost = pointer_lost(guest)
            if lost:
                reacquisitions += 1
            require(
                reacquisitions <= 4,
                f"the VM pointer lost the Mutator {reacquisitions} times while "
                f"walking to target {expected_target} at {target}",
                "dismiss or drive the shell surface covering the target instead of "
                "repeating corrections from stale client coordinates",
                "journalctl -t seeddesk -o cat; open mutator-reacquire-columns.ppm",
            )
            current_journal, position, addressed_motion = search_alternate_columns(
                current_journal
            )
            require(
                position is not None,
                "the VM pointer lost the Mutator and could not reacquire it in any "
                "bounded pointer column",
                "inspect the shell surface which took pointer focus and the surviving "
                "Mutator's mapped geometry",
                "journalctl -t seeddesk -o cat; open mutator-reacquire-columns.ppm",
            )
            # The recovery names the device which established this anchor;
            # corrections keep to that same ordered device.
            current_x, current_y = position
            continue

        current_x, current_y, probed_target = probe
        if probed_target == expected_target and at_requested_position(
            current_x, current_y
        ):
            if live_window is not None:
                before = live_window.rectangle(live_window.window)
                live_window.update(guest.observe_desktop())
                _outputs, bounds = guest_pointer_space(guest, current_journal)
                probe_point = (round(current_x), round(current_y))
                current = live_window.rectangle(live_window.window)
                if (not live_window.window["focused"]
                        or before != current
                        or live_window.exposed_point(probe_point, bounds)
                        != (current[0] + probe_point[0], current[1] + probe_point[1])):
                    reacquisitions += 1
                    require(
                        reacquisitions <= 4,
                        "the intended Mutator window did not remain stable for its click",
                        "settle window placement and stacking before navigating",
                        "seeddeskctl observe-desktop",
                    )
                    current_journal, pending_probe, addressed_motion = (
                        navigate_live_window(current_journal)
                    )
                    continue
            # Hold primary press until Mutator publishes the exact press before releasing, because
            # releasing while a loaded client lags can collapse the gesture to a lone press.
            # Secondary actions fire on press and retain their complete click.
            current_journal = journal_snapshot(guest)
            prior_actions = len(re.findall(action_pattern, current_journal))
            prior_releases = len(re.findall(release_pattern, current_journal))
            if trigger_diagnostic is not None and not secondary:
                # Desktop-captured triggers hide press/release from all clients so
                # `trigger_diagnostic` is the sole proof; send the press once or a second press
                # starts another desktop-wide tool over the first.
                prior_triggers = current_journal.count(trigger_diagnostic)
                hold_left_after_guest_acknowledges(guest)
                try:
                    current_journal, triggered = wait_for_journal(
                        guest,
                        current_journal,
                        lambda log: log.count(trigger_diagnostic) > prior_triggers,
                        MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
                        clock=clock,
                    )
                finally:
                    # Letting go is cleanup: it runs outside the operation
                    # a missed diagnostic may have spent.
                    with suspend_operation():
                        release_left_after_guest_acknowledges(guest)
                require(
                    triggered,
                    f"the desktop never handed the held-back press on {expected_target} "
                    "to the Mutator's press trigger",
                    "declare the control's rectangle as the surface's press trigger and "
                    "hold its primary press back from the seat",
                    "journalctl -t seeddesk -o cat",
                )
                return current_journal
            # Keep the primary-press wait generous even when `release_follows` will also verify
            # release: releasing before the client sees the press collapses its gesture.
            release_follows = (
                not secondary
                and getattr(guest, "input_state_follower", None) is not None
            )
            if secondary:
                click_right(guest)
            else:
                hold_left_after_guest_acknowledges(guest)
            try:
                # Never inject a second click on delayed ack (a second primary opens chat rename; a
                # second secondary replaces the menu).
                # Kernel evdev ack does not fence the client event loop—one 4-guest route took >5s
                # after kernel press—so use the loaded-Mutator budget.
                current_journal, _answered = wait_for_journal(
                    guest,
                    current_journal,
                    lambda log: len(re.findall(action_pattern, log)) > prior_actions,
                    MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
                    clock=clock,
                )
            finally:
                if not secondary:
                    # Letting go is cleanup: it runs outside the operation a
                    # missed press may have spent, and what follows judges.
                    with suspend_operation():
                        release_left_after_guest_acknowledges(guest)
            if release_follows:
                # Rows act on press while ordinary controls act on release; evdev BTN_LEFT-up only
                # proves Linux delivery while a loaded Mutator may still be handling press or
                # queuing release, so await Mutator's release diagnostic.
                current_journal, released = wait_for_journal(
                    guest,
                    current_journal,
                    lambda log: len(re.findall(release_pattern, log))
                    > prior_releases,
                    MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
                    clock=clock,
                )
                require(
                    released,
                    "uncertain delivery: the Mutator never acknowledged the primary-button release",
                    "route the complete wl_pointer gesture to the client before another action begins",
                    "journalctl -t seeddesk -o cat; inspect input-state-stream.log",
                )
                releases = re.findall(release_pattern, current_journal)[prior_releases:]
                require(
                    any(
                        at_requested_position(float(released_x), float(released_y))
                        for released_x, released_y, _released_target in releases
                    ),
                    f"uncertain delivery: the Mutator released the primary button away from the requested position at {target}",
                    "keep the pointer at the requested position through the complete click",
                    "journalctl -t seeddesk -o cat",
                )
            # The release observation can be the first to publish the press.
            # Every path after the one business dispatch is terminal: missing
            # or wrong-target evidence never authorizes another click.
            new_actions = re.findall(action_pattern, current_journal)[prior_actions:]
            require(
                any(
                    pressed_target == expected_target
                    and at_requested_position(float(pressed_x), float(pressed_y))
                    for pressed_x, pressed_y, pressed_target in new_actions
                ),
                f"uncertain delivery: the Mutator did not acknowledge the one click on {expected_target} at {target}",
                "inspect the delivered gesture and its client diagnostics before another action",
                "journalctl -t seeddesk -o cat; inspect input-state-stream.log",
            )
            return current_journal

        correction = (
            pointer_correction(float(target[0]), current_x),
            pointer_correction(float(target[1]), current_y),
        )
        if addressed_motion:
            # Keep recovery corrections on the display-addressed relative device
            # (`send_pointer_motion`) to avoid the cross-device race where 3 tablet columns failed
            # to move the compositor pointer; the next inert probe fences motion.
            send_pointer_motion(guest, *correction)
        else:
            move_mouse_relative(
                guest,
                *correction,
                maximum_step=1,
                # `settle=0` is safe because the next BTN_SIDE probe on this same virtio device
                # fences all earlier motion through evdev, libinput, and Wayland.
                settle=0,
                clock=clock,
            )

    raise RuntimeError(
        f"the VM pointer could not click Mutator target {expected_target} at {target}. "
        "Repair: inspect pointer acceleration and sidebar hit testing. "
        "Verify: journalctl -t seeddesk -o cat"
    )


def click_mutator_position(
    guest: Guest,
    target: tuple[int, int],
    expected_target: str,
    *,
    mutator_rectangle: tuple[int, int, int, int] | None = None,
    position_tolerance: float | None = None,
    secondary: bool = False,
    clock: Clock = SYSTEM_CLOCK,
) -> str:
    """Routine navigation: place and confirm exact hit target with an inert probe, then send one
    actionable relative-pointer button through the guest kernel for its own exact Mutator
    acknowledgement.
    """
    return _click_mutator_position(
        guest,
        target,
        expected_target,
        direct_placement=True,
        mutator_rectangle=mutator_rectangle,
        position_tolerance=position_tolerance,
        secondary=secondary,
        clock=clock,
    )


def click_mutator_position_with_relative_traversal(
    guest: Guest,
    target: tuple[int, int],
    expected_target: str,
    *,
    position_tolerance: float | None = None,
    secondary: bool = False,
    trigger_diagnostic: str | None = None,
    clock: Clock = SYSTEM_CLOCK,
) -> str:
    """Navigate via relative traversal instead of direct placement; use only when the approach
    itself proves libinput motion, stacking, pointer focus, or client-local coordinates.
    """
    return _click_mutator_position(
        guest,
        target,
        expected_target,
        direct_placement=False,
        position_tolerance=position_tolerance,
        secondary=secondary,
        trigger_diagnostic=trigger_diagnostic,
        clock=clock,
    )


def mutator_wheel_event(
    guest: Guest, journal: str, qemu_delta: int
) -> tuple[str, int]:
    """Deliver one controller-shaped wheel step and return its Mutator rows."""
    require(
        qemu_delta in (-1, 1),
        f"the wheel conformance step was {qemu_delta}, not one direction",
        "send exactly one physical wheel notch per acknowledged boundary",
        "inspect mutator_wheel_event",
    )
    pattern = r"mutator_pointer_axis rows=(-?[0-9]+) columns=-?[0-9]+ x=[^ ]+ y=[^\n]+"
    events_before = len(re.findall(pattern, journal))
    cursor = guest.input_relative_cursor(ACKNOWLEDGED_VERTICAL_WHEEL_CODE)
    require(
        cursor is not None and cursor[0],
        "the guest exposes no relative wheel input to acknowledge",
        "restore QEMU's virtio relative mouse and the guest's Linux input devices",
        "grep -A8 -B2 -F 'Handlers=' /proc/bus/input/devices",
    )
    assert cursor is not None
    qemu_button = "wheel-down" if qemu_delta > 0 else "wheel-up"
    # A relative event has no lasting guest release state. QEMU's
    # pseudo-button does, so first establish its released transport boundary.
    guest.qmp(
        "input-send-event",
        {
            "events": [
                {"type": "btn", "data": {"down": False, "button": qemu_button}}
            ]
        },
    )
    try:
        guest.qmp(
            "input-send-event",
            {
                "events": [
                    {
                        "type": "btn",
                        "data": {"down": True, "button": qemu_button},
                    }
                ]
            },
        )
        available, observed, _sequence = guest.wait_for_relative_input(
            ACKNOWLEDGED_VERTICAL_WHEEL_CODE, cursor[1], 10.0
        )
        require(
            available,
            "the guest's relative wheel input disappeared before delivery",
            "restore QEMU's virtio relative mouse and the guest's Linux input devices",
            "inspect the retained input-state stream and QEMU serial log",
        )
        require(
            observed,
            "QEMU accepted the wheel action, but the guest kernel never reported it",
            "inspect the guest's virtio mouse delivery and the host load the run held its acceptance slot under",
            "inspect the retained input-state stream and QEMU serial log",
        )
    finally:
        # Wheel is a relative evdev event, but send QEMU's pseudo-button release after kernel
        # observation to match the controller's exact ordering without a nested agent-facing lab.
        guest.qmp(
            "input-send-event",
            {
                "events": [
                    {
                        "type": "btn",
                        "data": {"down": False, "button": qemu_button},
                    }
                ]
            },
        )
    journal, delivered = wait_for_journal(
        guest,
        journal,
        lambda log: any(
            int(rows) != 0 for rows in re.findall(pattern, log)[events_before:]
        ),
        20.0,
    )
    if delivered:
        rows = [
            int(rows)
            for rows in re.findall(pattern, journal)[events_before:]
            if int(rows) != 0
        ]
        return journal, rows[-1]
    require(
        False,
        "the guest kernel received the wheel action, but Mutator reported no nonzero axis event",
        "deliver the acknowledged evdev wheel packet through libinput and Mutator's wl_pointer axis",
        "journalctl -t seeddesk -o cat",
    )
    raise AssertionError("unreachable")


def scroll_mutator_down_one_wheel_step(
    guest: Guest, journal: str
) -> tuple[str, int]:
    """Move a Mutator band down once, learning QEMU's wheel sign in place."""
    journal, rows = mutator_wheel_event(guest, journal, 1)
    if rows > 0:
        return journal, 1

    # The first probe moved up. One opposite step restores the exact reading
    # place and the next performs the requested downward step, so calibration
    # itself leaves the same net movement as the already-known-sign path.
    journal, restored = mutator_wheel_event(guest, journal, -1)
    require(
        restored > 0,
        f"opposite QEMU wheel deltas both produced upward rows ({rows}, {restored})",
        "preserve the libinput sign of opposite physical wheel steps",
        "journalctl -t seeddesk -o cat | grep mutator_pointer_axis",
    )
    journal, moved = mutator_wheel_event(guest, journal, -1)
    require(
        moved > 0,
        f"the calibrated downward wheel step reported {moved} rows",
        "route every repeated physical wheel step in the same direction",
        "journalctl -t seeddesk -o cat | grep mutator_pointer_axis",
    )
    return journal, -1


def mutator_window_height(journal: str) -> int:
    """Last reported Mutator window height; used to measure bottom-pinned sidebar rows (Merge
    Manager, Archive) upward from the bottom edge rather than down from the top.
    """
    heights = re.findall(
        r"mutator_window_configure activated=[a-z]+ width=[0-9]+ height=([0-9]+)",
        journal,
    )
    require(
        bool(heights),
        "the Mutator never reported its configured size",
        "log the resolved width and height in mutator_window_configure",
        "journalctl -t seeddesk -o cat",
    )
    return int(heights[-1])


def mutator_window_width(journal: str) -> int:
    widths = re.findall(
        r"mutator_window_configure activated=[a-z]+ width=([0-9]+) height=[0-9]+",
        journal,
    )
    require(
        bool(widths),
        "the Mutator never reported its configured width",
        "log the resolved width and height in mutator_window_configure",
        "journalctl -t seeddesk -o cat",
    )
    return int(widths[-1])

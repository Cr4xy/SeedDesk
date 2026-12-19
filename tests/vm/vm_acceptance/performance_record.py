from __future__ import annotations

from . import account_locations as locations

import json
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require


def verify_performance_record(guest: Guest) -> None:
    """Verify the running performance record (unreachable by unit tests): written by account broker,
    readable unprivileged by the desktop account (for Mutator chats), and populated after the
    generation handshake so that round trip is already counted.
    """
    performance = locations.resolve("PERFORMANCE_DIRECTORY")
    listing = guest.ssh(f"stat -c '%a %U' {performance}").stdout.strip()
    require(
        listing == "755 seedtest",
        f"the performance directory is {listing!r} rather than account-owned and world-readable",
        "restore prepare_performance_directory in the launch path",
        f"stat -c '%a %U' {performance}",
    )
    # Deliberately without sudo: this is the desktop account, which is the
    # account a Mutator chat and its agents run as.
    current = guest.ssh(f"cat {performance}/current.json").stdout
    snapshot = json.loads(current)
    for field in ("run_id", "broker_build_id", "generation_build_id", "generation_candidate_id"):
        require(
            bool(snapshot[field]),
            f"the published snapshot does not say which {field} produced it",
            "restore the snapshot context the broker supplies",
            f"cat {performance}/current.json",
        )
    phases = snapshot["session"]["phases"]
    handshake = phases.get("generation_hello", {})
    require(
        handshake.get("count", 0) >= 1,
        "the snapshot counted no generation handshake, so nothing is being measured",
        "restore the broker instrumentation around the desktop protocol",
        f"cat {performance}/current.json",
    )
    painted = phases.get("frame_paint", {}).get("count", 0)
    require(
        phases.get("frame_draw", {}).get("count", 0) == painted,
        "frame_draw did not cover the frames frame_paint painted, so what a "
        "frame drew cannot be separated from what the renderer decided",
        "restore the per-frame draw accumulation in Runtime::render",
        f"cat {performance}/current.json",
    )
    require(
        snapshot["processes"]["broker"]["processes"] == 1,
        "the snapshot did not find the one broker process it was told to measure",
        "restore process attribution in the performance sampler",
        f"cat {performance}/current.json",
    )
    # Frame budget requires real display hardware timing from a running session, not an invented
    # unit-test mode.
    graphics = snapshot["graphics"]
    require(
        bool(graphics["devices"]) and all(device["driver"] for device in graphics["devices"]),
        "the snapshot named no driver for the device rendering its frames",
        "restore the graphics report the broker supplies with each snapshot",
        f"cat {performance}/current.json",
    )
    displays = graphics["displays"]
    require(
        bool(displays)
        and all(
            display["refresh_period_ms"] > 0 and display["scanout_pixels"] > 0
            for display in displays
        ),
        f"a driven display published no frame budget to measure against: {displays}",
        "restore the per-display mode and scanout size in Runtime::graphics_report",
        f"cat {performance}/current.json",
    )
    # Only that the two sections can be joined at all. A session measures every
    # output it ever drove, while the displays are the ones it is driving now,
    # so an unplugged display legitimately appears in one and not the other.
    measured_outputs = set(snapshot["session"]["outputs"])
    named = {display["output"] for display in displays}
    require(
        not measured_outputs or measured_outputs & named,
        "no output was measured under a name any display states, so a frame's cost "
        f"cannot be joined to its budget: {sorted(measured_outputs)} against {sorted(named)}",
        "key graphics.displays by the same normalized connector name the "
        "outputs measurements use",
        f"cat {performance}/current.json",
    )
    # Carry both scanout arrival metrics: the display's vblank counter in refresh periods (preferred
    # when it counts refreshes) and the broker's clock in ms (fallback when it does not).
    cadence = snapshot["session"].get("flip_cadence")
    arrivals = snapshot["session"].get("presentation_intervals")
    require(
        isinstance(cadence, dict) and isinstance(arrivals, dict),
        "the snapshot has no presentation-cadence section, so how long a frame "
        "took is readable but how often one reached the screen is not",
        "retain flip_cadence and presentation_intervals in the measurement report",
        f"cat {performance}/current.json",
    )
    arrived = set(cadence) | set(arrivals)
    require(
        not arrived or arrived & named,
        "no display's presentation is keyed by a name any display states, so how often "
        f"a frame arrived cannot be joined to the refresh period it was due in: "
        f"{sorted(arrived)} against {sorted(named)}",
        "key both presentation measurements by the same normalized connector "
        "name as graphics.displays",
        f"cat {performance}/current.json",
    )
    # An omitted flip_cadence is normal when a broken vblank counter repeats or ticks once per flip
    # (not clamped to 1s); however, every cadence key must appear in presentation_intervals so the
    # clock fallback always exists.
    require(
        not set(cadence) - set(arrivals),
        "a display published a presentation cadence with no interval on the clock beside "
        f"it, so the measurement a reader falls back to when a counter cannot be believed "
        f"is missing for {sorted(set(cadence) - set(arrivals))}",
        "record the flip-to-flip interval for every presented frame, whatever "
        "the display's vblank counter turned out to be counting",
        f"cat {performance}/current.json",
    )
    if snapshot["session"]["counters"].get("frames_queued", 0) > 0:
        require(
            any(display["format"] and display["modifier"] for display in displays),
            "frames were scanned out but no display said what buffer they were "
            "written into, which is what separates a cost the content drives "
            "from one the surface does",
            "record the primary plane's format and modifier in Runtime::render",
            f"cat {performance}/current.json",
        )
    history = guest.ssh(f"wc -l < {performance}/history.jsonl").stdout.strip()
    require(
        int(history) >= 1,
        "the retained performance history is empty",
        "restore the history append in the performance writer",
        f"wc -l < {performance}/history.jsonl",
    )

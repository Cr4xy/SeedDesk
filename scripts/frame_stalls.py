#!/usr/bin/env python3
"""Join SeedDesk's two frame-stall records for one session or since boot.

The broker writes to the selected runtime performance directory: one content-free snapshot
a minute of what the compositor did, including how many frames ran longer than
their display's refresh period and, per display, how long those frames ran and
how many of that display's own refreshes each presented frame arrived after.
Task Manager's background half writes ``frame-stalls-v3.json``: what every
SeedDesk-owned component measured about its own frames, partitioned by session
and by minute. Neither says on its own which minutes stalled and who was slow
in them. This reads both and prints them as one table, one row per broker
snapshot, followed by each component's share of the selected session and what
one device pixel cost it, so components drawing at 100%, 175% and 200% can be
compared at all. ``docs/agents/reference/PERFORMANCE.md`` explains both records.

The join is exact to within one minute: the broker snapshots on its own clock
and the component series is bucketed by wall-clock minute, so a minute bucket
is placed in the snapshot interval its midpoint falls in.
"""

from __future__ import annotations

import seeddesk_locations as locations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import statistics
import sys
import time

def performance_directory(environ=None) -> Path:
    environ = os.environ if environ is None else environ
    return Path(environ.get("SEEDDESK_PERFORMANCE", locations.resolve("PERFORMANCE_DIRECTORY")))


PERFORMANCE_DIRECTORY = performance_directory()
HISTORY_FILES = ("history.previous.jsonl", "history.jsonl")
CURRENT_FILE = "current.json"
STALLS_DIRECTORY = "seeddesk-task-manager"
STALLS_FILE = "frame-stalls-v3.json"
MINUTE_MS = 60_000
OVER_BUDGET_SUFFIX = ".frames_over_budget"
MISSED_SUFFIX = ".vblanks_missed"
# Component distributions use four sub-buckets per power of two from one
# microsecond, exactly as crates/seeddesk-stall-client/src/lib.rs declares them.
LATENCY_BUCKETS = 144
SUB_BUCKET_BITS = 2
SUB_BUCKETS = 1 << SUB_BUCKET_BITS
LOCAL_TIME_FORMAT = "%Y-%m-%d %H:%M:%S"
# A site that is the component's ordinary one needs no name in a column
# heading; only a second site of the same component does.
ORDINARY_SITES = ("window-frame", "shell-update")


def stalls_path(environ=None) -> Path:
    environ = os.environ if environ is None else environ
    state_home = environ.get("XDG_STATE_HOME", "")
    if state_home and Path(state_home).is_absolute():
        base = Path(state_home)
    else:
        base = Path(environ.get("HOME", "")) / ".local" / "state"
    return base / STALLS_DIRECTORY / STALLS_FILE


def boot_unix_seconds(proc_stat: Path = Path("/proc/stat")) -> float | None:
    try:
        for line in proc_stat.read_text(encoding="utf-8").splitlines():
            if line.startswith("btime "):
                return float(line.split()[1])
    except (OSError, ValueError, IndexError):
        pass
    try:
        uptime = float(Path("/proc/uptime").read_text(encoding="utf-8").split()[0])
    except (OSError, ValueError, IndexError):
        return None
    return time.time() - uptime


def read_json(path: Path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def read_snapshots(directory: Path) -> list[dict]:
    """Every retained snapshot, oldest first, one per session and sequence."""
    seen = set()
    snapshots = []
    for name in HISTORY_FILES:
        try:
            lines = (directory / name).read_text(encoding="utf-8").splitlines()
        except OSError:
            continue
        for line in lines:
            line = line.strip()
            if not line:
                continue
            try:
                snapshot = json.loads(line)
            except ValueError:
                continue
            if not isinstance(snapshot, dict):
                continue
            key = (snapshot.get("run_id"), snapshot.get("sequence"))
            if key in seen:
                continue
            seen.add(key)
            snapshots.append(snapshot)
    snapshots.sort(
        key=lambda snapshot: (
            snapshot.get("captured_unix_seconds", 0),
            snapshot.get("sequence", 0),
        )
    )
    return snapshots


# --- the component-side latency histogram, ported from the stall client ---


def latency_bucket_index(nanoseconds: int) -> int:
    micros = (nanoseconds + 999) // 1_000
    if micros < SUB_BUCKETS:
        return micros
    octave = micros.bit_length() - 1
    sub = (micros >> (octave - SUB_BUCKET_BITS)) - SUB_BUCKETS
    index = (octave - SUB_BUCKET_BITS + 1) * SUB_BUCKETS + sub
    return min(index, LATENCY_BUCKETS - 1)


def latency_bucket_upper_ns(index: int) -> int:
    if index < SUB_BUCKETS:
        upper_micros = max(index, 1)
    else:
        octave = index // SUB_BUCKETS + SUB_BUCKET_BITS - 1
        sub = index % SUB_BUCKETS
        shift = octave - SUB_BUCKET_BITS
        upper_micros = ((SUB_BUCKETS + sub) << shift) + (1 << shift)
    return upper_micros * 1_000


def quantile_ns(timing: dict, numerator: int, denominator: int) -> int:
    """An upper bound on the requested latency quantile of one distribution."""
    frames = int(timing.get("frames", 0))
    buckets = timing.get("latency_buckets") or []
    max_elapsed = int(timing.get("max_elapsed_ns", 0))
    if denominator == 0 or frames == 0 or len(buckets) != LATENCY_BUCKETS:
        return max_elapsed
    rank = (frames * numerator + denominator - 1) // denominator
    seen = 0
    for index, bucket in enumerate(buckets):
        seen += int(bucket)
        if seen >= max(rank, 1):
            if index == LATENCY_BUCKETS - 1:
                return max_elapsed
            return min(latency_bucket_upper_ns(index), max_elapsed)
    return max_elapsed


def merge_timings(timings: list[dict]) -> dict:
    merged = {
        "frames": 0,
        "total_elapsed_ns": 0,
        "min_elapsed_ns": None,
        "max_elapsed_ns": 0,
        "cpu_ns": 0,
        "cpu_elapsed_ns": 0,
        "cpu_frames": 0,
        "latency_buckets": [0] * LATENCY_BUCKETS,
        "stages": [],
    }
    stages: dict[str, dict] = {}
    for timing in timings:
        for name in ("frames", "total_elapsed_ns", "cpu_ns", "cpu_elapsed_ns", "cpu_frames"):
            merged[name] += int(timing.get(name, 0))
        merged["max_elapsed_ns"] = max(merged["max_elapsed_ns"], int(timing.get("max_elapsed_ns", 0)))
        minimum = timing.get("min_elapsed_ns")
        if minimum is not None:
            merged["min_elapsed_ns"] = (
                int(minimum)
                if merged["min_elapsed_ns"] is None
                else min(merged["min_elapsed_ns"], int(minimum))
            )
        buckets = timing.get("latency_buckets") or []
        if len(buckets) == LATENCY_BUCKETS:
            merged["latency_buckets"] = [
                a + int(b) for a, b in zip(merged["latency_buckets"], buckets)
            ]
        for stage in timing.get("stages") or []:
            entry = stages.setdefault(
                stage.get("stage", "?"), {"stage": stage.get("stage", "?"), "frames": 0, "total_ns": 0, "max_ns": 0}
            )
            entry["frames"] += int(stage.get("frames", 0))
            entry["total_ns"] += int(stage.get("total_ns", 0))
            entry["max_ns"] = max(entry["max_ns"], int(stage.get("max_ns", 0)))
    if merged["min_elapsed_ns"] is None:
        merged["min_elapsed_ns"] = 0
    merged["stages"] = sorted(stages.values(), key=lambda stage: stage["stage"])
    return merged


def dominant_stage(timing: dict) -> str | None:
    stages = timing.get("stages") or []
    if not stages:
        return None
    best = max(stages, key=lambda stage: int(stage.get("total_ns", 0)))
    return best.get("stage")


def cpu_percent(timing: dict) -> float | None:
    cpu_elapsed = int(timing.get("cpu_elapsed_ns", 0))
    if int(timing.get("cpu_frames", 0)) == 0 or cpu_elapsed == 0:
        return None
    return int(timing.get("cpu_ns", 0)) * 100.0 / cpu_elapsed


def occurrence_stage(occurrence: dict) -> str | None:
    stages = occurrence.get("stages") or []
    if not stages:
        return None
    return max(stages, key=lambda stage: int(stage.get("elapsed_ns", 0))).get("stage")




def positive_int(value) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        return None
    return value


def device_pixels(context: dict) -> int | None:
    """Device pixels rendered for a slow-frame context; ms alone misleads across 100%/175%/200%
    display scales (3-4x pixel difference). Logical width and height are scaled and truncated (`//
    100`) to match how compositor surfaces are sized for output.
    """
    width = positive_int(context.get("logical_width"))
    height = positive_int(context.get("logical_height"))
    scale = positive_int(context.get("scale_percent"))
    if width is None or height is None or scale is None:
        return None
    # A count, or nothing: a window too small to keep a device pixel at this
    # scale is not a zero-cost frame, it is a frame with no usable dimensions.
    return positive_int((width * scale // 100) * (height * scale // 100))


def per_pixel_rate(nanoseconds, pixels: int) -> float | None:
    if isinstance(nanoseconds, bool) or not isinstance(nanoseconds, (int, float)) or nanoseconds < 0:
        return None
    return nanoseconds / pixels


def rate_summary(values: list[float]) -> dict | None:
    if not values:
        return None
    median = statistics.median(values)
    return {
        "median": median,
        "min": min(values),
        "max": max(values),
        # How much dearer the dearest of these frames was than the middle one.
        # A window that draws the same thing every frame stays near one; a
        # window with a second, costlier thing to draw reports the multiple.
        "spread": (max(values) / median) if median > 0 else None,
    }


# A finding whose dearest retained frame costs at least this much more per
# device pixel than its middle one was not drawing one thing at one price. The
# median alone then describes neither population, so the report says so.
SPREAD_WORTH_NAMING = 2.0


def widely_spread(raster: dict | None) -> bool:
    if not raster or not raster.get("contexts"):
        return False
    wall = raster.get("wall_ns_per_device_pixel")
    spread = wall.get("spread") if wall else None
    return spread is not None and spread >= SPREAD_WORTH_NAMING


def raster_cost(contexts: list[dict]) -> dict | None:
    """Per-device-pixel cost of retained slow frames only (64-entry ring turns over in seconds on
    busy findings, not all frames). Wall and CPU times stay separate because a frame that waited is
    not a frame that computed.
    """
    measured = []
    without_dimensions = 0
    for context in contexts:
        pixels = device_pixels(context)
        wall = per_pixel_rate(context.get("elapsed_ns"), pixels) if pixels else None
        if pixels is None or wall is None:
            without_dimensions += 1
            continue
        measured.append({"scale_percent": int(context["scale_percent"]), "device_pixels": pixels,
                         "wall": wall, "cpu": per_pixel_rate(context.get("cpu_ns"), pixels)})
    if not measured:
        if not without_dimensions:
            return None
        return {"contexts": 0, "contexts_without_dimensions": without_dimensions,
                "scales_percent": [], "device_pixels_median": None,
                "wall_ns_per_device_pixel": None, "cpu_ns_per_device_pixel": None, "by_scale": []}
    cpu_rates = [row["cpu"] for row in measured if row["cpu"] is not None]
    by_scale = []
    for scale in sorted({row["scale_percent"] for row in measured}):
        group = [row for row in measured if row["scale_percent"] == scale]
        group_cpu = [row["cpu"] for row in group if row["cpu"] is not None]
        by_scale.append({
            "scale_percent": scale,
            "contexts": len(group),
            "device_pixels_median": statistics.median(row["device_pixels"] for row in group),
            "device_pixels_min": min(row["device_pixels"] for row in group),
            "device_pixels_max": max(row["device_pixels"] for row in group),
            "wall_ns_per_device_pixel": rate_summary([row["wall"] for row in group]),
            "cpu_ns_per_device_pixel": rate_summary(group_cpu),
        })
    return {
        "contexts": len(measured),
        "contexts_without_dimensions": without_dimensions,
        "scales_percent": [group["scale_percent"] for group in by_scale],
        "device_pixels_median": statistics.median(row["device_pixels"] for row in measured),
        "wall_ns_per_device_pixel": rate_summary([row["wall"] for row in measured]),
        "cpu_ns_per_device_pixel": rate_summary(cpu_rates),
        "by_scale": by_scale,
        "source": "retained slow-frame contexts inside the selection, not every frame",
    }




class Selection:

    def __init__(self, label: str, start_seconds: float | None, end_seconds: float | None, run_id: str | None):
        self.label = label
        self.start_seconds = start_seconds
        self.end_seconds = end_seconds
        self.run_id = run_id

    def contains_snapshot(self, snapshot: dict) -> bool:
        if self.run_id is not None and snapshot.get("run_id") != self.run_id:
            return False
        captured = snapshot.get("captured_unix_seconds", 0)
        if self.start_seconds is not None and captured < self.start_seconds:
            return False
        if self.end_seconds is not None and captured > self.end_seconds:
            return False
        return True

    def contains_ms(self, at_ms: int) -> bool:
        if self.start_seconds is not None and at_ms < self.start_seconds * 1000:
            return False
        if self.end_seconds is not None and at_ms > self.end_seconds * 1000:
            return False
        return True

    def as_json(self) -> dict:
        return {
            "label": self.label,
            "start_unix_seconds": self.start_seconds,
            "end_unix_seconds": self.end_seconds,
            "run_id": self.run_id,
        }


def parse_instant(value: str) -> float:
    try:
        return float(value)
    except ValueError:
        pass
    parsed = datetime.strptime(value, LOCAL_TIME_FORMAT)
    return parsed.timestamp()


def resolve_selection(
    since: str,
    until: str | None,
    run_id: str | None,
    current: dict | None,
    boot_seconds: float | None,
) -> Selection:
    end_seconds = parse_instant(until) if until else None
    if since == "session":
        chosen = run_id or (current or {}).get("run_id")
        if not chosen:
            raise SystemExit(
                "no current session: the performance record has no current.json; "
                "name a session with --run-id or select --since boot"
            )
        return Selection(f"session {chosen}", None, end_seconds, chosen)
    if since == "boot":
        if boot_seconds is None:
            raise SystemExit("this machine's boot time is not readable; give --since a time instead")
        label = f"since boot at {format_instant(boot_seconds, False)}"
        return Selection(label, boot_seconds, end_seconds, run_id)
    start = parse_instant(since)
    return Selection(f"since {format_instant(start, False)}", start, end_seconds, run_id)


def session_started(snapshot: dict) -> float | None:
    captured = snapshot.get("captured_unix_seconds")
    uptime = snapshot.get("session_uptime_seconds")
    if not isinstance(captured, (int, float)) or not isinstance(uptime, (int, float)):
        return None
    return float(captured) - float(uptime)


def bounded_to_session(selection: Selection, snapshots: list[dict]) -> Selection:
    """Bound a run_id selection to [session_start, next_session_start) because minute series and
    slow-frame rings carry only timestamps; otherwise earlier sessions' worst frames leak into the
    current session. Explicit start_seconds is preserved.
    """
    if selection.run_id is None or selection.start_seconds is not None:
        return selection
    starts = [
        started
        for snapshot in snapshots
        if snapshot.get("run_id") == selection.run_id
        and (started := session_started(snapshot)) is not None
    ]
    if not starts:
        return selection
    start = min(starts)
    later = [
        started
        for snapshot in snapshots
        if snapshot.get("run_id") != selection.run_id
        and (started := session_started(snapshot)) is not None
        and started > start
    ]
    end = selection.end_seconds
    if later:
        end = min(later) if end is None else min(end, min(later))
    return Selection(selection.label, start, end, selection.run_id)




def finding_key(finding: dict) -> str:
    return f"{finding.get('component', '?')}/{finding.get('site', '?')}"


def column_name(finding: dict) -> str:
    component = finding.get("component", "?")
    site = finding.get("site", "?")
    if site in ORDINARY_SITES:
        return component
    short = site.replace("-frame", "")
    return f"{component}:{short}"


def phase_tail(phases: dict, name: str) -> tuple[float | None, float | None]:
    phase = phases.get(name) if isinstance(phases, dict) else None
    if not isinstance(phase, dict):
        return (None, None)
    return (phase.get("p99_ms"), phase.get("max_ms"))


def build_rows(snapshots: list[dict], findings: list[dict]) -> list[dict]:
    rows = []
    previous_generation: dict = {}
    for snapshot in snapshots:
        if snapshot.get("private"):
            continue
        interval = snapshot.get("interval") or {}
        counters = interval.get("counters") or {}
        outputs = interval.get("outputs") or {}
        cadence = interval.get("flip_cadence") or {}
        arrivals = interval.get("presentation_intervals") or {}
        stalls = interval.get("stalls") or {}
        phases = interval.get("phases") or {}
        system = snapshot.get("system") or {}
        captured = float(snapshot.get("captured_unix_seconds", 0))
        seconds = float(snapshot.get("interval_seconds") or 60.0)
        run_id = snapshot.get("run_id")
        generation = snapshot.get("generation_build_id")
        reload = run_id in previous_generation and previous_generation[run_id] != generation
        previous_generation[run_id] = generation
        per_output = {}
        for key, tally in outputs.items():
            if key.endswith(OVER_BUDGET_SUFFIX) and isinstance(tally, dict):
                per_output.setdefault(key[: -len(OVER_BUDGET_SUFFIX)], {}).update(
                    {
                        "count": int(tally.get("count", 0)),
                        "mean_ms": tally.get("mean_ms"),
                        "max_ms": tally.get("max_ms"),
                    }
                )
            elif key.endswith(MISSED_SUFFIX) and isinstance(tally, dict):
                per_output.setdefault(key[: -len(MISSED_SUFFIX)], {})["vblanks_missed"] = int(
                    tally.get("count", 0)
                )
        # Broker-clock intervals between presented frames; collected regardless of cadence because
        # displays whose vblank counter does not count refreshes rely on it.
        for name, tally in arrivals.items():
            if isinstance(tally, dict):
                per_output.setdefault(name, {})["arrival"] = {
                    "count": int(tally.get("count", 0)),
                    "mean_ms": tally.get("mean_ms"),
                    "max_ms": tally.get("max_ms"),
                }
        # A display can present late without any frame running over budget, so
        # cadence names displays the over-budget tally never mentions.
        for name, distribution in cadence.items():
            if not isinstance(distribution, dict):
                continue
            entry = per_output.setdefault(name, {})
            # Cadence coverage proves this display was measured, so an absent
            # missed-refresh tally is a zero rather than an unknown.
            entry.setdefault("vblanks_missed", 0)
            entry["cadence"] = {
                "intervals": int(distribution.get("intervals", 0)),
                "periods": int(distribution.get("periods", 0)),
                "skipped_periods": int(distribution.get("skipped_periods", 0)),
                "on_clock": int(distribution.get("on_clock", 0)),
                "mean_periods": distribution.get("mean_periods"),
                "p50_periods": distribution.get("p50_periods"),
                "p99_periods": distribution.get("p99_periods"),
                "max_periods": distribution.get("max_periods"),
            }
        start_ms = int((captured - seconds) * 1000)
        end_ms = int(captured * 1000)
        components: dict[str, dict] = {}
        for finding in findings:
            for minute in finding.get("minutes") or []:
                midpoint = int(minute.get("minute_start_ms", 0)) + MINUTE_MS // 2
                if start_ms <= midpoint < end_ms:
                    entry = components.setdefault(finding_key(finding), {"frames": 0, "missed": 0})
                    entry["frames"] += int(minute.get("frames", 0))
                    entry["missed"] += int(minute.get("occurrences", 0))
        render_p99, render_max = phase_tail(phases, "frame_render")
        flip_p99, flip_max = phase_tail(phases, "page_flip")
        rows.append(
            {
                "captured_unix_seconds": captured,
                "sequence": snapshot.get("sequence"),
                "run_id": run_id,
                "interval_seconds": seconds,
                "generation_build_id": generation,
                "generation_reload": reload,
                "frames_over_budget": int(counters.get("frames_over_budget", 0)),
                "vblanks_missed": int(counters.get("vblanks_missed", 0)),
                "frames_queued": int(counters.get("frames_queued", 0)),
                "frames_skipped": int(counters.get("frames_skipped", 0)),
                "page_flips": int(counters.get("page_flips", 0)),
                "outputs": per_output,
                # The holes between the phases. `loop_turn` has no idle case,
                # so its maximum is the one number that says whether the broker
                # itself stopped during this minute.
                "stalls": {
                    name: {
                        "count": int(entry.get("count", 0)),
                        "p99_ms": entry.get("p99_ms"),
                        "max_ms": entry.get("max_ms"),
                    }
                    for name, entry in stalls.items()
                    if isinstance(entry, dict)
                },
                "frame_render_p99_ms": render_p99,
                "frame_render_max_ms": render_max,
                "page_flip_p99_ms": flip_p99,
                "page_flip_max_ms": flip_max,
                "load_average_1m": system.get("load_average_1m"),
                "components": components,
            }
        )
    return rows


def partial_runs(finding: dict, selection: Selection) -> list[dict]:
    if selection.run_id is not None:
        return []
    return [run for run in finding.get("runs") or []
            if (selection.end_seconds is None or int(run.get("first_at_ms", 0)) <= selection.end_seconds * 1000)
            and (selection.start_seconds is None or int(run.get("last_at_ms", 0)) >= selection.start_seconds * 1000)
            and not (selection.contains_ms(int(run.get("first_at_ms", 0)))
                     and selection.contains_ms(int(run.get("last_at_ms", 0))))]


def selected_minutes(finding: dict, selection: Selection) -> list[dict]:
    return [minute for minute in finding.get("minutes") or []
            if selection.contains_ms(int(minute.get("minute_start_ms", 0)) + MINUTE_MS // 2)]


def finding_share(finding: dict, selection: Selection, *, run_bounds: Selection | None = None) -> dict:
    runs = finding.get("runs") or []
    if selection.run_id is not None:
        # Whole-run totals must fit the person's bounds. The derived session
        # span only scopes the unpartitioned minute series and frame contexts.
        run_bounds = selection if run_bounds is None else run_bounds
        matched = [
            run for run in runs
            if run.get("run_id") == selection.run_id
            and run_bounds.contains_ms(int(run.get("first_at_ms", 0)))
            and run_bounds.contains_ms(int(run.get("last_at_ms", 0)))
        ]
    else:
        matched = [
            run
            for run in runs
            if selection.contains_ms(int(run.get("first_at_ms", 0)))
            and selection.contains_ms(int(run.get("last_at_ms", 0)))
        ]
    share = {
        "component": finding.get("component"),
        "site": finding.get("site"),
        "column": column_name(finding),
        "source": None,
        "frames": 0,
        "missed": 0,
        "missed_percent": None,
        "p99_ms": None,
        "max_ms": None,
        "cpu_percent": None,
        "dominant_stage": None,
        "raster": None,
        "runs": [run.get("run_id") for run in matched],
        "worst": None,
    }
    minutes = selected_minutes(finding, selection)
    if matched and not (partial_runs(finding, selection) and minutes):
        timing = merge_timings([run.get("timing") or {} for run in matched])
        share["source"] = "runs"
        share["frames"] = timing["frames"]
        share["missed"] = sum(int(run.get("occurrences", 0)) for run in matched)
        share["p99_ms"] = quantile_ns(timing, 99, 100) / 1e6
        share["max_ms"] = timing["max_elapsed_ns"] / 1e6
        share["cpu_percent"] = cpu_percent(timing)
        share["dominant_stage"] = dominant_stage(timing)
        first = min(int(run.get("first_at_ms", 0)) for run in matched)
        last = max(int(run.get("last_at_ms", 0)) for run in matched)
    else:
        if minutes:
            share["runs"] = []
            share["source"] = "minutes"
            share["frames"] = sum(int(minute.get("frames", 0)) for minute in minutes)
            share["missed"] = sum(int(minute.get("occurrences", 0)) for minute in minutes)
            first = min(int(minute.get("minute_start_ms", 0)) for minute in minutes)
            last = max(int(minute.get("minute_start_ms", 0)) for minute in minutes) + MINUTE_MS
        elif runs or finding.get("minutes"):
            # The finding keeps a series, and none of it falls inside the
            # selection: it drew nothing here. Its totals are every other
            # session's, which is exactly what this share must not report.
            first = last = 0
        else:
            timing = finding.get("timing") or {}
            share["source"] = "cumulative"
            share["frames"] = int(timing.get("frames", 0))
            share["missed"] = int(finding.get("total_occurrences", 0))
            share["p99_ms"] = quantile_ns(timing, 99, 100) / 1e6 if timing else None
            share["max_ms"] = int(timing.get("max_elapsed_ns", 0)) / 1e6 if timing else None
            share["cpu_percent"] = cpu_percent(timing) if timing else None
            share["dominant_stage"] = dominant_stage(timing) if timing else None
            first = int(finding.get("first_frame_at_ms", 0))
            last = int(finding.get("last_frame_at_ms", 0))
    if share["frames"]:
        share["missed_percent"] = share["missed"] * 100.0 / share["frames"]
    share["first_at_ms"] = first
    share["last_at_ms"] = last
    # The dimensions live only on the retained contexts, so the raster cost
    # covers exactly the window the rest of this row describes.
    share["raster"] = raster_cost(
        [
            context
            for context in finding.get("recent") or []
            if isinstance(context, dict)
            and first <= int(context.get("occurred_at_ms", 0)) <= last
            and selection.contains_ms(int(context.get("occurred_at_ms", 0)))
        ]
    )
    worst = finding.get("worst")
    if isinstance(worst, dict):
        at = int(worst.get("occurred_at_ms", 0))
        if first <= at <= last and selection.contains_ms(at):
            pixels = device_pixels(worst)
            share["worst"] = {
                "occurred_at_ms": at,
                "elapsed_ms": int(worst.get("elapsed_ns", 0)) / 1e6,
                "budget_ms": int(worst.get("budget_ns", 0)) / 1e6,
                "trigger": worst.get("trigger"),
                "view": worst.get("view"),
                "change": worst.get("change"),
                "stage": occurrence_stage(worst),
                "process_id": worst.get("process_id"),
                "frame_number": worst.get("frame_number"),
                "scale_percent": worst.get("scale_percent"),
                "device_pixels": pixels,
                "wall_ns_per_device_pixel": per_pixel_rate(worst.get("elapsed_ns"), pixels) if pixels else None,
            }
    return share


def application_frames(snapshots: list[dict]) -> list[dict]:
    """Aggregate broker-measured per-app frame stats: counts sum across snapshots, while
    non-additive quantiles take the worst reported minute's tail.
    """
    reasons = ("no_deadline", "no_prior_frame", "unavailable_clock", "idle_span")
    totals: dict[str, dict] = {}
    for snapshot in snapshots:
        measured = (snapshot.get("interval") or {}).get("application_frames")
        if not isinstance(measured, dict):
            continue
        for application, report in measured.items():
            if not isinstance(report, dict):
                continue
            work = report.get("work") if isinstance(report.get("work"), dict) else {}
            pacing = report.get("pacing") if isinstance(report.get("pacing"), dict) else {}
            responses = report.get("input") if isinstance(report.get("input"), dict) else {}
            answered = responses.get("answered") if isinstance(responses.get("answered"), dict) else {}
            entry = totals.setdefault(
                application,
                {
                    "application": application,
                    "frames": 0,
                    "measured_frames": 0,
                    "unmeasured": dict.fromkeys(reasons, 0),
                    "unmeasured_unexplained": 0,
                    "late_frames": 0,
                    "work_p99_ms": None,
                    "work_max_ms": None,
                    "worst_work_ms": None,
                    "worst_period_ms": None,
                    "pacing_intervals": 0,
                    "pacing_periods": 0,
                    "pacing_on_clock": 0,
                    "pacing_max_periods": None,
                    "inputs_answered": 0,
                    "inputs_slow": 0,
                    "inputs_unattributed": 0,
                    "response_p99_ms": None,
                    "response_max_ms": None,
                },
            )
            missing = report.get("unmeasured")
            explained = 0
            if isinstance(missing, dict):
                for reason in reasons:
                    count = max(0, int(missing.get(reason) or 0))
                    entry["unmeasured"][reason] += count
                    explained += count
            entry["unmeasured_unexplained"] += max(
                0, int(report.get("frames") or 0) - int(report.get("measured_frames") or 0) - explained
            )
            for name, source, key in (
                ("frames", report, "frames"),
                ("measured_frames", report, "measured_frames"),
                ("late_frames", report, "late_frames"),
                ("pacing_intervals", pacing, "intervals"),
                ("pacing_periods", pacing, "periods"),
                ("pacing_on_clock", pacing, "on_clock"),
                ("inputs_answered", answered, "count"),
                ("inputs_slow", responses, "slow"),
                ("inputs_unattributed", responses, "unattributed"),
            ):
                entry[name] += int(source.get(key) or 0)
            for name, source, key in (
                ("work_p99_ms", work, "p99_ms"),
                ("work_max_ms", work, "max_ms"),
                ("pacing_max_periods", pacing, "max_periods"),
                ("response_p99_ms", answered, "p99_ms"),
                ("response_max_ms", answered, "max_ms"),
            ):
                value = source.get(key)
                # A minute that measured nothing reports zeros for its tails.
                if isinstance(value, (int, float)) and value > 0:
                    entry[name] = value if entry[name] is None else max(entry[name], value)
            worst, period = report.get("worst_work_ms"), report.get("worst_period_ms")
            if isinstance(worst, (int, float)) and isinstance(period, (int, float)) and period > 0:
                held = entry["worst_work_ms"]
                if held is None or worst * entry["worst_period_ms"] > held * period:
                    entry["worst_work_ms"], entry["worst_period_ms"] = worst, period
    applications = []
    for entry in totals.values():
        measured = entry["measured_frames"]
        entry["late_percent"] = 100.0 * entry["late_frames"] / measured if measured else None
        intervals = entry["pacing_intervals"]
        entry["pacing_mean_periods"] = entry["pacing_periods"] / intervals if intervals else None
        entry["pacing_on_clock_percent"] = (
            100.0 * entry["pacing_on_clock"] / intervals if intervals else None
        )
        applications.append(entry)
    applications.sort(key=lambda entry: (-entry["late_frames"], -entry["inputs_slow"], entry["application"]))
    return applications


def application_operations(snapshots: list[dict]) -> dict:
    """Merge interval operations while retaining the exact maximum's provenance. Null slots or
    missing groups (old/stopped/blocked client, unpublished tail) are not zero-cost, and spans nest
    so never sum them.
    """
    rows = {}
    observed = {}
    declared = {}
    for snapshot in snapshots:
        groups = (snapshot.get("interval") or {}).get("application_operations") or {}
        for application, operations in groups.items():
            if not isinstance(operations, dict):
                continue
            observed[application] = observed.get(application, 0) + 1
            declared.setdefault(application, set()).update(operations)
            for operation, timing in operations.items():
                if not isinstance(timing, dict) or not timing.get("count"):
                    continue
                key = (application, operation)
                row = rows.setdefault(key, {
                    "application": application, "operation": operation,
                    "count": 0, "total_us": 0, "max_us": -1,
                    "cpu_count": 0, "cpu_total_us": 0, "cpu_wall_us": 0,
                    "work_count": 0, "work_units": 0, "clamped": 0,
                })
                for field in ("count", "total_us", "cpu_count", "cpu_total_us", "cpu_wall_us",
                              "work_count", "work_units", "clamped"):
                    row[field] += timing.get(field, 0)
                if timing["max_us"] > row["max_us"]:
                    row["max_us"] = timing["max_us"]
                    row["worst"] = timing.get("worst")
                    row["snapshot_run_id"] = snapshot.get("run_id")
                    row["snapshot_sequence"] = snapshot.get("sequence")
                    row["snapshot_unix_seconds"] = snapshot.get("captured_unix_seconds")
    return {
        "rows": sorted(rows.values(), key=lambda row: (-row["max_us"], row["application"], row["operation"])),
        "snapshots_selected": len(snapshots),
        "snapshots_with_application": observed,
        "unobserved_operations": {
            app: sorted(op for op in ops if (app, op) not in rows)
            for app, ops in sorted(declared.items())
        },
    }


def sequence_gaps(snapshots: list[dict]) -> int:
    gaps = 0
    previous: dict = {}
    for snapshot in snapshots:
        run_id = snapshot.get("run_id")
        sequence = snapshot.get("sequence")
        if run_id in previous and isinstance(sequence, int) and sequence != previous[run_id] + 1:
            gaps += 1
        previous[run_id] = sequence
    return gaps


def analyze(
    snapshots: list[dict],
    current: dict | None,
    stalls: dict | None,
    selection: Selection,
    performance_directory: Path,
    stalls_file: Path,
) -> dict:
    selected = [snapshot for snapshot in snapshots if selection.contains_snapshot(snapshot)]
    run_bounds = selection
    selection = bounded_to_session(selection, snapshots)
    findings = [
        finding
        for finding in (stalls or {}).get("findings") or []
        if isinstance(finding, dict)
    ]
    rows = build_rows(selected, findings)
    applications = application_frames(selected)
    operations = application_operations(selected)
    shares = [finding_share(finding, selection, run_bounds=run_bounds) for finding in findings]
    shares = [
        share
        for share in shares
        if share["source"] is not None and (share["source"] != "cumulative" or share["frames"])
    ]
    shares.sort(key=lambda share: (-share["missed"], share["column"]))
    latest = selected[-1] if selected else current
    displays = []
    for display in ((latest or {}).get("graphics") or {}).get("displays") or []:
        displays.append(
            {
                "output": display.get("output") or display.get("name"),
                "width": display.get("width"),
                "height": display.get("height"),
                "refresh_hz": (display.get("refresh_mhz") or 0) / 1000.0,
                "refresh_period_ms": display.get("refresh_period_ms"),
            }
        )
    notes = []
    for finding in findings:
        partial = partial_runs(finding, selection)
        if not partial:
            continue
        minutes = selected_minutes(finding, selection)
        label = f"{finding.get('component')}/{finding.get('site')}"
        if minutes:
            oldest = min(int(minute.get("minute_start_ms", 0)) for minute in finding.get("minutes") or [])
            if selection.start_seconds is not None and oldest > selection.start_seconds * 1000:
                notes.append(f"{label}: counts start at the oldest kept minute {format_clock(oldest / 1000, True)} UTC; "
                             "frames of this range before it are no longer kept minute by minute and are not counted")
        else:
            for run in partial:
                notes.append(f"{label}: partially covered session {run.get('run_id')} has frames inside the range "
                             "that are not counted because no minute of it is kept there")
    covered = operations["snapshots_with_application"].get("mutator", 0)
    if not covered:
        notes.append("no continuous Mutator UI operation coverage in these snapshots; absence does not mean fast work")
    elif covered < len(selected):
        notes.append(f"Mutator UI operations reported in {covered}/{len(selected)} selected snapshots; remaining intervals have absent coverage")
    sessions = sorted({snapshot.get("run_id") for snapshot in selected if snapshot.get("run_id")})
    if not selected:
        notes.append("no performance snapshot falls inside the selection")
    gaps = sequence_gaps(selected)
    if gaps:
        notes.append(f"{gaps} sequence gap(s) inside the selected snapshots: some minutes were never written")
    private = sum(1 for snapshot in selected if snapshot.get("private"))
    if private:
        notes.append(
            f"{private} private interval(s) skipped: the lock screen or an administrator password "
            "prompt held the keyboard, so no desktop measurements were recorded"
        )
    if stalls is None:
        notes.append(f"stall document {stalls_file} is absent or unreadable: component columns are empty")
    else:
        if not any(finding.get("runs") for finding in findings):
            notes.append(
                "the stall document carries no session partition yet: shares fall back to the "
                "minute series or to cumulative totals, and only a Task Manager receiver started "
                "by this SeedDesk stamps one"
            )
        if not any(finding.get("minutes") for finding in findings):
            notes.append(
                "the stall document carries no minute series yet: component columns stay empty "
                "until the updated Task Manager receiver has run"
            )
    if rows and not any(
        "count" in tally for row in rows for tally in row["outputs"].values()
    ):
        notes.append(
            "no per-display over-budget tally in these snapshots: either no display missed a "
            "frame or the broker predates that tally, so only the session-wide count is shown"
        )
    if rows and not any(
        "cadence" in tally for row in rows for tally in row["outputs"].values()
    ):
        notes.append(
            "no presentation cadence in these snapshots: the broker predates it, so how long "
            "each frame took is readable but how often one arrived is not"
        )
    notes.append(
        "cad is refresh periods between presented frames, p50/p99: 1/1 is a display "
        "presenting on its own clock. miss counts refreshes that showed nothing new while "
        "the desktop already had a frame waiting; refreshes an idle desktop left unfilled "
        "are legitimate and are not counted"
    )
    notes.append(
        "component columns are minute buckets placed in the snapshot whose interval holds "
        "their midpoint, so the join is exact to within one minute"
    )
    if selected and not any(
        isinstance((snapshot.get("interval") or {}).get("application_frames"), dict)
        for snapshot in selected
    ):
        notes.append(
            "no broker-measured application frames in these snapshots: the broker predates them, "
            "so an application that reports nothing about itself has no row at all here. They "
            "appear once SeedDesk itself has been restarted"
        )
    elif applications:
        reporting = {share["component"] for share in shares}
        silent = [
            entry["application"]
            for entry in applications
            if entry["late_frames"] and entry["application"] not in reporting
        ]
        if silent:
            notes.append(
                "late frames the broker measured for applications that report none of their own: "
                + ", ".join(silent)
                + ". The broker says that they were late and by how much; only a component's own "
                "report can say which stage of the frame it was"
            )
    measured = [share for share in shares if share["raster"] and share["raster"]["contexts"]]
    spread = [share for share in measured if widely_spread(share["raster"])]
    if spread:
        named = ", ".join(
            f"{share['component']}/{share['site']} "
            f"x{share['raster']['wall_ns_per_device_pixel']['spread']:.1f}"
            for share in spread
        )
        notes.append(
            "these findings cost widely different amounts per device pixel across their retained "
            f"frames, dearest against middle: {named}. That is one window drawing more than one "
            "thing rather than a component with one speed, so the dear frames are worth separating "
            "from the cheap ones before reading the median as the component's cost"
        )
    if measured:
        notes.append(
            f"ns/px comes from the {sum(share['raster']['contexts'] for share in measured)} retained "
            "slow-frame context(s) in the selection, not from every frame: the ring holds at most 64 per "
            "finding and a busy one turns over in seconds, so it states what the frames that missed cost "
            "per device pixel, at the scales they were drawn at"
        )
    elif shares:
        notes.append(
            "no retained slow-frame context in the selection carries dimensions, so no cost per device "
            "pixel can be reported: only the exact contexts record logical size and render scale"
        )
    return {
        "selection": selection.as_json(),
        "sources": {
            "performance_directory": os.fspath(performance_directory),
            "snapshots_retained": len(snapshots),
            "snapshots_selected": len(selected),
            "private_intervals": private,
            "sessions_selected": sessions,
            "stall_document": os.fspath(stalls_file),
            "stall_document_updated_at_ms": (stalls or {}).get("updated_at_ms"),
            "findings": len(findings),
        },
        "displays": displays,
        "rows": rows,
        "findings": shares,
        "applications": applications,
        "application_operations": operations,
        "notes": notes,
    }




def format_instant(seconds: float | None, utc: bool) -> str:
    if seconds is None:
        return "-"
    stamp = datetime.fromtimestamp(seconds, tz=timezone.utc if utc else None)
    return stamp.strftime(LOCAL_TIME_FORMAT)


def format_clock(seconds: float | None, utc: bool) -> str:
    if seconds is None:
        return "-"
    stamp = datetime.fromtimestamp(seconds, tz=timezone.utc if utc else None)
    return stamp.strftime("%H:%M:%S")


def format_ms(value) -> str:
    if value is None:
        return "-"
    return f"{float(value):.1f}"


def format_pair(first, second) -> str:
    if first is None and second is None:
        return "-"
    return f"{format_ms(first)}/{format_ms(second)}"


def format_rate(value) -> str:
    """A nanoseconds-per-device-pixel figure, small enough to need two decimals."""
    if value is None:
        return "-"
    return f"{float(value):.2f}"


def format_megapixels(pixels) -> str:
    if pixels is None:
        return "-"
    return f"{float(pixels) / 1e6:.2f}"


def format_scales(raster: dict | None) -> str:
    if not raster or not raster["scales_percent"]:
        return "-"
    return "/".join(str(scale) for scale in raster["scales_percent"])


def format_span(summary: dict | None) -> str:
    if not summary:
        return "-"
    return f"{format_rate(summary['min'])}-{format_rate(summary['max'])}"


def raster_cells(raster: dict | None) -> list[str]:
    if not raster or not raster["contexts"]:
        return ["-", "-", "-", "-"]
    wall = raster["wall_ns_per_device_pixel"]
    cpu = raster["cpu_ns_per_device_pixel"]
    return [
        format_scales(raster),
        format_megapixels(raster["device_pixels_median"]),
        f"{format_rate(wall['median'] if wall else None)}/{format_rate(cpu['median'] if cpu else None)}",
        format_span(wall),
    ]


def table(headers: list[str], rows: list[list[str]], right: set[int]) -> str:
    widths = [len(header) for header in headers]
    for row in rows:
        for index, cell in enumerate(row):
            widths[index] = max(widths[index], len(cell))
    lines = []
    for row in [headers] + rows:
        cells = []
        for index, cell in enumerate(row):
            if index in right:
                cells.append(cell.rjust(widths[index]))
            else:
                cells.append(cell.ljust(widths[index]))
        lines.append("  ".join(cells).rstrip())
    return "\n".join(lines)


def format_cadence(tally: dict) -> str:
    """Format display cadence as vblank p50/p99 refresh periods when the vblank counter counts
    refreshes, falling back to broker-clock mean/max with a `ms` suffix (so units are never
    confused) when a counter repeats or ticks once per page flip.
    """
    cadence = tally.get("cadence") or {}
    if cadence.get("intervals"):
        return f"{cadence.get('p50_periods', '?')}/{cadence.get('p99_periods', '?')}"
    arrival = tally.get("arrival") or {}
    if arrival.get("count"):
        return f"{format_ms(arrival.get('mean_ms'))}/{format_ms(arrival.get('max_ms'))}ms"
    return "-"


def format_stall(stalls, name: str) -> str:
    """Render max_ms (means hide multi-second stalls); `-` means count==0 (normal quiet desktop for
    most stalls, impossible for `loop_turn` in a running session).
    """
    entry = (stalls or {}).get(name) or {}
    if not entry.get("count"):
        return "-"
    return format_ms(entry.get("max_ms"))


def short_output(name: str) -> str:
    """`card1_dp_2` reads as `dp_2` in a heading; a single card is implied."""
    if name.startswith("card") and "_" in name:
        return name.split("_", 1)[1]
    return name


def render_text(report: dict, utc: bool) -> str:
    lines = [f"SeedDesk frame stalls: {report['selection']['label']}"]
    sources = report["sources"]
    sessions = sources["sessions_selected"]
    lines.append(
        f"Performance record {sources['performance_directory']}: "
        f"{sources['snapshots_selected']} of {sources['snapshots_retained']} retained snapshots "
        f"selected across {len(sessions)} session(s)"
    )
    updated = sources.get("stall_document_updated_at_ms")
    if updated is None:
        lines.append(f"Stall document {sources['stall_document']}: absent")
    else:
        lines.append(
            f"Stall document {sources['stall_document']}: {sources['findings']} finding(s), "
            f"updated {format_instant(updated / 1000.0, utc)}"
        )
    if report["displays"]:
        parts = []
        for display in report["displays"]:
            parts.append(
                f"{display['output']} {display['width']}x{display['height']} "
                f"{display['refresh_hz']:.0f} Hz budget {format_ms(display['refresh_period_ms'])} ms"
            )
        lines.append("Displays: " + "; ".join(parts))
    lines.append("")

    rows = report["rows"]
    outputs = sorted({name for row in rows for name in row["outputs"]})
    columns = sorted({key for row in rows for key in row["components"]})
    column_titles = {}
    for share in report["findings"]:
        column_titles[f"{share['component']}/{share['site']}"] = share["column"]
    headers = ["time", "seq", "over", "miss"]
    for name in outputs:
        headers += [
            f"over:{short_output(name)}",
            f"cad:{short_output(name)}",
            f"miss:{short_output(name)}",
        ]
    headers += ["queued", "skip", "render p99/max", "flip p99/max", "loop max",
                "cursor max", "load", "gen"]
    headers += [column_titles.get(key, key) for key in columns]
    body = []
    for row in rows:
        cells = [
            format_clock(row["captured_unix_seconds"], utc),
            str(row["sequence"]),
            str(row["frames_over_budget"]),
            str(row["vblanks_missed"]),
        ]
        for name in outputs:
            tally = row["outputs"].get(name) or {}
            over = tally.get("count")
            cells.append("-" if over is None else str(over))
            cells.append(format_cadence(tally))
            missed = tally.get("vblanks_missed")
            cells.append("-" if missed is None else str(missed))
        cells += [
            str(row["frames_queued"]),
            str(row["frames_skipped"]),
            format_pair(row["frame_render_p99_ms"], row["frame_render_max_ms"]),
            format_pair(row["page_flip_p99_ms"], row["page_flip_max_ms"]),
            format_stall(row.get("stalls"), "loop_turn"),
            format_stall(row.get("stalls"), "cursor_plane"),
            "-" if row["load_average_1m"] is None else f"{row['load_average_1m']:.1f}",
            "reload" if row["generation_reload"] else "",
        ]
        for key in columns:
            entry = row["components"].get(key)
            cells.append("-" if entry is None else f"{entry['missed']}/{entry['frames']}")
        body.append(cells)
    right = set(range(1, len(headers))) - {len(headers) - len(columns) - 1}
    if rows:
        lines.append(table(headers, body, right))
    else:
        lines.append("(no snapshots in the selection)")
    lines.append("")

    if report["findings"]:
        lines.append("Component shares of the selection (missed / frames):")
        headers = ["component", "site", "from", "missed/frames", "pct", "p99 ms", "max ms", "cpu%",
                   "scale%", "Mpx", "ns/px wall/cpu", "ns/px low-high", "stage", "worst"]
        body = []
        for share in report["findings"]:
            worst = share["worst"]
            if worst is None:
                worst_text = "-"
            else:
                # Include the worst frame's own per-pixel cost and pixel size alongside the ring
                # median Mpx, since a window that changed size cannot be interpreted via the row
                # median alone.
                rate = worst.get("wall_ns_per_device_pixel")
                if rate is None:
                    per_pixel = ""
                else:
                    per_pixel = (
                        f"{format_rate(rate)} ns/px over "
                        f"{format_megapixels(worst.get('device_pixels'))} Mpx "
                    )
                worst_text = (
                    f"{format_ms(worst['elapsed_ms'])}/{format_ms(worst['budget_ms'])} ms "
                    f"{per_pixel}"
                    f"{worst['stage'] or '?'} {worst['view']}/{worst['trigger']}/{worst['change']} "
                    f"at {format_clock(worst['occurred_at_ms'] / 1000.0, utc)}"
                )
            body.append(
                [
                    str(share["component"]),
                    str(share["site"]),
                    share["source"] or "-",
                    f"{share['missed']}/{share['frames']}",
                    "-" if share["missed_percent"] is None else f"{share['missed_percent']:.1f}",
                    format_ms(share["p99_ms"]),
                    format_ms(share["max_ms"]),
                    "-" if share["cpu_percent"] is None else f"{share['cpu_percent']:.0f}",
                    *raster_cells(share["raster"]),
                    share["dominant_stage"] or "-",
                    worst_text,
                ]
            )
        lines.append(table(headers, body, {3, 4, 5, 6, 7, 8, 9, 10, 11}))
        lines.append(
            "  from: runs = the finding's own partition for the selected session(s); "
            "minutes = summed minute buckets; cumulative = totals since the finding's first frame"
        )
        lines.append(
            "  scale%/Mpx/ns per device pixel: the render scales those frames were drawn at, their median "
            "device pixel count, and the median cost of one device pixel in wall and CPU nanoseconds. "
            "Compare components by ns/px: a large window at 200% covers four times the pixels of the same "
            "window at 100%, so milliseconds alone confuse a slow inner loop with a lot of screen"
        )
        lines.append(
            "  ns/px low-high: the cheapest and dearest retained frame of that finding. One window draws "
            "more than one thing, so a wide span is the same component at two prices and the median "
            "between them describes neither; read the dearest against what the window was showing"
        )
        lines.append("")
    if report.get("applications"):
        lines.append("Application frames the broker measured itself (late / measured / submitted):")
        headers = ["application", "late/measured/submitted", "pct", "work p99", "work max", "worst/target",
                   "pace", "on clock%", "answered", "slow", "unattr", "resp p99", "resp max",
                   "unmeasured: deadline/prior/clock/idle/unknown"]
        body = []
        for entry in report["applications"]:
            worst = (
                "-"
                if entry["worst_work_ms"] is None
                else f"{format_ms(entry['worst_work_ms'])}/{format_ms(entry['worst_period_ms'])} ms"
            )
            body.append(
                [
                    str(entry["application"]),
                    f"{entry['late_frames']}/{entry['measured_frames']}/{entry['frames']}",
                    "-" if entry["late_percent"] is None else f"{entry['late_percent']:.1f}",
                    format_ms(entry["work_p99_ms"]),
                    format_ms(entry["work_max_ms"]),
                    worst,
                    "-" if entry["pacing_mean_periods"] is None else f"{entry['pacing_mean_periods']:.2f}",
                    "-" if entry["pacing_on_clock_percent"] is None else f"{entry['pacing_on_clock_percent']:.0f}",
                    str(entry["inputs_answered"]),
                    str(entry["inputs_slow"]),
                    str(entry["inputs_unattributed"]),
                    format_ms(entry["response_p99_ms"]),
                    format_ms(entry["response_max_ms"]),
                    "/".join(str(entry["unmeasured"][reason]) for reason in
                             ("no_deadline", "no_prior_frame", "unavailable_clock", "idle_span"))
                    + f"/{entry['unmeasured_unexplained']}",
                ]
            )
        lines.append(table(headers, body, set(range(1, len(headers)))))
        lines.append(
            "  measured by the broker for every window with no cooperation from its application, so an "
            "application absent from the component table above still has a row. work is the main-thread CPU "
            "time between one frame and the next, in ms; a frame is late when that exceeded one refresh "
            "period of the display clocking its window. submitted minus measured are frames nothing could be "
            "charged to. Reasons count no selected deadline, no prior frame on that clock, unreadable CPU clock, "
            "and an excluded idle span; unknown means the older record did not explain them"
        )
        lines.append(
            "  work p99 and resp p99 are the worst selected minute's, because quantiles do not add up. pace "
            "is mean refresh periods between frames of a continuous update and judges nothing: a 60 Hz video "
            "on a 144 Hz display is 2.4 by design. answered/slow/unattr: clicks, keys and scrolls followed by "
            "a frame, those that took over 100 ms while the application was working, and those followed by a "
            "late frame it was not visibly working towards"
        )
        lines.append(
            "  unregistered is every client the application registry does not know, as one row. "
            "Worker-thread drawing and GPU waiting are not included in main-thread work"
        )
        lines.append("")
    operations = report.get("application_operations", {})
    if operations.get("rows"):
        lines.append("Continuous UI operations (nested spans; do not add their times):")
        operation_rows = []
        for row in operations["rows"]:
            worst = row.get("worst") or {}
            context = worst.get("context") or {}
            at = worst.get("started_unix_us")
            clock = datetime.fromtimestamp(at / 1_000_000, timezone.utc if utc else None).strftime("%Y-%m-%d %H:%M:%S.%f") if at else "-"
            cpu = row["cpu_total_us"] / row["cpu_wall_us"] * 100 if row["cpu_wall_us"] else None
            operation_rows.append([
                row["application"], row["operation"], str(row["count"]),
                f"{row['total_us'] / 1000:.3f}", f"{row['max_us'] / 1000:.3f}",
                f"{cpu:.1f}" if cpu is not None else "-",
                f"{row['cpu_count']}/{row['count']}",
                f"{worst['cpu_us'] / 1000:.3f}" if worst.get("cpu_us") is not None else "-",
                str(context.get("view", "-")), str(context.get("items", "-")),
                str(worst.get("work_units")) if worst.get("work_units") is not None else "-",
                clock, str(row.get("snapshot_sequence", "-")), str(worst.get("build_id", "-")),
            ])
        lines.append(table(
            ["application", "operation", "count", "total ms", "max ms", "cpu%", "cpu samples", "worst cpu ms", "view", "items", "units", "worst started", "snapshot", "source build"],
            operation_rows, set(range(2, 11)),
        ))
        lines.append("  ui_turn includes dispatch_wait; active_turn subtracts that poll boundary. Wait excludes Wayland prepare/read/decode and event callbacks; wayland_io measures those source hooks. CPU is this UI thread only. Worst time is operation entry, not publication; --json retains its monotonic clock, context and snapshot identity.")
        for app, names in operations.get("unobserved_operations", {}).items():
            if names:
                lines.append(f"  {app}: no observations for " + ", ".join(names))
        lines.append("")
    for note in report["notes"]:
        lines.append(f"Note: {note}")
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--since",
        default="session",
        help="'session' (default: the run in current.json), 'boot', a Unix second, or a local 'YYYY-MM-DD HH:MM:SS'",
    )
    parser.add_argument("--until", help="a Unix second or local 'YYYY-MM-DD HH:MM:SS' the selection ends at")
    parser.add_argument("--run-id", help="the broker run identity to select, as current.json and history.jsonl name it")
    parser.add_argument(
        "--performance-dir",
        type=Path,
        default=PERFORMANCE_DIRECTORY,
        help=f"the broker's performance record (default {PERFORMANCE_DIRECTORY})",
    )
    parser.add_argument(
        "--stalls-file",
        type=Path,
        default=None,
        help="Task Manager's frame-stall document (default: $XDG_STATE_HOME or ~/.local/state)",
    )
    parser.add_argument("--json", action="store_true", help="print the join as JSON instead of text")
    parser.add_argument("--utc", action="store_true", help="print times in UTC rather than local time")
    arguments = parser.parse_args(argv)

    stalls_file = arguments.stalls_file or stalls_path()
    snapshots = read_snapshots(arguments.performance_dir)
    current = read_json(arguments.performance_dir / CURRENT_FILE)
    if isinstance(current, dict):
        key = (current.get("run_id"), current.get("sequence"))
        if key not in {(snapshot.get("run_id"), snapshot.get("sequence")) for snapshot in snapshots}:
            snapshots.append(current)
            snapshots.sort(key=lambda snapshot: (snapshot.get("captured_unix_seconds", 0), snapshot.get("sequence", 0)))
    else:
        current = None
    stalls = read_json(stalls_file)
    if not isinstance(stalls, dict):
        stalls = None
    selection = resolve_selection(arguments.since, arguments.until, arguments.run_id, current, boot_unix_seconds())
    report = analyze(snapshots, current, stalls, selection, arguments.performance_dir, stalls_file)
    if arguments.json:
        sys.stdout.write(json.dumps(report, indent=2) + "\n")
    else:
        sys.stdout.write(render_text(report, arguments.utc))
    return 0


if __name__ == "__main__":
    sys.exit(main())

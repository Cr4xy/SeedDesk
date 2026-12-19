#!/usr/bin/env python3
"""Paired local CPU benchmark with pixel-result equivalence, never acceptance.

With no frame arguments, use deterministic representative scanouts. Paths may
instead name retained diagnostic PPMs; they are read only. Timing includes a
fresh PPM read/decode on every helper call. No image or geometry is cached.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import statistics
import tempfile
import time

from vm_acceptance import visual
from vm_acceptance import visual_constants as colors
import visual_analysis_reference as original
from visual_analysis_fixtures import FRAME_BACKGROUND, representative_frames
import atomic_file


def host_state():
    return {
        "utc": datetime.now(timezone.utc).isoformat(),
        "load_average": os.getloadavg(),
        "cpu_pressure": Path("/proc/pressure/cpu").read_text().splitlines(),
        "io_pressure": Path("/proc/pressure/io").read_text().splitlines(),
    }


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def measure(operation, iterations):
    cpu_start = time.process_time_ns()
    wall_start = time.perf_counter_ns()
    for _ in range(iterations):
        operation()
    wall = (time.perf_counter_ns() - wall_start) / 1e9
    cpu = (time.process_time_ns() - cpu_start) / 1e9
    return {"cpu_seconds": cpu, "wall_seconds": wall}


def run(paths, trials, iterations):
    cases = []
    for path in paths:
        width, height, _ = visual.ppm_image(path)
        full = (0, 0, width - 1, height - 1)
        band = (max(0, height - 70), max(0, height - 35))
        operations = {
            "caret_full": (
                lambda: original.solid_component_bounds(path, colors.MUTATOR_CARET_COLOR, 2, 24),
                lambda: visual.caret_bounds(path),
            ),
            "caret_band": (
                lambda: original.solid_component_bounds(path, colors.MUTATOR_CARET_COLOR, 2, 24, band),
                lambda: visual.caret_bounds(path, band),
            ),
            "arrow_full": (
                lambda: original.cursor_tip(path, full),
                lambda: visual.cursor_tip(path, full),
            ),
            # The acceptance package counts a rare accent color and a color
            # covering most of the scanout equally often; a lock curtain or a
            # menu panel is the second kind. Both are timed.
            "count_rare": (
                lambda: original.ppm_color_count(path, colors.MUTATOR_CARET_COLOR, 2),
                lambda: visual.ppm_color_count(path, colors.MUTATOR_CARET_COLOR, 2),
            ),
            "count_dense": (
                lambda: original.ppm_color_count(path, FRAME_BACKGROUND, 2),
                lambda: visual.ppm_color_count(path, FRAME_BACKGROUND, 2),
            ),
        }
        for name, (before, after) in operations.items():
            # Warm both implementations, predicate tables and these exact
            # file pages once; equivalence checking is outside timed calls.
            expected = before()
            actual = after()
            if actual != expected:
                raise AssertionError((path, name, expected, actual))
            samples = {"before": [], "after": []}
            for trial in range(trials):
                order = (("before", before), ("after", after))
                if trial % 2:
                    order = order[::-1]
                for label, operation in order:
                    samples[label].append(measure(operation, iterations))
            # Also compare after timing, detecting accidental fixture changes.
            if before() != expected or after() != expected:
                raise AssertionError((path, name, "result changed during measurement"))
            medians = {
                label: {kind: statistics.median(s[kind] for s in values) / iterations
                        for kind in ("cpu_seconds", "wall_seconds")}
                for label, values in samples.items()
            }
            cases.append({
                "frame": path.name, "frame_sha256": sha256(path),
                "geometry": [width, height], "operation": name,
                "area_or_rows": full if name == "arrow_full" else band if name == "caret_band" else None,
                "equivalent_result": expected, "samples": samples,
                "median_per_call": medians,
                "cpu_reduction_fraction": 1 - medians["after"]["cpu_seconds"] / medians["before"]["cpu_seconds"],
            })
    return cases


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("frames", type=Path, nargs="*")
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--iterations", type=int, default=1)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.trials < 2 or args.iterations < 1:
        parser.error("use at least two alternating trials and one iteration")
    source = Path(__file__).resolve().parent
    report = {
        "diagnostic_only": True,
        "baseline_reference": "visual_analysis_reference.py",
        "source_sha256": {name: sha256(source / name) for name in (
            "vm_acceptance/visual.py", "visual_analysis_reference.py",
            "visual_analysis_fixtures.py", "benchmark_visual_analysis.py")},
        "python": platform.python_version(), "implementation": platform.python_implementation(),
        "machine": platform.machine(), "kernel": platform.release(),
        "logical_cpus": os.cpu_count(), "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "observer": "process_time_ns and perf_counter_ns around each batch; no profiler, no guest",
        "cache": "each operation warmed once; color predicate tables warm; no frame cache; fresh read/decode per call; kernel pages uncontrolled; no shared caches cleared",
        "workload": "retained PPMs" if args.frames else "deterministic representative_frames v1",
        "trial_order": "before/after alternating per case", "trials": args.trials,
        "iterations_per_sample": args.iterations,
        "host_before": host_state(),
        "limits": "local process CPU only; fixture mix is not the full gate workload; wall samples are not a gate-wall comparison or confidence interval",
    }
    with tempfile.TemporaryDirectory(prefix="visual-analysis-") as directory:
        paths = args.frames or representative_frames(Path(directory))
        report["cases"] = run(paths, args.trials, args.iterations)
    report["host_after"] = host_state()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(args.output, json.dumps(report, indent=2) + "\n")
    for case in report["cases"]:
        before = case["median_per_call"]["before"]["cpu_seconds"] * 1000
        after = case["median_per_call"]["after"]["cpu_seconds"] * 1000
        print(f"{case['frame']:28} {case['operation']:12} CPU {before:9.3f} -> {after:9.3f} ms ({case['cpu_reduction_fraction']:.1%} less)")
    print(f"Diagnostic report: {args.output}")


if __name__ == "__main__":
    main()

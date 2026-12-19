#!/usr/bin/env python3
"""Tests for the join of the broker's performance record and the stall document."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
for _path in (ROOT / "scripts", Path(__file__).resolve().parent):
    if os.fspath(_path) not in sys.path:
        sys.path.insert(0, os.fspath(_path))

import frame_stalls  # noqa: E402
import repo_test_support as support  # noqa: E402

RUN = "6f1d2c3b-4a59-4e6f-8d7c-1b2a3c4d5e6f"
EARLIER_RUN = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d"
# `2026-09-04 08:00:00 UTC`, on a whole minute so the buckets line up legibly.
START = 1_788_508_800


def timing(frames: int, missed_bucket: int, max_us: int, stage: str = "raster") -> dict:
    buckets = [0] * frame_stalls.LATENCY_BUCKETS
    buckets[missed_bucket] = frames
    return {
        "frames": frames,
        "total_elapsed_ns": frames * max_us * 1_000,
        "min_elapsed_ns": max_us * 1_000,
        "max_elapsed_ns": max_us * 1_000,
        "cpu_ns": frames * (max_us - 2_000) * 1_000,
        "cpu_elapsed_ns": frames * max_us * 1_000,
        "cpu_frames": frames,
        "latency_buckets": buckets,
        "stages": [
            {"stage": stage, "frames": frames, "total_ns": frames * 3_000_000, "max_ns": 3_000_000},
            {"stage": "copy", "frames": frames, "total_ns": frames * 1_000_000, "max_ns": 1_000_000},
        ],
    }


def context(at_seconds: float, elapsed_ns: int, cpu_ns: int, width: int, height: int, scale: int) -> dict:
    return {
        "occurred_at_ms": int(at_seconds * 1000),
        "frame_number": 100,
        "process_id": 777,
        "trigger": "pointer",
        "view": "primary",
        "change": "steady",
        "elapsed_ns": elapsed_ns,
        "cpu_ns": cpu_ns,
        "budget_ns": 6_060_606,
        "refresh_millihertz": 165000,
        "logical_width": width,
        "logical_height": height,
        "scale_percent": scale,
        "stages": [{"stage": "raster", "elapsed_ns": elapsed_ns}],
    }


def snapshot(
    run_id: str,
    sequence: int,
    captured: int,
    over: int,
    generation: str,
    outputs: dict,
    cadence: dict | None = None,
    missed: int = 0,
) -> dict:
    counters = {"frames_queued": 2000, "page_flips": 1999}
    if over:
        counters["frames_over_budget"] = over
    if missed:
        counters["vblanks_missed"] = missed
    return {
        "schema": 5,
        "run_id": run_id,
        "broker_build_id": "b" * 40,
        "generation_build_id": generation,
        "sequence": sequence,
        "captured_unix_seconds": captured,
        "session_uptime_seconds": float(sequence * 60),
        "interval_seconds": 60.0,
        "interval": {
            "counters": counters,
            "phases": {
                "frame_render": {"count": 2000, "p99_ms": 7.3, "max_ms": 16.3},
                "page_flip": {"count": 1999, "p99_ms": 2.6, "max_ms": 16.4},
            },
            "outputs": outputs,
            "flip_cadence": cadence or {},
        },
        "graphics": {
            "displays": [
                {"output": "card1_dp_1", "width": 3440, "height": 1440, "refresh_mhz": 165000, "refresh_period_ms": 6.06},
                {"output": "card1_hdmi_a_1", "width": 1920, "height": 1080, "refresh_mhz": 60000, "refresh_period_ms": 16.67},
            ]
        },
        "system": {"load_average_1m": 12.5},
    }


def cadence(intervals: int, periods: int, on_clock: int, p50: int, p99: int, worst: int) -> dict:
    return {
        "intervals": intervals,
        "periods": periods,
        "skipped_periods": periods - intervals,
        "on_clock": on_clock,
        "mean_periods": periods / intervals,
        "p50_periods": p50,
        "p90_periods": p50,
        "p99_periods": p99,
        "max_periods": worst,
    }


def fixture_snapshots() -> list[dict]:
    dp1 = {"count": 5, "total_ms": 40.0, "mean_ms": 8.0, "max_ms": 12.0}
    # The third snapshot is the shape this record exists to make readable: a
    # display presenting on its own clock beside one that is not, with the
    # missed refreshes attributed to the display that had a frame waiting.
    late = {
        "card1_dp_1": cadence(900, 1800, 500, 1, 5, 12),
        "card1_hdmi_a_1": cadence(1800, 1800, 1800, 1, 1, 1),
    }
    return [
        snapshot(EARLIER_RUN, 7, START - 3600, 1, "g" * 40, {}),
        snapshot(RUN, 1, START + 43, 2, "g" * 40, {"card1_dp_1": {"count": 1, "total_ms": 1, "mean_ms": 1, "max_ms": 1}}),
        snapshot(RUN, 2, START + 103, 0, "g" * 40, {}),
        snapshot(
            RUN,
            3,
            START + 163,
            5,
            "h" * 40,
            {
                "card1_dp_1.frames_over_budget": dp1,
                "card1_dp_1.vblanks_missed": {"count": 640, "total_ms": 0.0, "mean_ms": 0.0, "max_ms": 0.0},
            },
            cadence=late,
            missed=640,
        ),
    ]


def fixture_document() -> dict:
    desktop_run = timing(3000, 40, 9_000)
    return {
        "schema": 3,
        "updated_at_ms": (START + 170) * 1000,
        "components": [],
        "findings": [
            {
                "component": "desktop",
                "site": "shell-update",
                "first_frame_at_ms": (START - 7200) * 1000,
                "last_frame_at_ms": (START + 170) * 1000,
                "first_stall_at_ms": (START - 7000) * 1000,
                "last_stall_at_ms": (START + 150) * 1000,
                "total_occurrences": 90,
                "reports": 200,
                "timing": timing(90_000, 40, 40_000),
                "contextual_occurrences": 4,
                "recent": [
                    context(START - 3600, 30_000_000, 20_000_000, 1720, 720, 200),
                    context(START + 30, 40_000_000, 30_000_000, 1720, 720, 200),
                    context(START + 150, 20_000_000, 10_000_000, 1720, 720, 200),
                    {"occurred_at_ms": (START + 100) * 1000, "elapsed_ns": 9_000_000, "cpu_ns": 8_000_000},
                ],
                "occurrences_without_context": 86,
                "worst": {
                    "occurred_at_ms": (START + 150) * 1000,
                    "frame_number": 4242,
                    "process_id": 777,
                    "trigger": "animation",
                    "view": "desktop-shell",
                    "change": "steady",
                    "elapsed_ns": 40_000_000,
                    "cpu_ns": 39_000_000,
                    "budget_ns": 6_060_606,
                    "refresh_millihertz": 165000,
                    "logical_width": 3440,
                    "logical_height": 1440,
                    "scale_percent": 100,
                    "stages": [
                        {"stage": "layout", "elapsed_ns": 5_000_000},
                        {"stage": "raster", "elapsed_ns": 30_000_000},
                    ],
                },
                "latest": None,
                "builds": [],
                "runs": [
                    {
                        "run_id": EARLIER_RUN,
                        "occurrences": 80,
                        "first_at_ms": (START - 7200) * 1000,
                        "last_at_ms": (START - 3500) * 1000,
                        "timing": timing(87_000, 40, 40_000),
                    },
                    {
                        "run_id": RUN,
                        "occurrences": 10,
                        "first_at_ms": (START + 1) * 1000,
                        "last_at_ms": (START + 170) * 1000,
                        "timing": desktop_run,
                    },
                ],
                "minutes": [
                    {"minute_start_ms": (START - 3600) * 1000, "frames": 1000, "occurrences": 1},
                    {"minute_start_ms": START * 1000, "frames": 1000, "occurrences": 2},
                    {"minute_start_ms": (START + 60) * 1000, "frames": 1000, "occurrences": 3},
                    {"minute_start_ms": (START + 120) * 1000, "frames": 1000, "occurrences": 5},
                ],
            },
            {
                "component": "mutator",
                "site": "window-frame",
                "first_frame_at_ms": (START - 7200) * 1000,
                "last_frame_at_ms": (START + 170) * 1000,
                "first_stall_at_ms": None,
                "last_stall_at_ms": None,
                "total_occurrences": 4,
                "reports": 5,
                "timing": timing(500, 60, 20_000),
                "contextual_occurrences": 0,
                "recent": [],
                "occurrences_without_context": 4,
                "worst": None,
                "latest": None,
                "builds": [],
            },
        ],
    }


class LatencyBuckets(unittest.TestCase):
    def test_performance_discovery_uses_the_launchers_path_in_both_layouts(self):
        legacy = Path("/var/lib/seeddesk/performance")
        account = Path("/home/fixture/.local/share/seeddesk/runtime/data/performance")
        self.assertEqual(frame_stalls.performance_directory({}), legacy)
        for path in (legacy, account):
            self.assertEqual(frame_stalls.performance_directory({"SEEDDESK_PERFORMANCE": os.fspath(path)}), path)
        # Caller environment does not activate an account installation here.
        self.assertEqual(frame_stalls.performance_directory({"SEEDDESK_RUNTIME_LAYOUT": "account-v1"}), legacy)

    def test_the_ported_bucket_edges_bound_every_duration_from_above(self):
        for nanoseconds in (1, 999, 1_000, 4_000, 5_000, 7_777_777, 16_666_666, 123_456_789, 3_000_000_000):
            index = frame_stalls.latency_bucket_index(nanoseconds)
            upper = frame_stalls.latency_bucket_upper_ns(index)
            self.assertGreaterEqual(upper, nanoseconds, nanoseconds)
            self.assertLessEqual(upper, nanoseconds * 1.26 + 2_000, nanoseconds)

    def test_the_quantile_is_an_upper_bound_on_the_bucket_the_rank_falls_in(self):
        distribution = timing(100, 40, 9_000)
        p99 = frame_stalls.quantile_ns(distribution, 99, 100)
        self.assertEqual(p99, min(frame_stalls.latency_bucket_upper_ns(40), 9_000_000))
        self.assertEqual(frame_stalls.quantile_ns({"frames": 0, "latency_buckets": [], "max_elapsed_ns": 5}, 99, 100), 5)

    def test_merged_timings_add_frames_and_keep_the_slowest_stage(self):
        merged = frame_stalls.merge_timings([timing(10, 40, 9_000), timing(5, 41, 12_000, stage="encode")])
        self.assertEqual(merged["frames"], 15)
        self.assertEqual(merged["max_elapsed_ns"], 12_000_000)
        self.assertEqual(merged["min_elapsed_ns"], 9_000_000)
        self.assertEqual(merged["latency_buckets"][40], 10)
        self.assertEqual(merged["latency_buckets"][41], 5)
        self.assertEqual(frame_stalls.dominant_stage(merged), "raster")
        self.assertAlmostEqual(frame_stalls.cpu_percent(merged), 100 * (10 * 7_000 + 5 * 10_000) / (10 * 9_000 + 5 * 12_000))


class RasterCost(unittest.TestCase):
    def test_device_pixels_come_from_the_logical_size_and_the_render_scale(self):
        # The 175% display: 1966x823 logical is 3440x1440 device pixels.
        self.assertEqual(frame_stalls.device_pixels(context(0, 1, 1, 1966, 823, 175)), 3440 * 1440)
        self.assertEqual(frame_stalls.device_pixels(context(0, 1, 1, 1720, 720, 200)), 3440 * 1440)
        # Nothing is guessed when a reporter sent no dimensions or a nonsense one.
        self.assertIsNone(frame_stalls.device_pixels({}))
        self.assertIsNone(frame_stalls.device_pixels(context(0, 1, 1, 1720, 720, 0)))

    def test_the_same_cost_per_pixel_reads_the_same_at_two_scales(self):
        # Four times the device pixels for four times the milliseconds is one
        # component covering more screen, not a slower one.
        small = frame_stalls.raster_cost([context(0, 8_000_000, 8_000_000, 1000, 1000, 100)])
        large = frame_stalls.raster_cost([context(0, 32_000_000, 32_000_000, 1000, 1000, 200)])
        self.assertEqual(large["device_pixels_median"], 4 * small["device_pixels_median"])
        self.assertAlmostEqual(small["wall_ns_per_device_pixel"]["median"], 8.0)
        self.assertAlmostEqual(large["wall_ns_per_device_pixel"]["median"], 8.0)
        slow = frame_stalls.raster_cost([context(0, 32_000_000, 32_000_000, 1000, 1000, 100)])
        self.assertAlmostEqual(slow["wall_ns_per_device_pixel"]["median"], 32.0)

    def test_waiting_and_computing_stay_apart_and_each_scale_keeps_its_own_group(self):
        cost = frame_stalls.raster_cost([
            context(0, 8_000_000, 1_000_000, 1000, 1000, 100),
            context(0, 32_000_000, 32_000_000, 1000, 1000, 200),
        ])
        self.assertEqual(cost["scales_percent"], [100, 200])
        self.assertEqual([group["contexts"] for group in cost["by_scale"]], [1, 1])
        self.assertAlmostEqual(cost["by_scale"][0]["wall_ns_per_device_pixel"]["median"], 8.0)
        self.assertAlmostEqual(cost["by_scale"][0]["cpu_ns_per_device_pixel"]["median"], 1.0)
        self.assertEqual(cost["by_scale"][1]["device_pixels_median"], 4_000_000)

    def test_one_window_drawing_two_different_things_is_reported_as_two_costs(self):
        # Bimodal raster cost (e.g., 7 frames at 4x cost vs 21 normal frames, as File Explorer hit
        # on a photo folder): median hides both populations, so min and max are reported beside it.
        cheap = [context(0, 8_000_000, 8_000_000, 1000, 1000, 100) for _ in range(21)]
        dear = [context(0, 32_000_000, 32_000_000, 1000, 1000, 100) for _ in range(7)]
        cost = frame_stalls.raster_cost(cheap + dear)
        wall = cost["wall_ns_per_device_pixel"]
        self.assertAlmostEqual(wall["median"], 8.0)
        self.assertAlmostEqual(wall["min"], 8.0)
        self.assertAlmostEqual(wall["max"], 32.0)
        self.assertAlmostEqual(wall["spread"], 4.0)
        self.assertTrue(frame_stalls.widely_spread(cost))

    def test_a_window_drawing_one_thing_at_one_price_is_not_called_spread(self):
        steady = frame_stalls.raster_cost([
            context(0, 8_000_000, 8_000_000, 1000, 1000, 100),
            context(0, 9_000_000, 9_000_000, 1000, 1000, 100),
            context(0, 10_000_000, 10_000_000, 1000, 1000, 100),
        ])
        self.assertAlmostEqual(steady["wall_ns_per_device_pixel"]["spread"], 10.0 / 9.0)
        self.assertFalse(frame_stalls.widely_spread(steady))
        # Nothing measured is not a narrow spread, it is no answer.
        self.assertFalse(frame_stalls.widely_spread(None))
        self.assertFalse(frame_stalls.widely_spread(frame_stalls.raster_cost(
            [{"occurred_at_ms": 0, "elapsed_ns": 1}]
        )))

    def test_a_context_without_dimensions_is_counted_rather_than_assumed(self):
        cost = frame_stalls.raster_cost([
            context(0, 8_000_000, 8_000_000, 1000, 1000, 100),
            {"occurred_at_ms": 0, "elapsed_ns": 99_000_000},
        ])
        self.assertEqual((cost["contexts"], cost["contexts_without_dimensions"]), (1, 1))
        self.assertAlmostEqual(cost["wall_ns_per_device_pixel"]["median"], 8.0)
        self.assertIsNone(frame_stalls.raster_cost([]))
        empty = frame_stalls.raster_cost([{"occurred_at_ms": 0, "elapsed_ns": 1}])
        self.assertEqual((empty["contexts"], empty["wall_ns_per_device_pixel"]), (0, None))


class MixedRanges(unittest.TestCase):
    def finding(self, first=940000, last=1200000):
        return dict(component='desktop', site='mixed',
                    runs=[dict(run_id='A', first_at_ms=first, last_at_ms=1120000,
                               timing=timing(900, 12, 9000), occurrences=9),
                          dict(run_id='B', first_at_ms=1140000, last_at_ms=last,
                               timing=timing(500, 12, 9000), occurrences=5)],
                    minutes=[dict(minute_start_ms=1080000, frames=100, occurrences=1),
                             dict(minute_start_ms=1140000, frames=200, occurrences=2)],
                    recent=[context(900, 40000000, 10000000, 100, 100, 100),
                            context(1100, 40000000, 10000000, 100, 100, 100)],
                    worst=context(900, 40000000, 10000000, 100, 100, 100))

    def report(self, finding, start=1000, end=1240):
        return frame_stalls.analyze([], None, dict(findings=[finding]),
                                    frame_stalls.Selection('range', start, end, None), Path('/performance'), Path('/stalls'))

    def test_partial_ranges_use_one_minute_source_without_adding_whole_runs(self):
        for first, last in ((940000, 1200000), (1000000, 1300000), (940000, 1300000)):
            with self.subTest(first=first, last=last):
                share = self.report(self.finding(first, last))['findings'][0]
                self.assertEqual((share['source'], share['frames'], share['missed'], share['runs']),
                                 ('minutes', 300, 3, []))
                for field in ('p99_ms', 'max_ms', 'cpu_percent', 'dominant_stage'):
                    self.assertIsNone(share[field])
                self.assertEqual((share['first_at_ms'], share['last_at_ms']), (1080000, 1200000))
                self.assertEqual(share['raster']['contexts'], 1)
                self.assertIsNone(share['worst'])
        # Inclusive midpoint bounds retain both buckets exactly once.
        share = self.report(self.finding(), 1110, 1170)['findings'][0]
        self.assertEqual(share['frames'], 300)
        # A minute shared by sessions is already merged; B's totals are never added.
        finding = self.finding()
        finding['minutes'] = [dict(minute_start_ms=1080000, frames=123, occurrences=2)]
        self.assertEqual(self.report(finding)['findings'][0]['frames'], 123)

    def test_expired_and_absent_minutes_label_the_available_coverage(self):
        finding = self.finding()
        report = self.report(finding)
        self.assertTrue(any('oldest kept minute' in note for note in report['notes']))
        for utc in (False, True):
            self.assertIn('oldest kept minute 00:18:00 UTC', frame_stalls.render_text(report, utc=utc))
        finding['minutes'] = []
        report = self.report(finding)
        self.assertEqual((report['findings'][0]['source'], report['findings'][0]['runs']), ('runs', ['B']))
        self.assertTrue(any('session A' in note and 'not counted' in note for note in report['notes']))
        self.assertIn('not counted', frame_stalls.render_text(report, utc=True))
        self.assertIn('not counted', json.dumps(report))
        # A narrow range has no midpoint, but can still show a labelled whole-run subtotal.
        finding = self.finding()
        finding['runs'][0]['last_at_ms'] = 1155000
        finding['runs'][1].update(first_at_ms=1150000, last_at_ms=1160000)
        report = self.report(finding, 1145, 1165)
        self.assertEqual(report['findings'][0]['runs'], ['B'])
        self.assertTrue(any('not counted' in note for note in report['notes']))


class Join(unittest.TestCase):
    def setUp(self):
        self.snapshots = fixture_snapshots()
        self.document = fixture_document()
        self.directory = Path("/var/lib/seeddesk/performance")
        self.stalls_file = Path("/home/person/.local/state/seeddesk-task-manager/frame-stalls-v3.json")

    def report(self, selection):
        return frame_stalls.analyze(self.snapshots, self.snapshots[-1], self.document, selection, self.directory, self.stalls_file)

    @staticmethod
    def session_selection(run_id: str = RUN, *, since: str = "session", until: str | None = None):
        return frame_stalls.resolve_selection(since, until, run_id, None, None)

    def session_report(self, run_id: str = RUN, *, since: str = "session", until: str | None = None):
        return self.report(self.session_selection(run_id, since=since, until=until))

    @staticmethod
    def finding_share(document: dict, component: str = "desktop") -> dict:
        return next(share for share in document["findings"] if share["component"] == component)

    def test_a_session_selects_its_snapshots_and_joins_the_minute_series(self):
        selection = frame_stalls.resolve_selection("session", None, None, self.snapshots[-1], None)
        self.assertEqual(selection.run_id, RUN)
        report = self.report(selection)
        rows = report["rows"]
        self.assertEqual([row["sequence"] for row in rows], [1, 2, 3])
        self.assertEqual(report["sources"]["sessions_selected"], [RUN])
        self.assertEqual([row["frames_over_budget"] for row in rows], [2, 0, 5])
        self.assertEqual(rows[0]["outputs"], {})
        self.assertEqual(rows[2]["outputs"]["card1_dp_1"]["count"], 5)
        self.assertEqual([row["generation_reload"] for row in rows], [False, False, True])
        # Minute buckets land in the snapshot whose interval holds their
        # midpoint: the bucket at START lies in the snapshot ending START+43.
        self.assertEqual(rows[0]["components"], {"desktop/shell-update": {"frames": 1000, "missed": 2}})
        self.assertEqual(rows[1]["components"], {"desktop/shell-update": {"frames": 1000, "missed": 3}})
        self.assertEqual(rows[2]["components"], {"desktop/shell-update": {"frames": 1000, "missed": 5}})
        self.assertEqual(rows[0]["frame_render_p99_ms"], 7.3)
        self.assertEqual(rows[0]["load_average_1m"], 12.5)

    def test_presentation_cadence_is_joined_per_display_beside_the_over_budget_tally(self):
        """Durations miss cadence stalls where frames meet budget yet present every few refreshes;
        the join tracks cadence per display while separating idle unfilled refreshes from refreshes
        with a frame waiting.
        """
        report = self.session_report()
        rows = report["rows"]
        self.assertEqual([row["vblanks_missed"] for row in rows], [0, 0, 640])
        late = rows[2]["outputs"]["card1_dp_1"]
        self.assertEqual(late["cadence"]["p50_periods"], 1)
        self.assertEqual(late["cadence"]["p99_periods"], 5)
        self.assertEqual(late["cadence"]["skipped_periods"], 900)
        self.assertEqual(late["vblanks_missed"], 640)
        self.assertEqual(late["count"], 5)
        # A display named only by the cadence still gets its own row entry,
        # with no over-budget count to report.
        steady = rows[2]["outputs"]["card1_hdmi_a_1"]
        self.assertNotIn("count", steady)
        self.assertEqual(steady["cadence"]["on_clock"], steady["cadence"]["intervals"])

        text = frame_stalls.render_text(report, utc=True)
        self.assertIn("cad:dp_1", text)
        self.assertIn("miss:hdmi_a_1", text)
        self.assertIn("1/5", text)

    def test_a_snapshot_without_cadence_says_so_rather_than_reading_as_smooth(self):
        for snapshot in self.snapshots:
            snapshot["interval"].pop("flip_cadence", None)
            snapshot["interval"]["counters"].pop("vblanks_missed", None)
        report = self.session_report()
        self.assertTrue(any("no presentation cadence" in note for note in report["notes"]))
        self.assertEqual([row["vblanks_missed"] for row in report["rows"]], [0, 0, 0])
        # The rest of the join is unaffected: an older broker still reports
        # everything it did measure.
        self.assertEqual(report["rows"][2]["outputs"]["card1_dp_1"]["count"], 5)

    def test_a_finding_reports_its_share_of_the_selected_session_from_its_own_partition(self):
        report = self.session_report()
        desktop = self.finding_share(report, "desktop")
        self.assertEqual(desktop["source"], "runs")
        self.assertEqual(desktop["runs"], [RUN])
        self.assertEqual((desktop["missed"], desktop["frames"]), (10, 3000))
        self.assertAlmostEqual(desktop["missed_percent"], 10 * 100 / 3000)
        self.assertEqual(desktop["max_ms"], 9.0)
        self.assertEqual(desktop["dominant_stage"], "raster")
        self.assertEqual(desktop["column"], "desktop")
        self.assertEqual(desktop["worst"]["stage"], "raster")
        self.assertEqual(desktop["worst"]["elapsed_ms"], 40.0)
        # A finding with neither partition nor series can only report its
        # cumulative totals, and says so.
        mutator = self.finding_share(report, "mutator")
        self.assertEqual(mutator["source"], "cumulative")
        self.assertEqual((mutator["missed"], mutator["frames"]), (4, 500))
        self.assertIsNone(mutator["worst"])

    def test_run_id_time_bounds_fall_back_to_the_selected_minutes(self):
        for since, until, frames, missed, contexts, worst in (
            ("session", str(START + 100), 2000, 5, 1, False),
            (str(START + 100), None, 1000, 5, 1, True),
            (str(START + 60), str(START + 120), 1000, 3, 0, False),
        ):
            with self.subTest(since=since, until=until):
                desktop = self.finding_share(self.session_report(since=since, until=until))
                self.assertEqual(desktop["source"], "minutes")
                self.assertEqual(desktop["runs"], [])
                self.assertEqual((desktop["frames"], desktop["missed"]), (frames, missed))
                self.assertAlmostEqual(desktop["missed_percent"], 100 * missed / frames)
                for field in ("p99_ms", "max_ms", "cpu_percent", "dominant_stage"):
                    self.assertIsNone(desktop[field], field)
                self.assertEqual(desktop["raster"]["contexts"], contexts)
                self.assertEqual(desktop["worst"] is not None, worst)

    def test_a_whole_run_inside_explicit_bounds_keeps_its_partition(self):
        desktop = self.finding_share(self.session_report(since=str(START + 1), until=str(START + 170)))
        self.assertEqual(desktop["source"], "runs")
        self.assertEqual((desktop["frames"], desktop["missed"]), (3000, 10))
        self.assertEqual(desktop["max_ms"], 9.0)

    def test_derived_session_bounds_do_not_clip_the_runs_partition(self):
        # The next session's recorded start is earlier than this finding's
        # final observation. Only explicit bounds constrain a run partition.
        self.snapshots.append(snapshot(EARLIER_RUN, 1, START + 200, 0, "i" * 40, {}))
        report = self.session_report()
        self.assertEqual(report["selection"]["end_unix_seconds"], START + 140)
        desktop = self.finding_share(report)
        self.assertEqual(desktop["source"], "runs")
        self.assertEqual((desktop["frames"], desktop["missed"]), (3000, 10))
        self.assertEqual(desktop["raster"]["contexts"], 1)
        self.assertIsNone(desktop["worst"])

    def test_a_components_cost_per_device_pixel_covers_the_selected_window(self):
        report = self.session_report()
        desktop = self.finding_share(report, "desktop")
        raster = desktop["raster"]
        self.assertEqual((raster["contexts"], raster["contexts_without_dimensions"]), (2, 1))
        self.assertEqual(raster["scales_percent"], [200])
        self.assertEqual(raster["device_pixels_median"], 3440 * 1440)
        self.assertAlmostEqual(raster["wall_ns_per_device_pixel"]["median"], 30_000_000 / (3440 * 1440))
        self.assertAlmostEqual(raster["cpu_ns_per_device_pixel"]["median"], 20_000_000 / (3440 * 1440))
        self.assertEqual(desktop["worst"]["device_pixels"], 3440 * 1440)
        self.assertAlmostEqual(desktop["worst"]["wall_ns_per_device_pixel"], 40_000_000 / (3440 * 1440))
        # A finding with no retained context reports no figure rather than a zero.
        mutator = self.finding_share(report, "mutator")
        self.assertIsNone(mutator["raster"])
        boot = frame_stalls.resolve_selection("boot", None, None, None, START - 7200)
        desktop = self.finding_share(self.report(boot))
        self.assertEqual(desktop["raster"]["contexts"], 3)

    def test_since_boot_spans_sessions_and_sums_their_partitions(self):
        boot = START - 7200
        selection = frame_stalls.resolve_selection("boot", None, None, None, boot)
        report = self.report(selection)
        self.assertEqual([row["run_id"] for row in report["rows"]], [EARLIER_RUN, RUN, RUN, RUN])
        self.assertEqual(report["sources"]["sessions_selected"], sorted([EARLIER_RUN, RUN]))
        desktop = self.finding_share(report)
        self.assertEqual(desktop["source"], "runs")
        self.assertEqual(sorted(desktop["runs"]), sorted([EARLIER_RUN, RUN]))
        self.assertEqual((desktop["missed"], desktop["frames"]), (90, 90_000))
        later = frame_stalls.resolve_selection("boot", None, None, None, START)
        report = self.report(later)
        self.assertEqual([row["sequence"] for row in report["rows"]], [1, 2, 3])
        desktop = self.finding_share(report)
        self.assertEqual(desktop["runs"], [RUN])

    def test_a_document_without_partitions_falls_back_to_minutes_then_totals(self):
        for finding in self.document["findings"]:
            finding.pop("runs", None)
        report = self.session_report()
        desktop = self.finding_share(report)
        self.assertEqual(desktop["source"], "minutes")
        # The earlier session's bucket stays out: the session is bounded by
        # when it ran, not only by the run identity no minute carries.
        self.assertEqual((desktop["missed"], desktop["frames"]), (10, 3000))
        self.assertEqual(report["selection"]["start_unix_seconds"], START + 43 - 60)
        self.assertIsNone(desktop["p99_ms"])
        self.assertTrue(any("no session partition" in note for note in report["notes"]))

    def test_a_finding_only_an_earlier_session_drew_has_no_share_in_this_one(self):
        """An app present only in an earlier run partition must not fall back to all-session minutes
        and lifetime totals and report a closed app as this session's slowest component.
        """
        earlier_run = {
            "run_id": EARLIER_RUN,
            "occurrences": 50,
            "first_at_ms": (START - 3700) * 1000,
            "last_at_ms": (START - 3550) * 1000,
            "timing": timing(60, 50, 30_000),
        }
        slow = context(START - 3600, 30_000_000, 28_000_000, 1920, 1016, 200)
        self.document["findings"].append(
            {
                "component": "fixture-app",
                "site": "window-frame",
                "first_frame_at_ms": (START - 3700) * 1000,
                "last_frame_at_ms": (START - 3550) * 1000,
                "total_occurrences": 50,
                "timing": timing(60, 50, 30_000),
                "recent": [slow],
                "worst": slow,
                "runs": [earlier_run],
                "minutes": [
                    {"minute_start_ms": (START - 3660) * 1000, "frames": 30, "occurrences": 25},
                    {"minute_start_ms": (START - 3600) * 1000, "frames": 30, "occurrences": 25},
                ],
            }
        )
        components = [share["component"] for share in self.session_report()["findings"]]
        self.assertNotIn("fixture-app", components)
        self.assertIn("desktop", components)
        # Without a partition the minute series alone decides, and it too
        # lies wholly in the earlier session.
        self.document["findings"][-1].pop("runs")
        components = [share["component"] for share in self.session_report()["findings"]]
        self.assertNotIn("fixture-app", components)
        self.document["findings"][-1]["runs"] = [earlier_run]
        component = self.finding_share(self.session_report(EARLIER_RUN), "fixture-app")
        self.assertEqual(component["source"], "runs")
        self.assertEqual((component["missed"], component["frames"]), (50, 60))
        self.assertEqual(component["worst"]["elapsed_ms"], 30.0)

    def test_an_absent_document_leaves_the_broker_side_readable(self):
        selection = self.session_selection()
        report = frame_stalls.analyze(self.snapshots, None, None, selection, self.directory, self.stalls_file)
        self.assertEqual(len(report["rows"]), 3)
        self.assertEqual(report["findings"], [])
        self.assertTrue(any("absent" in note for note in report["notes"]))

    def test_text_and_json_render_the_same_join(self):
        report = self.session_report()
        text = frame_stalls.render_text(report, utc=True)
        self.assertIn("SeedDesk frame stalls: session " + RUN, text)
        self.assertIn("over:dp_1", text)
        self.assertIn("reload", text)
        self.assertIn("08:00:43", text)
        self.assertIn("5/1000", text)
        self.assertIn("10/3000", text)
        self.assertIn("cumulative", text)
        self.assertIn("ns/px wall/cpu", text)
        self.assertIn("scale%", text)
        self.assertIn("200", text)
        self.assertIn("4.95", text)  # 3440 x 1440 device pixels, in megapixels
        self.assertIn("6.06/4.04", text)  # wall and CPU nanoseconds per device pixel
        # The cheapest and dearest retained frame, and the worst frame's own
        # cost per pixel beside the duration it missed its budget by.
        self.assertIn("ns/px low-high", text)
        self.assertIn("4.04-8.07", text)
        self.assertIn("40.0/6.1 ms 8.07 ns/px over 4.95 Mpx", text)
        self.assertTrue(any("per device pixel" in note for note in report["notes"]))
        json.loads(json.dumps(report))

    def test_an_application_that_reports_nothing_still_has_a_row_the_broker_measured(self):
        def measured(frames, late, work_p99, work_max, worst, slow):
            return {
                "frames": frames,
                "measured_frames": frames - 10,
                "late_frames": late,
                "work": {"count": frames - 10, "p99_ms": work_p99, "max_ms": work_max},
                "worst_work_ms": worst,
                "worst_period_ms": 6.944444,
                "pacing": cadence(frames - 1, 2 * (frames - 1), 100, 2, 3, 4),
                "input": {
                    "slow": slow,
                    "unattributed": 1,
                    "answered": {"count": 12, "p99_ms": 31.0 + slow, "max_ms": 40.0 + slow},
                },
            }

        self.snapshots[1]["interval"]["application_frames"] = {
            "appearance-control": measured(1000, 900, 14.7, 15.2, 15.2, 0),
            "unregistered": measured(500, 0, 3.1, 4.0, 4.0, 0),
        }
        self.snapshots[3]["interval"]["application_frames"] = {
            "appearance-control": measured(2000, 1500, 16.3, 41.0, 41.0, 2),
            # A minute that measured nothing reports zeros, never a tail.
            "desktop": {"frames": 3, "measured_frames": 0, "late_frames": 0,
                        "work": {"count": 0, "p99_ms": 0.0, "max_ms": 0.0},
                        "pacing": {}, "input": {"slow": 0, "unattributed": 0, "answered": {}}},
        }
        self.snapshots[0]["interval"]["application_frames"] = {
            "appearance-control": measured(7, 7, 99.0, 99.0, 99.0, 9),
        }
        report = self.session_report()
        applications = {entry["application"]: entry for entry in report["applications"]}
        self.assertEqual([entry["application"] for entry in report["applications"]],
                         ["appearance-control", "desktop", "unregistered"])
        appearance = applications["appearance-control"]
        self.assertEqual(
            (appearance["late_frames"], appearance["measured_frames"], appearance["frames"]),
            (2400, 2980, 3000),
        )
        self.assertAlmostEqual(appearance["late_percent"], 100.0 * 2400 / 2980)
        # Quantiles do not add up, so the tail is the worst selected minute's.
        self.assertEqual((appearance["work_p99_ms"], appearance["work_max_ms"]), (16.3, 41.0))
        self.assertEqual((appearance["worst_work_ms"], appearance["worst_period_ms"]), (41.0, 6.944444))
        self.assertAlmostEqual(appearance["pacing_mean_periods"], 2.0)
        self.assertEqual((appearance["inputs_answered"], appearance["inputs_slow"],
                          appearance["inputs_unattributed"]), (24, 2, 2))
        self.assertEqual(appearance["response_max_ms"], 42.0)
        self.assertIsNone(applications["desktop"]["late_percent"])
        self.assertIsNone(applications["desktop"]["work_p99_ms"])
        self.assertIsNone(applications["desktop"]["pacing_mean_periods"])
        text = frame_stalls.render_text(report, utc=True)
        self.assertIn("Application frames the broker measured itself", text)
        self.assertIn("2400/2980/3000", text)
        self.assertIn("41.0/6.9 ms", text)
        note = next(note for note in report["notes"] if "report none of their own" in note)
        self.assertIn("appearance-control", note)
        self.assertNotIn("desktop", note)
        json.loads(json.dumps(report))

    def test_unmeasured_frame_reasons_preserve_legacy_unknown_coverage(self):
        self.snapshots[1]["interval"]["application_frames"] = {
            "notepad": {"frames": 10, "measured_frames": 2, "unmeasured": {
                "no_deadline": 3, "no_prior_frame": 1, "unavailable_clock": 2, "idle_span": 2,
                "untrusted_dynamic_key": 99,
            }},
        }
        self.snapshots[3]["interval"]["application_frames"] = {
            "notepad": {"frames": 7, "measured_frames": 3},
        }
        report = self.session_report()
        row, = report["applications"]
        self.assertEqual(row["unmeasured"], {
            "no_deadline": 3, "no_prior_frame": 1, "unavailable_clock": 2, "idle_span": 2,
        })
        self.assertEqual(row["unmeasured_unexplained"], 4)
        self.assertEqual(row["measured_frames"], 5)
        self.assertIn("3/1/2/2/4", frame_stalls.render_text(report, utc=True))
        self.assertIn("older record did not explain", frame_stalls.render_text(report, utc=True))

    def test_a_broker_that_predates_its_own_frame_measurement_says_so(self):
        report = self.session_report()
        self.assertEqual(report["applications"], [])
        self.assertTrue(any("predates them" in note for note in report["notes"]))
        self.assertNotIn("measured itself", frame_stalls.render_text(report, utc=True))

    def test_a_finding_drawn_at_two_prices_is_named_rather_than_averaged_away(self):
        # A frame costing 3x the median on the same window signals a second, dearer workload, so the
        # finding is named in notes rather than averaged away behind its median.
        desktop = self.finding_share(self.document)
        desktop["recent"].append(context(START + 60, 120_000_000, 110_000_000, 1720, 720, 200))
        report = self.session_report()
        share = self.finding_share(report)
        self.assertEqual(share["raster"]["contexts"], 3)
        self.assertAlmostEqual(share["raster"]["wall_ns_per_device_pixel"]["spread"], 3.0)
        named = [note for note in report["notes"] if "widely different amounts" in note]
        self.assertEqual(len(named), 1)
        self.assertIn("desktop/shell-update x3.0", named[0])
        # A finding with no retained context cannot be spread, and is not named.
        self.assertNotIn("mutator", named[0])

    def test_a_steady_finding_leaves_the_spread_note_out_altogether(self):
        report = self.session_report()
        share = self.finding_share(report)
        # 40 ms and 20 ms over one window: a third dearer than the middle, which
        # is the ordinary spread of frames that all missed, not a second thing
        # being drawn.
        self.assertAlmostEqual(share["raster"]["wall_ns_per_device_pixel"]["spread"], 4.0 / 3.0)
        self.assertEqual([note for note in report["notes"] if "widely different amounts" in note], [])

    def test_the_command_reads_both_records_from_named_paths(self):
        scratch = support.temp_dir(self)
        directory = scratch / "performance"
        support.write_jsonl(directory / "history.jsonl", self.snapshots)
        support.write_json(directory / "current.json", self.snapshots[-1])
        stalls = support.write_json(scratch / "frame-stalls-v3.json", self.document)
        with support.capture_streams() as (captured, stderr):
            status = frame_stalls.main(
                [
                    "--performance-dir",
                    os.fspath(directory),
                    "--stalls-file",
                    os.fspath(stalls),
                    "--json",
                    "--utc",
                ]
            )
        self.assertEqual(status, 0)
        self.assertEqual(stderr.getvalue(), "")
        report = json.loads(captured.getvalue())
        self.assertEqual(report["selection"]["run_id"], RUN)
        self.assertEqual(len(report["rows"]), 3)
        self.assertEqual(report["sources"]["snapshots_retained"], 4)

    def test_private_snapshots_are_skipped_counted_and_not_sequence_gaps(self):
        snapshots = [
            snapshot(RUN, 1, START + 60, 0, "g" * 40, {}),
            {
                **snapshot(RUN, 2, START + 120, 0, "g" * 40, {}),
                "private": True,
                "interval": {},
            },
            snapshot(RUN, 3, START + 180, 1, "g" * 40, {}),
        ]
        selection = frame_stalls.resolve_selection("session", None, RUN, snapshots[-1], None)
        report = frame_stalls.analyze(snapshots, snapshots[-1], None, selection, self.directory, self.stalls_file)
        self.assertEqual([row["sequence"] for row in report["rows"]], [1, 3])
        self.assertEqual(report["sources"]["snapshots_selected"], 3)
        self.assertEqual(report["sources"]["private_intervals"], 1)
        self.assertEqual(frame_stalls.sequence_gaps(snapshots), 0)
        self.assertFalse(any("sequence gap" in note for note in report["notes"]))
        self.assertTrue(any("1 private interval(s) skipped" in note for note in report["notes"]))

    def test_retained_history_is_read_oldest_first_without_duplicates(self):
        directory = support.temp_dir(self)
        support.write_jsonl(directory / "history.previous.jsonl", self.snapshots[:2])
        support.write_file(
            directory / "history.jsonl",
            json.dumps(self.snapshots[1]) + "\nnot json\n" + json.dumps(self.snapshots[2]) + "\n",
        )
        snapshots = frame_stalls.read_snapshots(directory)
        self.assertEqual([(s["run_id"], s["sequence"]) for s in snapshots], [(EARLIER_RUN, 7), (RUN, 1), (RUN, 2)])

    def test_the_state_home_names_the_document(self):
        self.assertEqual(
            frame_stalls.stalls_path({"HOME": "/home/person"}),
            Path("/home/person/.local/state/seeddesk-task-manager/frame-stalls-v3.json"),
        )
        self.assertEqual(
            frame_stalls.stalls_path({"HOME": "/home/person", "XDG_STATE_HOME": "/state"}),
            Path("/state/seeddesk-task-manager/frame-stalls-v3.json"),
        )
        self.assertEqual(
            frame_stalls.stalls_path({"HOME": "/home/person", "XDG_STATE_HOME": "relative"}),
            Path("/home/person/.local/state/seeddesk-task-manager/frame-stalls-v3.json"),
        )


class ContinuousOperationTests(unittest.TestCase):
    def test_slow_operation_outside_draw_survives_report_with_exact_provenance(self):
        worst = {
            "build_id": "a" * 40, "started_unix_us": START * 1_000_000 + 123_456,
            "started_monotonic_us": 987_123_456, "elapsed_us": 500_000, "cpu_us": 400_000,
            "context": {"view": "conversation", "items": 512, "chats": 12, "turn": 20},
            "work_units": 32,
        }
        slow = {"count": 1, "total_us": 500_000, "max_us": 500_000,
                "cpu_count": 1, "cpu_total_us": 400_000, "cpu_wall_us": 500_000,
                "work_count": 1, "work_units": 32, "clamped": 0, "worst": worst}
        first = {"run_id": RUN, "sequence": 1, "captured_unix_seconds": START + 60,
                 "interval_seconds": 60,
                 "interval": {"application_operations": {"mutator": {
                     "transcript_apply": slow, "pointer_button": None,
                     "draw": dict(slow, total_us=3_000, max_us=3_000, cpu_total_us=2_000,
                                  cpu_wall_us=3_000, worst=dict(worst, elapsed_us=3_000, cpu_us=2_000)),
                 }}}}
        second = {"run_id": RUN, "sequence": 2, "captured_unix_seconds": START + 120,
                  "interval_seconds": 60, "interval": {"application_operations": {"mutator": {
                      "transcript_apply": dict(slow, total_us=1_000, max_us=1_000,
                                               cpu_count=0, cpu_total_us=0, cpu_wall_us=0,
                                               worst=dict(worst, started_unix_us=START * 1_000_000 + 70_000_000,
                                                          elapsed_us=1_000, cpu_us=None)),
                  }}}}
        directory = support.temp_dir(self)
        support.write_jsonl(directory / "history.jsonl", (first, second))
        snapshots = frame_stalls.read_snapshots(directory)
        selection = frame_stalls.resolve_selection("session", None, RUN, second, None)
        report = frame_stalls.analyze(snapshots, second, None, selection, directory, directory / "absent")
        operations = report["application_operations"]
        responsible = operations["rows"][0]
        self.assertEqual(responsible["operation"], "transcript_apply")
        self.assertEqual(responsible["worst"], worst)
        self.assertEqual(responsible["snapshot_sequence"], 1)
        self.assertEqual(responsible["total_us"], 501_000)
        self.assertEqual(responsible["cpu_wall_us"], 500_000)
        self.assertEqual(operations["unobserved_operations"]["mutator"], ["pointer_button"])
        text = frame_stalls.render_text(report, utc=True)
        self.assertIn("transcript_apply", text)
        self.assertIn("500.000", text)
        self.assertIn("2026-09-04 08:00:00.123456", text)
        self.assertIn("a" * 40, text)
        self.assertIn("no observations for pointer_button", text)

    def test_old_records_report_absent_ui_operation_coverage(self):
        old = {"run_id": RUN, "sequence": 1, "captured_unix_seconds": START, "interval": {}}
        selection = frame_stalls.resolve_selection("session", None, RUN, old, None)
        report = frame_stalls.analyze([old], old, None, selection, Path("/performance"), Path("/stalls"))
        self.assertEqual(report["application_operations"]["rows"], [])
        self.assertIn("no continuous Mutator UI operation coverage", frame_stalls.render_text(report, utc=True))

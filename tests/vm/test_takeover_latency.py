"""The timing/oracle machinery is tested without running an opt-in workload."""
import itertools
import json
import math
import time
from pathlib import Path
from types import SimpleNamespace
import tempfile
import sys
import unittest
from unittest.mock import patch

import fake_mcp
from host_pressure import dilated
from vm_acceptance.takeover_latency import call_measurement, distribution, marker_visible, measure_browser


class TakeoverLatencyTests(unittest.TestCase):
    def test_report_selects_numeric_fields_and_keeps_unavailable_explicit(self):
        raw = {"structured": {"outcome": "ok", "title": "PRIVATE", "text": "PRIVATE",
            "broker_timing": {"dispatch_started_ns": 10, "dispatch_finished_ns": 19,
                "png_bytes": "PRIVATE", "base64_bytes": 80, "dispatch_complete": True}},
            "synthetic_provider_timing": {"request_started_ns": 5, "result_consumed_ns": 30},
            "bridge_timing": {"request_received_ns": 6,
                "previous_window_reply": {"reply_written_ns": 2}}}
        row = call_measurement(raw)
        self.assertEqual(row["dispatch_ns"], 9)
        self.assertEqual(row["reply_to_next_request_ns"], 4)
        self.assertEqual(row["tool_ns"], 25)
        self.assertIsNone(row["capture_ns"])
        self.assertIsNone(row["png_bytes"])
        self.assertNotIn("PRIVATE", json.dumps(row))
        self.assertTrue(row["dispatch_complete"])
        self.assertEqual(distribution([1, 4, 2])["p95"], 4)
        self.assertIsNone(distribution([]))

    def test_visible_success_requires_the_changed_marker_not_dispatch(self):
        with patch("vm_acceptance.takeover_latency.decode_png_rgb", return_value=(20, 20, bytes((19, 211, 73)) * 400)):
            self.assertTrue(marker_visible(b"fixture", 1))
            self.assertFalse(marker_visible(b"fixture", 2))

    def test_a_probe_waits_for_its_servers_answer_however_real_time_runs(self):
        """Advances the client-visible clock 1 hour per reading to verify takeover requests complete
        without a 30s wall-clock dependence.
        """

        # The real clock, bound before the module's name is replaced below.
        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with patch.object(fake_mcp, "time", Clock()):
            self.test_real_child_keeps_one_mcp_connection_and_reports_consumption()

    def test_real_child_keeps_one_mcp_connection_and_reports_consumption(self):
        server = '''import json,sys
for line in sys.stdin:
 m=json.loads(line)
 if 'id' not in m: continue
 result={'structuredContent':{'outcome':'ok','ordinal':m['id']},'content':[]}
 print(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':result}),flush=True)
'''
        with fake_mcp.Client(sys.executable, ["-c", server], {}) as client:
            process = client.process
            first = client.call("window_control", {"operation": "status"})["call"]
            second = client.call("window_control", {"operation": "status"})["call"]
            self.assertEqual(first["structured"]["ordinal"], 3)
            self.assertEqual(second["structured"]["ordinal"], 4)
            a, b = first["synthetic_provider_timing"], second["synthetic_provider_timing"]
            self.assertEqual(a["result_consumed_ns"], b["previous_result_consumed_ns"])
            self.assertLessEqual(a["result_consumed_ns"], b["request_started_ns"])
        self.assertIsNotNone(process.returncode)

    def test_sequence_stops_at_unknown_outcome_without_replaying_input(self):
        server = """import json,sys
for line in sys.stdin:
 m=json.loads(line)
 if 'id' not in m: continue
 result={'structuredContent':{'ordinal':m['id']},'content':[]}
 print(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':result}),flush=True)
"""
        with fake_mcp.Client(sys.executable, ["-c", server], {}) as client:
            with self.assertRaises(ValueError):
                client.sequence([{}] * 17)
            calls = client.sequence([{"operation": "input"}, {"operation": "type_text"}])
            self.assertEqual(len(calls), 1)
            self.assertEqual(client.call()["call"]["structured"]["ordinal"], 4)

    def test_busy_retry_is_bounded_and_keeps_every_attempt_without_replaying_uncertainty(self):
        busy = {"is_error": True, "structured": {"outcome": "refused", "delivery_unknown": False},
            "text": ["Window control is busy. Wait for the current operation to finish."]}
        ok = {"is_error": False, "structured": {"outcome": "ok"}}
        responses = iter([dict(busy), dict(ok), dict(ok)])
        with patch("fake_mcp.time.sleep") as sleep:
            calls = fake_mcp.window_sequence(lambda _: next(responses),
                [{"operation": "input"}, {"operation": "snapshot"}], retry_busy=True)
        self.assertEqual(len(calls), 3)
        self.assertEqual([call["requested_operation"] for call in calls], ["input", "input", "snapshot"])
        self.assertTrue(call_measurement(calls[0])["busy_refusal"])
        sleep.assert_called_once_with(0.05)
        # A server that stays busy is asked again until the patience is
        # spent, by time rather than by a number of attempts.
        clock = [1000.0]
        with patch("fake_mcp.time.monotonic", side_effect=lambda: clock[0]), \
                patch("fake_mcp.time.sleep", side_effect=lambda seconds: clock.__setitem__(0, clock[0] + seconds)) as sleep:
            calls = fake_mcp.window_sequence(lambda _: dict(busy), [{"operation": "input"}], retry_busy=True)
        self.assertEqual(len(calls), sleep.call_count + 1)
        waited = sum(pause.args[0] for pause in sleep.call_args_list)
        self.assertGreaterEqual(waited, fake_mcp.BUSY_PATIENCE_SECONDS)
        self.assertLess(waited, fake_mcp.BUSY_PATIENCE_SECONDS + fake_mcp.BUSY_PACE_SECONDS[1] * 2)
        self.assertTrue(all(pause.args[0] <= fake_mcp.BUSY_PACE_SECONDS[1] for pause in sleep.call_args_list))
        # One that is busy for longer than a count of looks once allowed, but
        # well within the patience, is waited out.
        responses = iter([dict(busy)] * 20 + [dict(ok)])
        clock = [1000.0]
        with patch("fake_mcp.time.monotonic", side_effect=lambda: clock[0]), \
                patch("fake_mcp.time.sleep", side_effect=lambda seconds: clock.__setitem__(0, clock[0] + seconds)):
            calls = fake_mcp.window_sequence(lambda _: next(responses), [{"operation": "input"}], retry_busy=True)
        self.assertEqual(len(calls), 21)
        self.assertEqual(calls[-1]["structured"]["outcome"], "ok")
        for unknown in (None, True):
            refused = {**busy, "structured": {"outcome": "refused", "delivery_unknown": unknown}}
            with patch("fake_mcp.time.sleep") as sleep:
                calls = fake_mcp.window_sequence(lambda _: dict(refused), [{"operation": "input"}], retry_busy=True)
            self.assertEqual(len(calls), 1)
            sleep.assert_not_called()

    def test_replay_counts_calls_and_never_confuses_dispatch_with_visible_success(self):
        def replay(visible, busy_first=False):
            with tempfile.TemporaryDirectory() as temporary:
                work = Path(temporary)
                state = {"text": "", "submits": 0}
                clock = 0
                refused = False
                # The case's own clock, which its capture wait reads: each
                # capture takes a second of it, as a real one takes a while.
                seconds = [0.0]
                scripted_time = SimpleNamespace(monotonic=lambda: seconds[0], monotonic_ns=time.monotonic_ns)
                def exchange(arguments):
                    nonlocal clock, refused
                    if "sequence" in arguments:
                        return {"sequence_calls": fake_mcp.window_sequence(exchange, arguments["sequence"], retry_busy=True)}
                    kind = arguments["operation"]
                    if kind == "snapshot":
                        seconds[0] += 1.0
                    if busy_first and not refused:
                        refused = True
                        return {"is_error": True, "structured": {"outcome": "refused", "delivery_unknown": False},
                            "text": ["Window control is busy. Wait for the current operation to finish."]}
                    if kind == "type_text":
                        state["text"] = arguments["text"]
                    if kind == "input" and any(event["code"] == 28 and event["pressed"] for event in arguments["events"]):
                        state["submits"] += 1
                    clock += 100
                    broker = {"operation": kind, "request_received_ns": clock + 2, "reply_ready_ns": clock + 80}
                    if kind == "snapshot":
                        for stage in ("capture", "png", "base64"):
                            broker.update({stage + "_started_ns": clock + 3, stage + "_finished_ns": clock + 4})
                        broker.update(png_bytes=3, base64_bytes=4)
                    else:
                        broker.update(dispatch_started_ns=clock + 3, dispatch_finished_ns=clock + 4, dispatch_complete=True)
                    return {"is_error": False, "image_bytes": 4 if kind == "snapshot" else 0,
                        "synthetic_provider_timing": {"request_started_ns": clock, "result_consumed_ns": clock + 99},
                        "bridge_timing": {"request_received_ns": clock + 1, "reply_ready_ns": clock + 98},
                        "structured": {"outcome": "ok", "broker_timing": broker,
                            "portal_timing": {"started_ns": clock + 2, "finished_ns": clock + 90},
                            "gateway_timing": {"started_ns": clock + 2, "finished_ns": clock + 85}}}
                def evidence(_path, predicate, _description):
                    self.assertTrue(predicate(state))
                guest = SimpleNamespace(work=work, ssh=lambda _: SimpleNamespace(stdout="cG5n"))
                with patch("vm_acceptance.takeover_latency.marker_visible", return_value=visible), \
                        patch("vm_acceptance.takeover_latency.time", scripted_time):
                    if visible:
                        measure_browser(guest, "wayland", {"window": 1, "geometry": {}}, exchange, evidence, "fixture", "private-profile/capture.png")
                    else:
                        with self.assertRaisesRegex(AssertionError, "not captured"):
                            measure_browser(guest, "wayland", {"window": 1, "geometry": {}}, exchange, evidence, "fixture", "private-profile/capture.png")
                return json.loads((work / "takeover-performance-wayland.json").read_text()), state
        success, state = replay(True)
        self.assertEqual(state["submits"], 9)
        self.assertEqual(len(success["rows"]), 9)
        for row in success["rows"]:
            self.assertTrue(row["success"])
            self.assertEqual(row["call_count"], 5 if row["strategy"] == "serial_sequence" else 7)
        failure, state = replay(False)
        self.assertEqual(state["submits"], 1, "visual retries must not resubmit input")
        self.assertFalse(failure["rows"][0]["success"])
        # 6 pre-capture calls plus 1-second captures until the dilated 30s marker wait expires
        # (time-based wait, not an attempt count).
        self.assertEqual(failure["rows"][0]["call_count"], 6 + math.ceil(dilated(30)))
        self.assertIsNone(failure["distributions"]["separate_calls"]["task_wall_ns"])
        with patch("fake_mcp.time.sleep"):
            recovered, state = replay(True, busy_first=True)
        self.assertEqual(state["submits"], 9)
        self.assertEqual(recovered["rows"][0]["call_count"], 8)
        self.assertEqual(recovered["rows"][0]["busy_refusal_count"], 1)
        self.assertTrue(recovered["rows"][0]["success"])
        self.assertIsNotNone(recovered["rows"][0]["dispatch_to_visible_capture_ns"])

    def test_vm_workload_is_opt_in_with_only_its_fixture_prerequisites(self):
        from vm_acceptance.registry import VM_SCENARIO_GRAPHS
        graph = VM_SCENARIO_GRAPHS["mutator"]
        self.assertNotIn("takeover-latency", [case.case_id for case in graph.plan().cases])
        self.assertEqual([case.case_id for case in graph.plan("takeover-latency").cases],
            ["guest-preflight", "takeover-latency"])

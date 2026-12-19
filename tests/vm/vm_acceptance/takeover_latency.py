"""Opt-in replay over real MCP, independent input and the pinned offline browser."""
from __future__ import annotations

import base64
import json
import math
import shlex
import statistics
import time

from portal_client import decode_png_rgb
from fake_mcp import window_control_busy, window_sequence
from .margins import MarginKind, bounded_wait
from .operation import event_seconds
import atomic_file


def distribution(values):
    if not values:
        return None
    ordered = sorted(values)
    return {"count": len(values), "median": statistics.median(values),
        "p95": ordered[math.ceil(.95 * len(values)) - 1],
        "p99": ordered[math.ceil(.99 * len(values)) - 1], "min": ordered[0], "max": ordered[-1]}


def call_measurement(call):
    """Select only declared numeric timing fields, never copy a tool response."""
    structured = call.get("structured") or {}
    broker = structured.get("broker_timing") or {}
    bridge = call.get("bridge_timing") or {}
    provider = call.get("synthetic_provider_timing") or {}
    operation = broker.get("operation") or call.get("requested_operation")
    row = {"operation": operation if operation in ("status", "snapshot", "input", "type_text", "release") else "unknown"}
    def span(name, value, start, end):
        a, b = value.get(start), value.get(end)
        row[name] = b - a if type(a) is int and type(b) is int and b >= a else None
    span("tool_ns", provider, "request_started_ns", "result_consumed_ns")
    span("bridge_ns", bridge, "request_received_ns", "reply_ready_ns")
    span("synthetic_consumed_to_request_ns", provider, "previous_result_consumed_ns", "request_started_ns")
    previous = bridge.get("previous_window_reply") or {}
    span("previous_json_encode_ns", previous, "encoding_started_ns", "encoding_finished_ns")
    span("previous_reply_write_ns", previous, "encoding_finished_ns", "reply_written_ns")
    span("reply_to_next_request_ns", {"start": previous.get("reply_written_ns"),
        "end": bridge.get("request_received_ns")}, "start", "end")
    span("portal_ns", structured.get("portal_timing") or {}, "started_ns", "finished_ns")
    span("gateway_ns", structured.get("gateway_timing") or {}, "started_ns", "finished_ns")
    span("broker_ns", broker, "request_received_ns", "reply_ready_ns")
    for stage in ("dispatch", "capture", "png", "base64"):
        span(stage + "_ns", broker, stage + "_started_ns", stage + "_finished_ns")
    for field in ("png_bytes", "base64_bytes"):
        value = broker.get(field)
        row[field] = value if type(value) is int and value >= 0 else None
    for field in ("dispatch_started_ns", "capture_finished_ns"):
        value = broker.get(field)
        row[field] = value if type(value) is int and value >= 0 else None
    row["succeeded"] = not call.get("is_error") and structured.get("outcome") == "ok"
    row["busy_refusal"] = window_control_busy(call)
    row["dispatch_complete"] = broker.get("dispatch_complete") is True if broker.get("dispatch_complete") is not None else None
    return row


def measured_call(call):
    row = call_measurement(call)
    row["coverage_complete"] = all(row[field] is not None for field in (
        "tool_ns", "bridge_ns", "portal_ns", "gateway_ns", "broker_ns"))
    if row["operation"] in ("input", "type_text"):
        row["coverage_complete"] &= row["dispatch_complete"] is True and row["dispatch_ns"] is not None
    if row["operation"] == "snapshot":
        row["coverage_complete"] &= bool(call.get("image_bytes")) and all(row[field] is not None for field in (
            "capture_ns", "png_ns", "base64_ns", "png_bytes", "base64_bytes"))
    return row


def marker_visible(png, submits):
    _, _, pixels = decode_png_rgb(png)
    color = bytes((19, 211, 73) if submits % 2 else (223, 37, 181))
    # Count aligned exact pixels, independent of browser chrome, scale and placement.
    return sum(pixels[index:index + 3] == color for index in range(0, len(pixels), 3)) >= 400


def measure_browser(guest, backend, info, exchange, evidence, path, capture_path):
    rows = []
    report = {"schema": 1, "kind": "synthetic_takeover_replay", "backend": backend,
        "cycles_per_strategy": 3, "connection": "persistent_mcp_stdio",
        "provider": "synthetic_fixture", "live_model_inference_ns": None,
        "physical_input_to_photon_ns": None, "rows": rows,
        "coverage": "Tool calls include MCP/portal transport. Task wall time includes SSH fixture coordination and visual checks. Captured marker proves surface response, not physical presentation. No live provider is contacted."}
    destination = guest.work / f"takeover-performance-{backend}.json"
    def save():
        atomic_file.write_text(destination, json.dumps(report, indent=2) + "\n", encoding="utf-8")
    save()
    def operation(kind, **fields):
        return {"operation": kind, "window": info["window"], "geometry": info["geometry"], **fields}
    def chord(*codes):
        return operation("input", events=[{"kind": "key", "code": code, "pressed": True} for code in codes]
            + [{"kind": "key", "code": code, "pressed": False} for code in reversed(codes)])
    snapshot = {"operation": "snapshot", "window": info["window"]}
    submits = 0
    def one_step(step, row):
        calls = window_sequence(exchange, [step], retry_busy=True)
        row["calls"].extend(measured_call(call) for call in calls)
        if not row["calls"][-1]["succeeded"] or not row["calls"][-1]["coverage_complete"]:
            raise AssertionError("replay received a refused, uncertain or unmeasured operation")
        return calls[-1]
    try:
        for cycle in range(3):
            # Alternate order to make warmup/drift visible in the retained raw rows.
            strategies = ("separate_calls", "serial_calls", "serial_sequence")
            if cycle % 2:
                strategies = tuple(reversed(strategies))
            for strategy in strategies:
                value = f"Latency fixture {cycle}"
                actions = [chord(29, 30), operation("type_text", text=value), chord(28)]
                row = {"strategy": strategy, "cycle": cycle, "calls": [], "success": False}
                rows.append(row)
                started = time.monotonic_ns()
                try:
                    if strategy != "separate_calls":
                        steps = actions + [snapshot] if strategy == "serial_sequence" else [step for action in actions for step in (action, snapshot)]
                        calls = exchange({"sequence": steps})["sequence_calls"]
                        row["calls"].extend(measured_call(call) for call in calls)
                        if sum(item["succeeded"] for item in row["calls"]) != len(steps) or not all(
                            item["busy_refusal"] or (item["succeeded"] and item["coverage_complete"])
                            for item in row["calls"]):
                            raise AssertionError("serial replay stopped after a refused or uncertain operation")
                    else:
                        for action in actions:
                            for step in (action, snapshot):
                                one_step(step, row)
                    submits += 1
                    evidence(path, lambda state: state.get("text") == value and state.get("submits") == submits,
                        "replay dispatch did not produce the expected form callback")
                    row["callback_observed_ns"] = time.monotonic_ns() - started
                    # Captures until the marker shows or the wait expires: a
                    # number of them would measure how fast this asks, not
                    # how long the render takes.
                    with bounded_wait(MarginKind.FRAME_UPDATE,
                                      event_seconds(30, "the submitted marker in a capture")) as wait:
                        while True:
                            call = one_step(snapshot, row)
                            if call["is_error"] or not call.get("image_bytes") or not row["calls"][-1]["coverage_complete"]:
                                raise AssertionError("capture was refused or omitted its image during visual confirmation")
                            encoded = guest.ssh(f"base64 -w 0 {shlex.quote(capture_path)}").stdout
                            png = base64.b64decode(encoded, validate=True)
                            if marker_visible(png, submits):
                                row["visible_capture_observed_ns"] = time.monotonic_ns() - started
                                first_dispatch = next((item["dispatch_started_ns"] for item in row["calls"]
                                    if item["dispatch_started_ns"] is not None), None)
                                captured = row["calls"][-1]["capture_finished_ns"]
                                row["dispatch_to_visible_capture_ns"] = captured - first_dispatch if (
                                    first_dispatch is not None and captured is not None and captured >= first_dispatch) else None
                                row["success"] = True
                                wait.matched = True
                                break
                            if wait.expired:
                                break
                    if not row["success"]:
                        raise AssertionError("form callback arrived but its changed marker was not captured")
                finally:
                    row["task_wall_ns"] = time.monotonic_ns() - started
                    row["call_count"] = len(row["calls"])
                    row["busy_refusal_count"] = sum(call["busy_refusal"] for call in row["calls"])
                    save()
    finally:
        report["distributions"] = {}
        for strategy in ("separate_calls", "serial_calls", "serial_sequence"):
            successful = [row for row in rows if row["strategy"] == strategy and row["success"]]
            metrics = {field: distribution([row[field] for row in successful]) for field in
                ("task_wall_ns", "visible_capture_observed_ns", "callback_observed_ns", "call_count", "busy_refusal_count")}
            metrics["dispatch_to_visible_capture_ns"] = distribution([row["dispatch_to_visible_capture_ns"] for row in successful if row["dispatch_to_visible_capture_ns"] is not None])
            for field in ("tool_ns", "bridge_ns", "portal_ns", "gateway_ns", "broker_ns", "dispatch_ns", "capture_ns", "png_ns", "base64_ns", "png_bytes", "base64_bytes", "synthetic_consumed_to_request_ns", "previous_json_encode_ns", "previous_reply_write_ns", "reply_to_next_request_ns"):
                previous_boundary = field.startswith("previous_") or field in (
                    "reply_to_next_request_ns", "synthetic_consumed_to_request_ns")
                metrics[field] = distribution([call[field] for row in successful
                    for index, call in enumerate(row["calls"])
                    if call[field] is not None and (index > 0 or not previous_boundary)])
            report["distributions"][strategy] = metrics
        save()

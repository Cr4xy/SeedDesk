"""Retain complete collection endpoints around one identified terminal outcome.

Copied into the disposable guest and executed standalone. The retained-sample
bound limits evidence, never the time an owner may take to submit its input.
"""
from __future__ import annotations

import argparse
from collections import deque
import json
from pathlib import Path
import re
import signal
import subprocess
import sys
import time


def _positive(value):
    return type(value) is int and value > 0


def _birth(value):
    return (type(value) is dict and set(value) == {"pid", "start_ticks"}
            and _positive(value["pid"]) and type(value["start_ticks"]) is int
            and value["start_ticks"] >= 0)


def validate_target(target):
    if (type(target) is not dict or set(target) != {
            "allocation", "session_id", "window", "launch_serial", "application_id",
            "process", "client_process"}
            or type(target["allocation"]) is not str
            or re.fullmatch(r"[0-9a-f]{32}", target["allocation"]) is None
            or type(target["session_id"]) is not str or not target["session_id"]
            or target["application_id"] != "seedterm"
            or not _positive(target["window"]) or not _positive(target["launch_serial"])
            or not _birth(target["process"]) or not _birth(target["client_process"])):
        raise ValueError("the interaction target lacks its exact allocation and terminal births")
    return target


def sample_sequence(record, target):
    """Validate a complete sample; a different retained performance run is pending."""
    if type(record) is not dict:
        raise ValueError("the interaction sampler returned no object")
    if "performance_error" in record or "canonical_error" in record:
        raise ValueError("the interaction sampler could not read a source")
    started = record.get("collection_started_monotonic_ns")
    completed = record.get("collection_completed_monotonic_ns")
    if not _positive(started) or not _positive(completed) or started > completed:
        raise ValueError("the interaction sampler has invalid collection endpoints")
    performance, canonical = record.get("performance"), record.get("canonical")
    if type(performance) is not dict or type(canonical) is not dict:
        raise ValueError("the interaction sampler omitted a source")
    if type(canonical.get("schema")) is not int or canonical["schema"] != 1:
        raise ValueError("the interaction canonical observation has an unsupported schema")
    if canonical.get("session_id") != target["session_id"]:
        raise ValueError("the interaction broker session changed")
    for field in ("windows", "launches"):
        rows = canonical.get(field)
        if (canonical.get(field + "_complete") is not True or type(rows) is not list
                or type(canonical.get(field + "_total")) is not int
                or canonical[field + "_total"] != len(rows)
                or any(type(row) is not dict for row in rows)):
            raise ValueError("the interaction canonical observation is incomplete")
    windows = [row for row in canonical["windows"] if row.get("id") == target["window"]]
    launches = [row for row in canonical["launches"] if row.get("serial") == target["launch_serial"]]
    if (len(windows) != 1 or len(launches) != 1
            or not _positive(windows[0].get("id"))
            or not _positive(windows[0].get("launch_serial"))
            or not _positive(launches[0].get("serial"))
            or not _birth(windows[0].get("client_process"))
            or not _birth(launches[0].get("process"))
            or windows[0].get("application_id") != target["application_id"]
            or windows[0].get("launch_serial") != target["launch_serial"]
            or windows[0].get("client_process") != target["client_process"]
            or windows[0].get("mapped") is not True
            or launches[0].get("application_id") != target["application_id"]
            or launches[0].get("process") != target["process"]):
        raise ValueError("the interaction sample lost its exact terminal incarnation")
    sequence = performance.get("sequence")
    if (type(sequence) is not int or sequence < 0
            or type(performance.get("run_id")) is not str or not performance["run_id"]):
        raise ValueError("the interaction performance sequence is malformed")
    # A newly started broker may still have the previous run's current.json.
    # That complete but unrelated read cannot arm input or become a baseline.
    return sequence if performance.get("run_id") == target["session_id"] else None


def outcome_time(outcome, target):
    if outcome is None:
        return None
    if (type(outcome) is not dict or set(outcome) != {"allocation", "monotonic_ns"}
            or outcome["allocation"] != target["allocation"]
            or not _positive(outcome["monotonic_ns"])):
        raise ValueError("the interaction outcome belongs to another allocation or is malformed")
    return outcome["monotonic_ns"]


def covers_input(records, outcome, target):
    """Whole reads bracket input; retrieval and the old mid-read anchor do not."""
    try:
        validate_target(target)
        timestamp = outcome_time(outcome, target)
        if timestamp is None or len(records) < 2:
            return False
        sequences = [sample_sequence(record, target) for record in records]
        return (all(sequence is not None for sequence in sequences)
                and sequences[-1] > sequences[0]
                and all(before <= after for before, after in zip(sequences, sequences[1:]))
                and all(before["collection_completed_monotonic_ns"]
                        <= after["collection_started_monotonic_ns"]
                        for before, after in zip(records, records[1:]))
                and records[0]["collection_completed_monotonic_ns"] < timestamp
                < records[-1]["collection_started_monotonic_ns"])
    except (ValueError, TypeError, KeyError):
        return False


def observe(sample, outcome, publish, arm, *, target, seconds,
            clock=time.monotonic, sleep=time.sleep):
    validate_target(target)
    end = clock() + seconds
    first = None
    recent = deque(maxlen=15)
    previous = None
    while True:
        remaining = end - clock()
        if remaining <= 0:
            raise TimeoutError("the interaction deadline ended before input was bracketed")
        record = sample(remaining)
        sequence = sample_sequence(record, target)
        if first is not None and (sequence is None or sequence < previous[0]
                or record["collection_started_monotonic_ns"] < previous[1]):
            raise ValueError("the interaction collector received stale or reordered evidence")
        value = outcome()
        timestamp = outcome_time(value, target)
        if first is None:
            if timestamp is not None:
                raise ValueError("the interaction outcome preceded its completed baseline")
            if sequence is not None:
                first = record
        elif sequence is not None:
            recent.append(record)
        records = [first, *recent] if first is not None else [record]
        result = {"schema": 1, "target": target, "records": records,
                  "outcome": value, "status": "collecting"}
        publish(result)
        if clock() >= end:
            raise TimeoutError("the interaction sample outlived its deadline")
        if first is not None and previous is None:
            arm()
        if first is not None:
            previous = (sequence, record["collection_completed_monotonic_ns"])
        if covers_input(records, value, target):
            return {**result, "status": "passed"}
        sleep(min(.5, end - clock()))  # collection cadence, never a release


def read_json(path, limit):
    with path.open("rb") as source:
        value = source.read(limit + 1)
    if len(value) > limit:
        raise ValueError("the interaction record exceeds its bound")
    return json.loads(value)


def main(*, boundary=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("outcome", type=Path)
    parser.add_argument("seconds", type=float)
    parser.add_argument("performance_directory")
    args = parser.parse_args()
    def cancelled(_signal, _frame):
        # subprocess's selector retries InterruptedError as EINTR. A distinct
        # exception must reach its kill-and-wait path for the owned sampler.
        raise RuntimeError("the interaction collector was cancelled")
    signal.signal(signal.SIGTERM, cancelled)
    target = validate_target(read_json(args.directory / "target.json", 4096))
    # Restarting an old allocation must not accept its armed/completed files.
    with (args.directory / "claimed").open("x") as claim:
        claim.write(target["allocation"])
    latest = {"schema": 1, "target": target, "records": [], "outcome": None,
              "status": "collecting"}

    def write(name, value):
        pending = args.directory / (name + ".new")
        pending.write_text(json.dumps(value))  # atomic-write: exempt staged sibling; replace() publishes it whole
        pending.replace(args.directory / name)

    def publish(value):
        nonlocal latest
        latest = value
        write("latest.json", value)

    def sample(remaining):
        result = subprocess.run(
            [sys.executable, str(args.directory / "sample.py"), args.performance_directory],
            capture_output=True, text=True, timeout=remaining, check=True,
        )
        if len(result.stdout) > 1024 * 1024:
            raise ValueError("the interaction sampler exceeds its bound")
        return json.loads(result.stdout)

    def outcome():
        try:
            return read_json(args.outcome, 4096)
        except FileNotFoundError:
            return None

    def arm():
        write("armed", {"target": target})
        if boundary is not None:
            boundary({"phase": "armed", "target": target})

    try:
        result = observe(sample, outcome, publish, arm,
                         target=target, seconds=args.seconds)
    except Exception as error:
        result = {**latest, "status": "failed", "error": str(error)[:512]}
    write("records.json", result)
    if boundary is not None:
        boundary({"phase": "completed", "target": target, "status": result["status"]})
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())

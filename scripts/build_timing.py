#!/usr/bin/env python3
"""Fixed, content-free build-script timing intervals; never consulted by acceptance, selects no
jobs, confers no capability, and keeps at most the 3 latest leaves joined by matching identity.
"""
import json
import os
from pathlib import Path
import re
import sys
import time
# scripts/atomic_file.py, also under `python3 -I`, which leaves this directory off the path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import atomic_file  # noqa: E402

STAGES = ("source_before", "gate", "source_after")
MAX_BYTES = 4096


def mark(root: Path, attempt: str, stage: str, event: str) -> None:
    if not re.fullmatch(r"[0-9a-f]{32}", attempt) or stage not in STAGES:
        return
    if event not in ("start", "succeeded", "failed", "cancelled"):
        return
    stamp = time.monotonic_ns()
    directory = root / ".artifacts/build-timings"
    path = directory / "latest-script.json"
    record = {"schema": 1, "attempt": attempt, "diagnostic_only": True,
              "clock": "host CLOCK_MONOTONIC nanoseconds",
              "intervals_are_inclusive_and_non_additive": True,
              "stages": {key: {"start_ns": None, "end_ns": None,
                               "outcome": "skipped"} for key in STAGES}}
    try:
        with path.open("rb") as source:
            encoded = source.read(MAX_BYTES + 1)
        if len(encoded) <= MAX_BYTES:
            previous = json.loads(encoded)
            # Never copy extra fields/content from an existing diagnostic file.
            if (isinstance(previous, dict) and previous.get("schema") == 1
                    and previous.get("attempt") == attempt):
                for key in STAGES:
                    interval = previous["stages"][key]
                    if (interval["outcome"] in ("running", "skipped", "succeeded", "failed", "cancelled")
                            and all(interval[name] is None or type(interval[name]) is int
                                    and 0 <= interval[name] <= stamp
                                    for name in ("start_ns", "end_ns"))):
                        record["stages"][key] = {name: interval[name] for name in ("start_ns", "end_ns", "outcome")}
    except (OSError, ValueError, KeyError, TypeError):
        pass
    interval = record["stages"][stage]
    if event == "start":
        if interval["start_ns"] is not None:
            return
        interval.update(start_ns=stamp, outcome="running")
    elif interval["start_ns"] is not None and interval["end_ns"] is None:
        interval.update(end_ns=stamp, outcome=event)
    else:
        return
    directory.mkdir(parents=True, exist_ok=True)
    temporary = directory / "latest-script.tmp"
    atomic_file.write_text(temporary, json.dumps(record, sort_keys=True) + "\n")
    temporary.replace(path)


def summarize(client: dict | None, broker: dict, script: dict | None) -> dict:
    """Partition only the observed client interval; never sum nested stages."""
    supplied = broker["identity"]
    if (not re.fullmatch(r"[0-9a-f]{32}", supplied["attempt"])
            or not re.fullmatch(r"[0-9a-f]{40}", supplied["revision"])
            or supplied["operation"] not in ("acceptance", "flake_gate", "profile_light", "profile_heavy", "vm_lab", "focused_vm_vkms", "focused_vm_full", "focused_vm_desktop", "focused_vm_mutator",
                                             "focused_command")
            or type(supplied["admitted_ns"]) is not int
            or broker["outcome"] not in ("succeeded", "failed", "cancelled")):
        raise ValueError("invalid timing identity")
    identity = {key: supplied[key] for key in ("attempt", "revision", "operation", "admitted_ns")}
    result = {"schema": 1, "identity": identity, "diagnostic_only": True,
              "broker_outcome": broker["outcome"],
              "broker_stages_are_inclusive_and_non_additive": True,
              "client_total_seconds": None, "client_wait_partition_seconds": None,
              "script_evidence": "unavailable"}
    if client is None or client.get("identity") != identity:
        result["client_evidence"] = "unavailable_for_this_attempt"
        return result
    start, end, admission = client["start_ns"], client["end_ns"], identity["admitted_ns"]
    if not 0 < start <= admission <= end:
        raise ValueError("inconsistent client interval")
    result["client_evidence"] = "observed"
    result["client_total_seconds"] = (end - start) / 1e9
    if script is None or script.get("attempt") != identity["attempt"]:
        return result
    gate = script["stages"]["gate"]
    left, right = gate["start_ns"], gate["end_ns"]
    if left is None or right is None:
        result["script_evidence"] = "incomplete"
        return result
    if not admission <= left <= right <= end:
        raise ValueError("gate interval is outside the observed client wait")
    result["script_evidence"] = "observed"
    result["client_wait_partition_seconds"] = {
        "queue_connect_and_client_setup": (admission - start) / 1e9,
        "nested_test_all_invocation": (right - left) / 1e9,
        "active_outside_test_all": ((left - admission) + (end - right)) / 1e9,
    }
    return result


def report(root: Path) -> dict:
    def read(role: str) -> dict | None:
        try:
            with (root / f".artifacts/build-timings/latest-{role}.json").open("rb") as source:
                encoded = source.read(16385)
            if len(encoded) > 16384:
                return None
            decoded = json.loads(encoded)
            return decoded if isinstance(decoded, dict) else None
        except (OSError, ValueError):
            return None
    broker = read("broker")
    if broker is None:
        return {"diagnostic_only": True, "evidence": "unavailable"}
    return summarize(read("client"), broker, read("script"))


def main() -> None:
    if sys.argv[1:] == ["report"]:
        try:
            print(json.dumps(report(Path(__file__).resolve().parent.parent), indent=2))
        except (KeyError, TypeError, ValueError):
            print(json.dumps({"diagnostic_only": True, "evidence": "inconsistent"}))
        return
    if len(sys.argv) != 3:
        return
    attempt = os.environ.get("SEEDDESK_BUILD_TIMING_ATTEMPT", "")
    if not attempt:
        return
    try:
        mark(Path(__file__).resolve().parent.parent, attempt, *sys.argv[1:])
    except (OSError, ValueError, TypeError):
        pass  # Observation failure never changes a gate result.


if __name__ == "__main__":
    main()

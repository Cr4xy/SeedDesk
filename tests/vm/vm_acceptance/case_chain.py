"""Diagnostic case chains: exact closures in fresh guests after failures. The segment executor owns
guest lifecycle and failure evidence and must finish teardown before returning, returning no
guest/fixture values and touching no proofs here.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field
import json
import os
import diagnostic_app_failures
import time
import host_storage
from pathlib import Path

import atomic_file
import job_trace
from bounded_scheduler import HOST_UNAVAILABLE_STATUS

from .core import HostUnavailable
from .scenario_graph import VmExecutionPlan, VmScenarioGraph


@dataclass
class VmCaseSegment:
    index: int
    plan: VmExecutionPlan
    publish: Callable[..., None]
    outcomes: dict[str, str] = field(default_factory=dict)
    artifacts: str | None = None
    error: str | None = None

    started: dict[str, float] = field(default_factory=dict)

    def start(self, case: str) -> None:
        self.started[case] = time.monotonic()

    def observe(self, case: str, outcome: str, reason: str | None) -> None:
        if case not in self.plan.case_ids or case in self.outcomes:
            raise ValueError("a segment outcome must name one declared case once")
        if outcome not in ("passed", "failed", "skipped", "interrupted", "host-unavailable"):
            raise ValueError("unknown VM case outcome")
        self.outcomes[case] = outcome
        self.publish(case, outcome, reason, seconds=round(max(0, time.monotonic() - self.started[case]), 3)
                     if case in self.started else 0.0)


class VmCaseChain:
    """Keep every execution outcome, including prerequisites replayed later."""

    def __init__(self, graph: VmScenarioGraph, plan: VmExecutionPlan, record: Path):
        selection = plan.selected_cases or ((plan.selected_case,) if plan.selected_case else None)
        if plan != graph.plan(selection):
            raise ValueError("a case chain requires the exact declared plan closure")
        self.graph, self.plan, self.record = graph, plan, record
        self.outcomes: list[dict] = []
        self.cases: dict[str, dict] = {}
        self.segments: list[dict] = []
        self.outcome = "running"
        self.exit_status: int | None = None
        self.reason: str | None = None

    def write(self) -> None:
        atomic_file.write_text(self.record, json.dumps({
            "schema": 1, "kind": "vm-case-chain", "mode": self.plan.mode,
            "planned_cases": self.plan.case_ids, "selected_cases": self.plan.selected_cases,
            "outcome": self.outcome, "exit_status": self.exit_status, "reason": self.reason,
            "segments": self.segments, "outcomes": self.outcomes,
            "cases": [self.cases.get(case, {"case": case, "outcome": "pending"})
                      for case in self.plan.case_ids],
        }, indent=2) + "\n", encoding="utf-8")

    def observe(self, segment: int, case: str, outcome: str, reason: str | None,
                *, blocked_by: tuple[str, ...] = (), seconds: float = 0.0, failed_builds: tuple[str, ...] = ()) -> None:
        event = {"segment": segment, "case": case, "outcome": outcome,
                 "seconds": seconds, "blocked_by": list(blocked_by), "reason": reason[:16384] if reason else None,
                 "replay": case in self.cases and self.cases[case]["segment"] < segment}
        if failed_builds:
            event["failed_builds"] = list(failed_builds)
        self.outcomes.append(event)
        self.cases[case] = event
        job_trace.emit("vm_case_outcome", schema=1, mode=self.plan.mode, **event)
        self.write()

    def run(self, run_segment: Callable[[VmCaseSegment], int], *,
            host_unavailable: Callable[[], str | None]) -> int:
        """A failure drops itself and dependents, never prerequisites: each new segment replans
        unrun independent cases via `graph.plan` so passed prerequisites replay in the fresh guest
        with a fresh fixture pool, preserving exact declared closures.
        """
        pending = list(self.plan.case_ids)
        failed: set[str] = set()
        by_id = {case.case_id: case for case in self.graph.cases}
        segment_plan = self.plan
        status = 0
        self.write()
        try:
            unavailable = diagnostic_app_failures.decode(os.environ.get(diagnostic_app_failures.ENVIRONMENT))
            for case in tuple(pending):
                applications = self.graph.plan(case).applications
                missing = tuple(sorted(unavailable if applications is None else set(applications) & unavailable.keys()))
                if missing:
                    builds = tuple(sorted({unavailable[app] for app in missing}))
                    reason = "application build unavailable: " + ", ".join(f"{app} ({unavailable[app]} failed)" for app in missing)
                    self.observe(0, case, "dependency-skipped", reason, blocked_by=builds, failed_builds=builds)
                    print(f"SKIPPED: {self.plan.mode}:{case}: {reason}.", flush=True)
                    pending.remove(case)
            if unavailable and pending:
                segment_plan = self.graph.plan(tuple(pending))
            while pending:
                index = len(self.segments) + 1
                segment = VmCaseSegment(index, segment_plan,
                    lambda case, outcome, reason, **fields: self.observe(index, case, outcome, reason, **fields))
                entry = {"segment": index, "planned_cases": segment_plan.case_ids,
                         "selected_cases": segment_plan.selected_cases,
                         "exit_status": None, "artifacts": None, "error": None}
                self.segments.append(entry)
                self.write()
                try:
                    segment_status = run_segment(segment)
                except BaseException as error:
                    if not isinstance(error, HostUnavailable) and not host_storage.storage_error(error):
                        raise
                    segment.error = str(error)
                    segment_status = HOST_UNAVAILABLE_STATUS
                finally:
                    entry.update(artifacts=segment.artifacts, error=segment.error)
                    self.write()
                entry["exit_status"] = segment_status
                failed.update(case for case, outcome in segment.outcomes.items() if outcome == "failed")
                unrun = tuple(case for case in pending if segment.outcomes.get(case)
                              not in ("passed", "failed", "interrupted", "host-unavailable"))
                pending = [case for case in pending if case not in segment.outcomes]
                for case in unrun:
                    blockers = tuple(identity for identity in self.plan.case_ids
                                     if identity in failed and identity in
                                     self.graph._dependency_ids(case, by_id))
                    if blockers:
                        reason = "prerequisite case failed"
                        if segment.outcomes.get(case) == "skipped":
                            reason = (self.cases[case]["reason"] or "case already skipped") + "; " + reason
                        self.observe(index, case, "dependency-skipped", reason, blocked_by=blockers)
                        if case in pending:
                            pending.remove(case)
                if segment_status:
                    status = segment_status if segment_status == HOST_UNAVAILABLE_STATUS else (status or segment_status)
                elif any(value in ("failed", "interrupted") for value in segment.outcomes.values()):
                    raise RuntimeError("a segment reported success after a failed or interrupted case")
                elif pending:
                    raise RuntimeError("a segment reported success without completing its declared cases")

                # Guest startup, integrity, fixture-pool, or teardown failures have no failed case
                # to prune and cannot be bypassed as if an independent case ran; host-unavailability
                # also aborts remaining segments while staying distinct from test verdicts.
                reason = None
                if segment_status == HOST_UNAVAILABLE_STATUS:
                    reason = segment.error or "the host cannot run another VM guest"
                elif segment_status and not any(value == "failed" for value in segment.outcomes.values()):
                    reason = segment.error or "the VM segment failed outside a case"
                elif segment_status and pending:
                    reason = host_unavailable()
                    if reason:
                        status = HOST_UNAVAILABLE_STATUS
                if reason:
                    self.reason = reason
                    for case in pending:
                        self.observe(index, case, "host-unavailable" if status == HOST_UNAVAILABLE_STATUS else "not-run", reason)
                    pending.clear()
                if pending:
                    segment_plan = self.graph.plan(tuple(pending))
            application_skips = any(event.get("failed_builds") for event in self.outcomes)
            self.outcome = ("host-unavailable" if status == HOST_UNAVAILABLE_STATUS else "failed" if status or failed
                            else "partial" if application_skips else "passed")
            # A job that ran no case must fail even in a diagnostic. The suite
            # groups this derivative failure under the failed app build.
            self.exit_status = status or (1 if failed or not self.segments else 0)
            return self.exit_status
        except BaseException as error:
            self.outcome = "failed" if isinstance(error, Exception) else "cancelled"
            self.reason = str(error)[:16384]
            for case in pending:
                if case not in self.cases:
                    self.observe(len(self.segments), case, "not-run", self.reason or "case chain interrupted")
            raise
        finally:
            self.write()

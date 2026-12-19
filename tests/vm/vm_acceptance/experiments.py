"""Registers reviewed portable experiments in the scenario graph using the caller-supplied granted
VM portal. Owns no guest, grant, build, input implementation, or acceptance result.
"""
from __future__ import annotations

from collections.abc import Callable
import copy
import json

from .causal_trace import ActionKind, ActionOutcome, action_boundary
from .scenario_graph import VmArtifact, VmCase, VmCleanup, VmSideEffect, valid_vm_case_id


def experiment_case(document: dict, driver: Callable[[object, dict], dict], *,
                    depends_on: tuple[str, ...] = ()) -> VmCase:
    """Freezes a reviewed document as one case; driver(guest, document) must arrange a fresh guest
    via the existing lifecycle, call run_experiment with the current explicit runtime revision, and
    return structured data. Ordinary scenario execution owns case spans and teardown.
    """
    if len(json.dumps(document).encode()) > 65536:
        raise ValueError("experiment exceeds the portable document limit")
    if document.get("schema") != 1 or not valid_vm_case_id(document.get("name")):
        raise ValueError("unsupported experiment schema or scenario identity")
    frozen = copy.deepcopy(document)
    # Match schema-1 serde defaults when a reviewed author omits optional fields.
    # export_experiment already returns this form.
    capture = frozen.setdefault("capture", {})
    capture.setdefault("frames", False)
    capture.setdefault("output", 0)
    for section in ("setup", "actions", "outcomes"):
        for step in frozen.get(section, []):
            step.setdefault("checks", [])
    if len(json.dumps(frozen).encode()) > 65536:
        raise ValueError("canonical experiment exceeds the portable document limit")

    def replay(guest):
        with action_boundary(ActionKind.STATE_OBSERVATION) as action:
            report = driver(guest, copy.deepcopy(frozen))
            result = report.get("experiment", {})
            if (report.get("diagnostic_only") is not True
                    or result.get("document") != frozen
                    or result.get("passed") is not True
                    or result.get("fresh_overlay") is not True
                    or len(result.get("steps", [])) != sum(
                        len(frozen.get(section, []))
                        for section in ("setup", "actions", "outcomes"))):
                raise AssertionError("experiment replay did not prove its declared outcome")
            action.outcome = ActionOutcome.MATCHED

    return VmCase(
        case_id=frozen["name"], function=replay, depends_on=depends_on,
        side_effects=(VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                      VmSideEffect.GUEST_FILES, VmSideEffect.MEDIA, VmSideEffect.PORTALS),
        artifacts=(VmArtifact.OBSERVER_STATE, VmArtifact.PERFORMANCE, VmArtifact.FRAMES),
        cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
    )

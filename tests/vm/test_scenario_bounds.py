#!/usr/bin/env python3
"""
Migrated VM cases never use raw sleep; settle windows use context.deadline(..., dilate=False) plus
observation.
Deadline.after, .cap, context.deadline, guest transport, journal, and guest-path waits dilate
budgets by default, so pre-dilated inputs double-stretch.
"""

from __future__ import annotations

import ast
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
ACCEPTANCE = ROOT / "tests/vm/vm_acceptance"

# The shared machinery every migrated body is written against. It is held to
# the same rule, so a raw wait cannot hide one call below the case.
SCENARIO_INFRASTRUCTURE = (
    "operation_executor",
    "ui_outcomes",
    "scenario_runtime",
    "scenario_resources",
    "scenario_transport",
    "explorer_location",
)
# Shared helpers outside CASE_MODULE_SUFFIXES still contain unmigrated sleeps, so they are checked
# only for pre-dilated wait_for_guest_path budgets.
# Double-stretching a budget makes a real miss wait 10x longer.
SHARED_CASE_HELPERS = ("mutator_chat",)
# Checked for pre-dilated wait_for_journal budgets (which double-stretch): wait_for_journal dilates
# and caps by operation.
# A flat 30s wait is too tight inside a 360s (10x-dilated) mutator-continuity deadline where a
# resumed Codex chat can answer past 30s.
SHARED_JOURNAL_HELPERS = ("mutator_process",)
CASE_MODULE_SUFFIXES = ("_fixtures", "_fixture_backend", "_experiments", "_experiment_types", "_sources", "_setup")
# The cases migrated so far. The set may only grow.
FIRST_MIGRATED = frozenset({
    "file-recovery", "removable-media", "appearance", "application-shortcuts",
    "display-confirmation", "time-region", "printing",
    "sshfs", "clipboard-conversion", "system-status", "autostart",
    "power", "fullscreen-focus", "x11-stacking", "pam-unlock", "keyboard-leds",
    "focus-retention", "media-hardware", "rendering", "protocols", "terminal",
    "display-configuration", "reload-vt", "restart-notice", "selection-drag",
    "sshfs", "mutator-continuity",
    "sshfs", "mutator-conversations",
    "sshfs", "mutator-shell",
    "sshfs", "idle-lock", "shutdown", "fault-lifecycle",
    "sshfs", "window-control", "takeover-latency",
    "sshfs", "guest-preflight",
    "sshfs", "shell-input", "services", "reload", "cleanup",
    "sshfs", "shell-input", "session-ready", "console-refusal",
    "sshfs", "interactive-exchange", "conversation", "transcript-stress", "lifecycle",
    "mouse-control",
})
# Migrated cases moved from the VM layer to faster time-free tests, mapped to their replacement
# test.
# Retiring is the only removal from FIRST_MIGRATED: once gone from the registry, never restored in
# the old shape.
RETIRED = {
    "clipboard-conversion": "src/compositor/headless/clipboard_conversion.rs",
    "conversation": "crates/seeddesk-mutator/src/frontend/tests/hosted.rs",
    "display-confirmation": "src/compositor/headless/display_confirmation.rs",
    "restart-notice": "crates/seeddesk-mutator/src/frontend/tests/hosted_sessions.rs",
    "mutator-continuity": "crates/seeddesk-mutator/src/frontend/tests/guardian.rs",
    "x11-stacking": "src/compositor/headless/x11_stacking.rs",
    "fullscreen-focus": "src/compositor/headless/x11_focus.rs",
    "focus-retention": "src/compositor/headless/focus_retention.rs",
    "mouse-control": "src/compositor/headless/pointing_devices.rs",
    "file-recovery": "crates/apps/seeddesk-app-file-browser/src/app/recovery_flow.rs",
    "system-status": "src/compositor/headless/system_status.rs",
    "idle-lock": "src/compositor/headless/idle_lock.rs",
    "time-region": "src/compositor/headless/time_region.rs",
}


def case_names(registry_source: str) -> set[str]:
    return {
        node.args[0].value
        for node in ast.walk(ast.parse(registry_source))
        if isinstance(node, ast.Call) and getattr(node.func, "id", None) == "VmCase"
        and node.args and isinstance(node.args[0], ast.Constant)
    }


def migrated_cases(registry_source: str) -> dict[str, str]:
    cases: dict[str, str] = {}
    for node in ast.walk(ast.parse(registry_source)):
        if not (isinstance(node, ast.Call) and getattr(node.func, "id", None) == "VmCase"):
            continue
        if not any(keyword.arg == "resources" for keyword in node.keywords):
            continue
        name, body = node.args[0], node.args[1]
        if not (isinstance(name, ast.Constant) and isinstance(body, ast.Attribute)
                and isinstance(body.value, ast.Name)):
            raise AssertionError(f"a migrated VmCase must name its body as module.function: {ast.dump(node)[:120]}")
        cases[name.value] = body.value.id
    return cases


def case_modules(body: str, source_of) -> list[str]:
    modules, pending = [], [body]
    while pending:
        module = pending.pop()
        if module in modules:
            continue
        modules.append(module)
        for node in ast.walk(ast.parse(source_of(module))):
            if isinstance(node, ast.ImportFrom) and node.level == 1 and node.module:
                if node.module.endswith(CASE_MODULE_SUFFIXES):
                    pending.append(node.module)
    return modules


def _callee(call: ast.Call) -> str | None:
    function = call.func
    if isinstance(function, ast.Attribute):
        return function.attr
    if isinstance(function, ast.Name):
        return function.id
    return None


def _stretched(budget: ast.AST) -> bool:
    return any(isinstance(node, ast.Call) and _callee(node) == "dilated" for node in ast.walk(budget))


def _keeps_its_length(call: ast.Call, *declarations: str) -> bool:
    return any(keyword.arg in declarations
               and not (isinstance(keyword.value, ast.Constant) and keyword.value.value is False)
               for keyword in call.keywords)


def twice_stretched_guest_path_waits(source: str) -> list[tuple[int, str]]:
    """
    Finds wait_for_guest_path calls handed pre-dilated budgets, including branching waits.
    Branching waits keep their written length because they decide when to move on, never whether the
    path arrived.
    """
    found: list[tuple[int, str]] = []
    for node in ast.walk(ast.parse(source)):
        if not (isinstance(node, ast.Call) and _callee(node) == "wait_for_guest_path"):
            continue
        for keyword in node.keywords:
            if keyword.arg == "seconds" and _stretched(keyword.value):
                found.append((node.lineno,
                              "stretches a branching wait, which keeps its written length"
                              if _keeps_its_length(node, "branches") else
                              "stretches a guest path's budget that the wait stretches again"))
    return found


def twice_stretched_journal_waits(source: str) -> list[tuple[int, str]]:
    """
    Finds wait_for_journal calls with pre-dilated budgets (4th positional arg or seconds=),
    including negative/branching waits.
    Both keep their written length because a dilated settle window only proves the same absence more
    slowly.
    """
    found: list[tuple[int, str]] = []
    for node in ast.walk(ast.parse(source)):
        if not (isinstance(node, ast.Call) and _callee(node) == "wait_for_journal"):
            continue
        budgets = node.args[3:4] + [
            keyword.value for keyword in node.keywords if keyword.arg == "seconds"
        ]
        if any(_stretched(budget) for budget in budgets):
            found.append((node.lineno,
                          "stretches a window that keeps its written length"
                          if _keeps_its_length(node, "negative", "branches") else
                          "stretches a journal budget that the wait stretches again"))
    return found


def raw_waits(source: str) -> list[tuple[int, str]]:
    """
    Returns (line, why) for bare sleep() calls and pre-dilated wait_for_guest_path budgets (e.g.
    seconds=dilated(30.0), which delays a real miss 10x).
    Plain seconds=30, named budgets, and operation remainders pass.
    """
    found: list[tuple[int, str]] = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Call) and _callee(node) == "sleep":
            found.append((node.lineno, "sleeps for a literal span instead of waiting on a deadline"))
    found += twice_stretched_guest_path_waits(source)
    return found


class MigratedCasesNeverSleep(unittest.TestCase):
    def setUp(self) -> None:
        self.cases = migrated_cases((ACCEPTANCE / "registry.py").read_text(encoding="utf-8"))

    @staticmethod
    def source_of(module: str) -> str:
        return (ACCEPTANCE / f"{module}.py").read_text(encoding="utf-8")

    def test_the_migrated_set_only_grows(self) -> None:
        staying = FIRST_MIGRATED - set(RETIRED)
        self.assertTrue(staying <= set(self.cases),
                        f"a case left the migrated set: {sorted(staying - set(self.cases))}")

    def test_a_retired_case_is_gone_from_the_vm_layer_and_runs_elsewhere(self) -> None:
        self.assertTrue(set(RETIRED) <= FIRST_MIGRATED, "only a migrated case can retire")
        every = case_names((ACCEPTANCE / "registry.py").read_text(encoding="utf-8"))
        for case, test in sorted(RETIRED.items()):
            with self.subTest(case=case):
                self.assertNotIn(case, every, f"{case} retired but is still a VM case")
                self.assertTrue((ROOT / test).is_file(),
                                f"{case} retired to {test}, which does not exist")

    def test_no_migrated_case_waits_a_literal_span(self) -> None:
        for case, body in sorted(self.cases.items()):
            with self.subTest(case=case):
                for module in case_modules(body, self.source_of):
                    found = raw_waits(self.source_of(module))
                    self.assertEqual(found, [], f"{module}.py waits a literal span: "
                                     + "; ".join(f"line {line}: {why}" for line, why in found))

    def test_shared_case_helpers_never_stretch_a_guest_path_budget_twice(self) -> None:
        for module in SHARED_CASE_HELPERS:
            with self.subTest(module=module):
                found = twice_stretched_guest_path_waits(self.source_of(module))
                self.assertEqual(found, [], f"{module}.py waits a literal span: "
                                 + "; ".join(f"line {line}: {why}" for line, why in found))

    def test_shared_journal_helpers_never_stretch_a_journal_budget_twice(self) -> None:
        for module in SHARED_JOURNAL_HELPERS:
            with self.subTest(module=module):
                found = twice_stretched_journal_waits(self.source_of(module))
                self.assertEqual(found, [], f"{module}.py waits a literal span: "
                                 + "; ".join(f"line {line}: {why}" for line, why in found))

    def test_the_scenario_infrastructure_never_sleeps_either(self) -> None:
        for module in SCENARIO_INFRASTRUCTURE:
            with self.subTest(module=module):
                found = raw_waits(self.source_of(module))
                self.assertEqual(found, [], f"{module}.py waits a literal span: "
                                 + "; ".join(f"line {line}: {why}" for line, why in found))


class TheDetectorReadsWhatMatters(unittest.TestCase):

    def test_a_raw_sleep_is_found(self) -> None:
        for snippet in ("time.sleep(0.2)\n", "clock.sleep(remaining)\n", "sleep(1)\n"):
            with self.subTest(snippet=snippet.strip()):
                found = raw_waits(snippet)
                self.assertEqual(len(found), 1, found)
                self.assertIn("sleeps", found[0][1])

    def test_a_twice_stretched_guest_path_wait_is_found(self) -> None:
        for snippet in (
            "wait_for_guest_path(guest, path, present=False, seconds=dilated(30.0))\n",
            "wait_for_guest_path(guest, path, present=True, seconds=min(dilated(10.0), deadline.remaining))\n",
        ):
            with self.subTest(snippet=snippet.strip()):
                found = raw_waits(snippet)
                self.assertEqual(len(found), 1, found)
                self.assertIn("stretches again", found[0][1])

    def test_a_twice_stretched_journal_wait_is_found(self) -> None:
        for snippet in (
            "wait_for_journal(guest, journal, predicate, dilated(30.0))\n",
            "wait_for_journal(guest, journal, predicate, seconds=dilated(20.0))\n",
        ):
            with self.subTest(snippet=snippet.strip()):
                found = twice_stretched_journal_waits(snippet)
                self.assertEqual(len(found), 1, found)
                self.assertIn("stretches again", found[0][1])

    def test_a_stretched_settle_window_or_branching_wait_is_found(self) -> None:
        for snippet in (
            "wait_for_journal(guest, journal, predicate, dilated(3), negative=True)\n",
            "wait_for_journal(guest, journal, predicate, seconds=dilated(5.0), branches=True)\n",
        ):
            with self.subTest(snippet=snippet.strip()):
                found = twice_stretched_journal_waits(snippet)
                self.assertEqual(len(found), 1, found)
                self.assertIn("keeps its written length", found[0][1])
        found = raw_waits(
            "wait_for_guest_path(guest, path, present=True, seconds=dilated(5.0), branches=follows)\n")
        self.assertEqual(len(found), 1, found)
        self.assertIn("keeps its written length", found[0][1])

    def test_a_written_derived_or_negative_journal_wait_passes(self) -> None:
        for snippet in (
            "wait_for_journal(guest, journal, predicate, 30)\n",
            "wait_for_journal(guest, journal, predicate, ACTION_OUTCOME_TIMEOUT)\n",
            "wait_for_journal(guest, journal, predicate, min(2.0, remaining), branches=True)\n",
            "wait_for_journal(guest, journal, predicate, 3, negative=True)\n",
        ):
            with self.subTest(snippet=snippet.strip()):
                self.assertEqual(twice_stretched_journal_waits(snippet), [])

    def test_generous_by_default_budgets_pass(self) -> None:
        for snippet in (
            "context.deadline(30)\n",
            "context.deadline(150, dilate=False)\n",
            "Deadline.after(60)\n",
            "Deadline.after(SCENARIO_RETIREMENT_SECONDS)\n",
            "deadline.cap(NATIVE_RETIREMENT_SECONDS)\n",
            "deadline.cap(2 * 5)\n",
            "deadline.cap(budget.remaining)\n",
            "wait(receiver, seconds=150)\n",
            "guest.ssh(command, timeout=30)\n",
            "wait_for_guest_path(guest, path, present=False, seconds=30)\n",
            "wait_for_guest_path(guest, path, present=True, seconds=deadline.remaining)\n",
            "wait_for_guest_path(guest, path, present=True, seconds=ACTION_OUTCOME_TIMEOUT)\n",
        ):
            with self.subTest(snippet=snippet.strip()):
                self.assertEqual(raw_waits(snippet), [])

    def test_the_registry_reader_names_bodies_and_skips_unmigrated_cases(self) -> None:
        registry = (
            "VmCase(\"time-region\", time_region.time_region_phase, resources=ScenarioResources.TIME_REGION, depends_on=(\"shell-input\",))\n"
            "VmCase(\"old-shape\", old_shape.old_shape_phase, depends_on=(\"guest-preflight\",))\n"
        )
        self.assertEqual(migrated_cases(registry), {"time-region": "time_region"})

    def test_case_modules_follow_the_cases_own_fixtures_only(self) -> None:
        sources = {
            "printing": "from .operation_executor import ScenarioContext\nfrom .printing_fixtures import Printer\n",
            "printing_fixtures": "from .ui_outcomes import ControlFlags\nfrom .printing_sources import Spool\n",
            "printing_sources": "import time\n",
        }
        self.assertEqual(case_modules("printing", sources.__getitem__),
                         ["printing", "printing_fixtures", "printing_sources"])

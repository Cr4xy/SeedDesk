"""One VM job runs selected cases in one fresh guest, executing the union of their prerequisite
closures once each in graph-declared order (so shared prerequisites run once); a repetition still
repeats one case.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack, nullcontext
from dataclasses import replace
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
import uuid

ROOT = Path(__file__).resolve().parents[2]
for path in (ROOT / "scripts", ROOT / "tests" / "vm"):
    if os.fspath(path) not in sys.path:
        sys.path.insert(0, os.fspath(path))
import runtime_snapshots  # noqa: E402
import test_job_coverage  # noqa: E402
import test_job_model  # noqa: E402
from vm_acceptance import runner  # noqa: E402
from vm_acceptance import failure_artifacts  # noqa: E402
from vm_acceptance.case_chain import VmCaseChain  # noqa: E402
from vm_acceptance.registry import VM_SCENARIO_GRAPHS  # noqa: E402
from vm_acceptance.scenario_graph import VmCase, VmCaseKind, VmFixture, VmScenarioGraph  # noqa: E402
from vm_acceptance.full_shell_input_fixtures import ShellInputExperiment  # noqa: E402
from vm_acceptance.scenario_resources import ScenarioResources  # noqa: E402
import atomic_file
import job_trace
REAL_EMIT = job_trace.emit


def fixture_graph(ran: list[str]) -> VmScenarioGraph:
    def phase(name):
        return lambda guest: ran.append(name)

    return VmScenarioGraph("fixture", (
        VmCase("preflight", phase("preflight")),
        VmCase("first", phase("first"), depends_on=("preflight",)),
        VmCase("unrelated", phase("unrelated"), depends_on=("preflight",)),
        VmCase("second", phase("second"), depends_on=("first",)),
        VmCase("stress", phase("stress"), depends_on=("preflight",), kind=VmCaseKind.STRESS),
    ))


class PlanTests(unittest.TestCase):
    def test_several_cases_run_their_union_of_closures_once_in_declared_order(self) -> None:
        graph = fixture_graph([])
        plan = graph.plan(("second", "stress"))
        self.assertEqual(plan.case_ids, ("preflight", "first", "second", "stress"))
        self.assertEqual(plan.selected_cases, ("second", "stress"))
        self.assertEqual(plan.selected_case, "second+stress")
        self.assertEqual(graph.plan(("stress", "second")).case_ids, plan.case_ids)

    def test_one_case_plans_exactly_as_before(self) -> None:
        graph = fixture_graph([])
        for selection in ("second", ("second",)):
            plan = graph.plan(selection)
            self.assertEqual(plan.case_ids, ("preflight", "first", "second"))
            self.assertEqual((plan.selected_case, plan.selected_cases), ("second", ("second",)))
        whole = graph.plan()
        self.assertEqual(whole.case_ids, ("preflight", "first", "unrelated", "second"))
        self.assertEqual((whole.selected_case, whole.selected_cases), (None, ()))

    def test_an_empty_repeated_or_unknown_selection_is_refused(self) -> None:
        graph = fixture_graph([])
        for selection in ((), ("first", "first"), ("first", "absent")):
            with self.subTest(selection=selection), self.assertRaises(ValueError):
                graph.plan(selection)

    def test_the_registry_plans_a_shared_expensive_prerequisite_once(self) -> None:
        plan = VM_SCENARIO_GRAPHS["desktop"].plan(("appearance", "reload"))
        self.assertEqual(plan.case_ids, ("guest-preflight", "session-ready", "appearance",
                                         "terminal-ready", "reload"))

    def test_a_multi_case_plan_executes_in_declared_order(self) -> None:
        ran: list[str] = []
        graph = fixture_graph(ran)
        graph.execute(object(), graph.plan(("second", "unrelated")))
        self.assertEqual(ran, ["preflight", "first", "unrelated", "second"])


class CaseChainTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.events = []
        self.guests = []
        self.values = []
        self.host = mock.Mock(return_value=None)
        self.progress = self.enterContext(mock.patch("job_trace.emit"))

    @staticmethod
    def cases_by_id(report):
        return {case["case"]: case for case in report["cases"]}

    @staticmethod
    def replace_case(graph, case_id, function):
        return VmScenarioGraph(graph.mode, tuple(
            replace(case, function=function) if case.case_id == case_id else case for case in graph.cases))

    def run_with_unavailable_capability(self, graph, cases):
        import test_capabilities
        policy = test_capabilities.Policy({"fixture": "fixture service"}, tuple(
            {"runner": "vm", "mode": "desktop", "case": case,
             "capability": "fixture", "reason": "requires fixture service"} for case in cases))
        recipe = SimpleNamespace(capabilities={"fixture": {"available": False, "reason": "service unavailable"}})
        with mock.patch.object(test_capabilities, "load", return_value=policy), \
                mock.patch("vm_acceptance.guest_recipes.selected_guest_recipe", return_value=recipe), \
                mock.patch("sys.stdout"):
            return self.run_chain(graph)

    def run_chain(self, graph, selection=None, executor=None):
        chain = VmCaseChain(graph, graph.plan(selection), self.root / "chain.json")

        def run(segment):
            guest = SimpleNamespace(identity=len(self.guests) + 1)
            self.guests.append(guest)
            self.events.append(("start", guest.identity))
            try:
                values = graph.execute(guest, segment.plan, case_outcome=segment.observe)
                self.values.append(values)
                return 0
            except Exception as error:
                self.events.append(("capture", guest.identity))
                segment.artifacts = f"guest-{guest.identity}-failure"
                segment.error = str(error)
                return 1
            finally:
                self.events.append(("stop", guest.identity))

        status = chain.run(executor or run, host_unavailable=self.host)
        return status, json.loads(chain.record.read_text())

    def graph(self, failures=("broken",)):
        def phase(name):
            def body(guest):
                self.events.append((name, guest.identity))
                if name in failures:
                    raise RuntimeError(name + " failed")
            return body

        def producer(guest):
            self.events.append(("producer", guest.identity))
            return str(guest.identity)

        def consumer(guest, value):
            self.assertEqual(value, str(guest.identity), "fixture crossed a guest boundary")
            self.events.append(("consumer", guest.identity))
            if "consumer" in failures:
                raise RuntimeError("consumer failed")

        return VmScenarioGraph("desktop", (
            VmCase("producer", producer, provides=(VmFixture.DESKTOP_UID,)),
            VmCase("broken", phase("broken"), depends_on=("producer",)),
            VmCase("dependent", phase("dependent"), depends_on=("broken",)),
            VmCase("transitive", phase("transitive"), depends_on=("dependent",)),
            VmCase("consumer", consumer, depends_on=("producer",), requires=(VmFixture.DESKTOP_UID,)),
            VmCase("independent", phase("independent")),
            VmCase("stress", phase("stress"), kind=VmCaseKind.STRESS),
        ))

    def test_failure_reboots_replays_prerequisites_and_skips_only_dependents(self):
        status, report = self.run_chain(self.graph())
        self.assertEqual(status, 1)
        self.assertEqual(self.events, [
            ("start", 1), ("producer", 1), ("broken", 1), ("capture", 1), ("stop", 1),
            ("start", 2), ("producer", 2), ("consumer", 2), ("independent", 2), ("stop", 2)])
        self.assertEqual(self.values, [{VmFixture.DESKTOP_UID: "2"}])
        self.assertEqual(report["outcome"], "failed")
        self.assertEqual(report["exit_status"], 1)
        self.assertEqual(report["segments"][1]["planned_cases"], ["producer", "consumer", "independent"])
        cases = self.cases_by_id(report)
        for case in ("dependent", "transitive"):
            self.assertEqual(cases[case]["outcome"], "dependency-skipped")
            self.assertEqual(cases[case]["blocked_by"], ["broken"])
        self.assertEqual(cases["consumer"]["outcome"], "passed")
        self.assertEqual([event["replay"] for event in report["outcomes"] if event["case"] == "producer"], [False, True])
        self.assertEqual(report["segments"][0]["artifacts"], "guest-1-failure")
        outcomes = [call.kwargs for call in self.progress.call_args_list if call.args == ("vm_case_outcome",)]
        self.assertEqual(len(outcomes), len(report["outcomes"]))
        self.assertTrue(all(event["schema"] == 1 and event["mode"] == "desktop" for event in outcomes))

    def test_failed_apps_skip_declared_closures_and_run_independent_cases(self):
        ran = []
        graph = VmScenarioGraph("desktop", (
            VmCase("preflight", lambda guest: ran.append("preflight"), applications=()),
            VmCase("uses-notepad", lambda guest: ran.append("uses-notepad"), depends_on=("preflight",), applications=("notepad",)),
            VmCase("consumer", lambda guest: ran.append("consumer"), depends_on=("uses-notepad",), applications=()),
            VmCase("independent", lambda guest: ran.append("independent"), depends_on=("preflight",), applications=("reader",)),
            VmCase("undeclared", lambda guest: ran.append("undeclared")),
        ))
        with mock.patch.dict(os.environ, {"SEEDDESK_VM_FAILED_APP_BUILDS": json.dumps({"notepad": "build-app-notepad"})}):
            status, report = self.run_chain(graph)
        self.assertEqual(status, 0)
        self.assertEqual(report["outcome"], "partial")
        self.assertEqual(ran, ["preflight", "independent"])
        self.assertEqual(report["segments"][0]["planned_cases"], ["preflight", "independent"])
        skipped = [c for c in report["cases"] if c['outcome'] == 'dependency-skipped']
        self.assertEqual([c['case'] for c in skipped], ['uses-notepad', 'consumer', 'undeclared'])
        for case in skipped:
            self.assertEqual(case['failed_builds'], ['build-app-notepad'])
            self.assertIn('build-app-notepad failed', case['reason'])
            self.assertEqual(case['seconds'], 0)

    def test_all_cases_blocked_by_app_builds_never_start_a_guest_and_fail_empty_job(self):
        graph = VmScenarioGraph("desktop", (VmCase("needs-apps", lambda guest: None, applications=("notepad", "reader")),))
        failures = {"notepad": "build-app-notepad", "reader": "build-app-reader"}
        execute = mock.Mock(side_effect=AssertionError("guest started"))
        with mock.patch.dict(os.environ, {"SEEDDESK_VM_FAILED_APP_BUILDS": json.dumps(failures)}):
            status, report = self.run_chain(graph, executor=execute)
        self.assertEqual(status, 1)
        self.assertEqual(report['segments'], [])
        self.assertEqual(report['cases'][0]['failed_builds'], sorted(failures.values()))
        execute.assert_not_called()

    def test_host_conditions_during_cases_and_later_preflight_keep_status_78(self):
        import host_storage
        from vm_acceptance.core import HostUnavailable
        for error in (HostUnavailable("no KVM"), host_storage.HostStorageUnavailable("no disk")):
            with self.subTest(error=type(error).__name__):
                graph = VmScenarioGraph("desktop", (VmCase("host", lambda guest: (_ for _ in ()).throw(error)),
                                                     VmCase("later", lambda guest: None)))
                def execute(segment):
                    graph.execute(object(), segment.plan, case_outcome=segment.observe, case_started=segment.start)
                    return 0
                status, report = self.run_chain(graph, executor=execute)
                self.assertEqual(status, 78)
                self.assertEqual(report["outcome"], "host-unavailable")
                self.assertEqual(report["segments"][0]["exit_status"], 78)
                self.assertEqual([case["outcome"] for case in report["cases"]], ["host-unavailable", "host-unavailable"])
                self.assertGreaterEqual(report["cases"][0]["seconds"], 0)
        def later_preflight(segment):
            if segment.index == 1:
                segment.observe("producer", "passed", None)
                segment.observe("broken", "failed", "failure")
                return 1
            raise HostUnavailable("KVM disappeared")
        status, report = self.run_chain(self.graph(), executor=later_preflight)
        self.assertEqual(status, 78)
        self.assertEqual(report["segments"][-1]["exit_status"], 78)
        self.assertEqual(report["cases"][-1]["outcome"], "host-unavailable")

    def test_case_duration_and_long_reason_are_kept_without_dropping_the_event(self):
        from vm_acceptance.case_chain import VmCaseSegment
        import job_trace
        events = self.root / "events.jsonl"
        events.touch()
        graph = self.graph()
        chain = VmCaseChain(graph, graph.plan(), self.root / "durations.json")
        segment = VmCaseSegment(1, chain.plan, lambda case, outcome, reason, **fields: chain.observe(1, case, outcome, reason, **fields))
        with mock.patch("vm_acceptance.case_chain.time", SimpleNamespace(monotonic=mock.Mock(side_effect=[10.0, 12.5]))),              mock.patch.dict(os.environ, {"SEEDDESK_GATE_PROGRESS_DIRECTORY": str(self.root)}),              mock.patch.object(job_trace, "emit", REAL_EMIT):
            segment.start("broken")
            segment.observe("broken", "failed", "ä\\\"" * 6000)
        self.assertEqual(chain.outcomes[0]["seconds"], 2.5)
        event = json.loads(events.read_text())
        self.assertEqual(event["outcome"], "failed")
        self.assertTrue(event["reason"].endswith("[truncated]"))
        self.assertLessEqual(events.stat().st_size, job_trace.MAX_EVENT)

    def test_each_failure_ends_its_guest_and_still_finishes_independent_work(self):
        status, report = self.run_chain(self.graph(("broken", "consumer")))
        self.assertEqual(status, 1)
        self.assertEqual(len(self.guests), 3)
        self.assertEqual([item for item in self.events if item[0] in ("start", "capture", "stop")],
                         [("start", 1), ("capture", 1), ("stop", 1),
                          ("start", 2), ("capture", 2), ("stop", 2), ("start", 3), ("stop", 3)])
        self.assertEqual([case["case"] for case in report["cases"] if case["outcome"] == "failed"], ["broken", "consumer"])

    def test_fixture_dependency_names_the_failed_provider(self):
        def producer(guest):
            raise RuntimeError("fixture setup failed")
        graph = self.replace_case(self.graph(), "producer", producer)
        status, report = self.run_chain(graph, ("consumer", "independent"))
        self.assertEqual(status, 1)
        cases = self.cases_by_id(report)
        self.assertEqual(cases["consumer"]["blocked_by"], ["producer"])
        self.assertEqual(cases["independent"]["outcome"], "passed")

    def test_a_prerequisite_that_fails_on_replay_blocks_its_remaining_consumers(self):
        graph = self.graph()
        original = graph.case("producer").function
        def producer(guest):
            if guest.identity == 2:
                raise RuntimeError("replayed prerequisite failed")
            return original(guest)
        graph = self.replace_case(graph, "producer", producer)
        status, report = self.run_chain(graph)
        self.assertEqual(status, 1)
        cases = self.cases_by_id(report)
        self.assertEqual(cases["consumer"]["blocked_by"], ["producer"])
        self.assertEqual(cases["producer"]["outcome"], "failed")
        self.assertEqual(cases["independent"]["outcome"], "passed")
        self.assertEqual(len(self.guests), 3)

    def test_a_successful_chain_uses_one_guest_and_stays_in_the_selection(self):
        status, report = self.run_chain(self.graph(()), "consumer")
        self.assertEqual(status, 0)
        self.assertEqual(len(self.guests), 1)
        self.assertEqual(report["planned_cases"], ["producer", "consumer"])
        self.assertEqual(report["outcome"], "passed")

    def test_default_execution_preserves_the_original_exception_and_stops_immediately(self):
        calls = []
        failure = RuntimeError("original")
        def broken(guest):
            calls.append("broken")
            raise failure
        def later(guest):
            calls.append("later")
        graph = VmScenarioGraph("desktop", (VmCase("broken", broken), VmCase("later", later)))
        with self.assertRaises(RuntimeError) as raised:
            graph.execute(object(), graph.plan())
        self.assertIs(raised.exception, failure)
        self.assertEqual(calls, ["broken"])
        self.assertFalse(any(call.args == ("vm_case_outcome",) for call in self.progress.call_args_list))

    def test_a_host_condition_or_failure_outside_a_case_records_why_the_rest_cannot_run(self):
        for status in (1, 78):
            with self.subTest(status=status):
                def run(segment):
                    segment.error = "guest could not start"
                    return status
                returned, report = self.run_chain(self.graph(), executor=run)
                self.assertEqual(returned, status)
                self.assertEqual(len(report["segments"]), 1)
                self.assertTrue(all(case["outcome"] == ("host-unavailable" if status == 78 else "not-run") and case["reason"] == "guest could not start"
                                    and not case["blocked_by"] for case in report["cases"]))

    def test_an_unusable_host_after_a_case_failure_stops_the_remaining_guests(self):
        self.host.return_value = "no space for another guest"
        status, report = self.run_chain(self.graph())
        self.assertEqual(status, 78)
        self.assertEqual(len(self.guests), 1)
        cases = self.cases_by_id(report)
        self.assertEqual(cases["dependent"]["blocked_by"], ["broken"])
        self.assertEqual(cases["consumer"]["reason"], self.host.return_value)

    def test_cancellation_never_boots_a_replacement_and_keeps_completed_outcomes(self):
        graph = self.graph()
        def run(segment):
            segment.observe("producer", "passed", None)
            segment.observe("broken", "interrupted", "cancelled")
            raise KeyboardInterrupt("cancelled")
        with self.assertRaises(KeyboardInterrupt):
            self.run_chain(graph, executor=run)
        report = json.loads((self.root / "chain.json").read_text())
        self.assertEqual(report["outcome"], "cancelled")
        self.assertEqual(report["cases"][0]["outcome"], "passed")
        self.assertEqual(report["cases"][1]["outcome"], "interrupted")
        self.assertEqual(len(report["segments"]), 1)

    def test_missing_outcomes_cannot_turn_into_success(self):
        with self.assertRaisesRegex(RuntimeError, "without completing"):
            self.run_chain(self.graph(), executor=lambda segment: 0)

    def test_capability_skips_keep_their_reason_and_an_all_skipped_job_still_fails(self):
        for all_skipped in (False, True):
            with self.subTest(all_skipped=all_skipped):
                names = ("one", "two") if all_skipped else ("one",)
                graph = VmScenarioGraph("desktop", (
                    VmCase("one", lambda guest: None), VmCase("two", lambda guest: None)))
                status, report = self.run_with_unavailable_capability(graph, names)
                self.assertEqual(status, 1 if all_skipped else 0)
                self.assertEqual(report["cases"][0]["outcome"], "skipped")
                self.assertEqual(report["cases"][0]["reason"], "service unavailable")
                self.assertEqual(report["cases"][0]["blocked_by"], [])

    def test_a_chain_cannot_start_from_an_incomplete_plan(self):
        graph = self.graph()
        with self.assertRaisesRegex(ValueError, "exact declared plan closure"):
            VmCaseChain(graph, replace(graph.plan(), cases=graph.plan().cases[1:]), self.root / "chain.json")

    def test_a_capability_skipped_dependent_also_names_its_failed_prerequisite(self):
        status, report = self.run_with_unavailable_capability(self.graph(), ("dependent", "transitive"))
        self.assertEqual(status, 1)
        cases = self.cases_by_id(report)
        self.assertEqual(cases["dependent"]["blocked_by"], ["broken"])
        self.assertIn("service unavailable", cases["dependent"]["reason"])
        self.assertFalse(cases["dependent"]["replay"])

    def test_resource_segments_execute_their_exact_closure_with_new_owned_values(self):
        from test_continuity_pool import ContinuityWorld, _SOURCE, _NATIVE
        from test_scenario_runtime import ordinary_source

        source = _SOURCE + '\ndef broken(context):\n    raise RuntimeError("independent failure")\n'
        with ordinary_source(source) as producer:
            functions = producer.__globals__
            graph = VmScenarioGraph("desktop", (
                VmCase("producer", producer, provides=(_NATIVE,), resources=ScenarioResources.SHORTCUTS),
                VmCase("broken", functions["broken"], resources=ScenarioResources.SHORTCUTS),
                VmCase("consumer", functions["consumer"], depends_on=("producer",), requires=(_NATIVE,),
                       resources=ScenarioResources.SHORTCUTS)))
            worlds = []
            def run(segment):
                self.assertEqual(segment.plan, graph.plan(segment.plan.selected_cases or None))
                world = ContinuityWorld()
                worlds.append(world)
                with world.endpoints():
                    try:
                        graph.execute(world, segment.plan, case_outcome=segment.observe)
                        return 0
                    except RuntimeError as error:
                        self.assertEqual(str(error), "independent failure")
                        return 1
            status, report = self.run_chain(graph, executor=run)
        self.assertEqual(status, 1)
        self.assertEqual(len(worlds), 2)
        self.assertEqual(report["segments"][1]["planned_cases"], ["producer", "consumer"])
        self.assertTrue(all((102, 502) in world.dead for world in worlds))
        self.assertEqual(report["cases"][-1]["outcome"], "passed")


class CaseChainLayerTests(unittest.TestCase):
    def test_real_layer_lifecycle_captures_each_failure_before_starting_a_fresh_guest(self):
        self.exercise_layer()

    def test_resolved_topology_reaches_each_guest_created_by_the_real_layer(self):
        for output_count in (1, 2):
            with self.subTest(output_count=output_count):
                self.exercise_layer(output_count=output_count)

    def test_real_layer_records_host_conditions_during_a_case_or_preflight(self):
        from vm_acceptance.core import HostUnavailable
        import host_storage
        for error in (HostUnavailable("no KVM"), host_storage.HostStorageUnavailable("no disk")):
            with self.subTest(error=type(error).__name__):
                self.exercise_layer(failure=error, expected=78)
                self.exercise_layer(failure=error, preflight_failure=True, expected=78)
        self.exercise_layer(failure=host_storage.HostStorageUnavailable("no disk"), storage_failure=True, expected=78)

    def test_normal_layer_preserves_host_condition_without_publishing_failure_artifacts(self):
        from vm_acceptance.core import HostUnavailable
        self.exercise_layer(failure=HostUnavailable("no KVM"), keep_going=False)

    def exercise_layer(self, failure=None, *, preflight_failure=False, storage_failure=False,
                       expected=1, keep_going=True, output_count=2):
        with tempfile.TemporaryDirectory() as temporary, ExitStack() as stack:
            root = Path(temporary)
            events = []
            guests = []
            class Guest:
                def __init__(self, args, work, *remaining, graphics_output_count):
                    self.work = work
                    self.graphics_output_count = graphics_output_count
                    self.identity = len(guests) + 1
                    self.transport_metrics = SimpleNamespace()
                    guests.append(self)
                def start(self):
                    events.append(("start", self.identity))
                def stop(self):
                    events.append(("stop", self.identity))
                def capture_failure(self):
                    events.append(("capture", self.identity))
                    atomic_file.write_text(self.work / "failure.txt", str(self.identity))
                def write_transport_metrics(self):
                    return "{}"
            def broken(guest):
                raise failure if failure is not None else RuntimeError("case failed")
            def independent(guest):
                events.append(("independent", guest.identity))
            graph = VmScenarioGraph("desktop", (
                VmCase("broken", broken, graphics_outputs=(output_count,)),
                VmCase("independent", independent, graphics_outputs=(output_count,)),
            ))
            lease = mock.Mock(provisioned=object(), key=object(), cache_key="fixture", assert_intact=mock.Mock())
            session = mock.Mock()
            session.lease.return_value = lease
            for name, value in {"ROOT": root, "ARTIFACTS": root / "artifacts", "Guest": Guest,
                                "validate_vm_arguments": lambda args: None,
                                "preflight": lambda: None,
                                "stand_in_undeclared_applications": lambda args, plan: None,
                                "staged_stand_ins": lambda args: (),
                                "run_vm_artifact_janitor": lambda: None,
                                "admitted_guest": nullcontext,
                                "admitted_vm_slot": lambda: nullcontext(0),
                                "declared_run_machine": lambda: None,
                                "observe_scenario_phases": lambda *args, **kwargs: nullcontext(lambda case: nullcontext()),
                                "margin_record_directory": lambda work: root / "margins" / work.name,
                                "observation_directory": lambda work: root / "observations" / work.name}.items():
                stack.enter_context(mock.patch.object(runner, name, value))
            stack.enter_context(mock.patch.object(failure_artifacts, "ARTIFACTS", root / "artifacts"))
            stack.enter_context(mock.patch.object(runner.host_storage, "check_vm"))
            stack.enter_context(mock.patch.object(runner.mode_scheduler, "host_cannot_run_a_vm_layer", return_value=None))
            stack.enter_context(mock.patch("sys.stdout"))
            stack.enter_context(mock.patch("sys.stderr"))
            output = root / "job-output"
            stack.enter_context(mock.patch.dict(os.environ, {"SEEDDESK_JOB_OUTPUT_DIRECTORY": str(output),
                                                           "SEEDDESK_VM_RETAIN_FAILURES": "1"}))
            if preflight_failure:
                stack.enter_context(mock.patch.object(runner, "preflight", side_effect=failure))
            if storage_failure:
                stack.enter_context(mock.patch.object(runner.host_storage, "check_vm", side_effect=failure))
            args = argparse.Namespace(modes=["desktop"], keep_going=keep_going)
            if not keep_going:
                with mock.patch.object(runner, "publish_vm_failure_artifacts") as published:
                    with self.assertRaises(type(failure)):
                        runner.execute_vm_layer(args, "desktop", session, {"desktop": graph})
                published.assert_not_called()
                self.assertFalse((output / "vm-case-chain.json").exists())
                self.assertEqual(events, [("start",1),("capture",1),("stop",1)])
                return
            self.assertEqual(runner.execute_vm_layer(args, "desktop", session, {"desktop": graph}), expected)
            self.assertEqual([guest.graphics_output_count for guest in guests], [output_count] * len(guests))
            report = json.loads((output / "vm-case-chain.json").read_text())
            if expected == 78:
                self.assertEqual(report["outcome"], "host-unavailable")
                self.assertEqual(report["segments"][0]["exit_status"], 78)
                self.assertTrue(all(case["outcome"] == "host-unavailable" for case in report["cases"]))
                if preflight_failure or storage_failure:
                    self.assertEqual(events, [])
                else:
                    self.assertEqual(events, [("start", 1), ("capture", 1), ("stop", 1)])
                return
            self.assertEqual(events, [("start", 1), ("capture", 1), ("stop", 1),
                                      ("start", 2), ("independent", 2), ("stop", 2)], report)
            artifacts = Path(report["segments"][0]["artifacts"])
            self.assertEqual((artifacts / "failure.txt").read_text(), "1")
            self.assertTrue((artifacts / "causal-trace.jsonl").is_file())
            self.assertEqual(session.lease.call_count, 2)
            self.assertIsNot(guests[0], guests[1])

    def test_default_layer_does_not_start_a_case_chain(self):
        args = argparse.Namespace(modes=["desktop"])
        with mock.patch.object(runner, "VmCaseChain") as chain, \
                mock.patch.object(runner, "_run_vm_layer", return_value=17) as layer:
            self.assertEqual(runner.execute_vm_layer(args, "desktop", object(), {}), 17)
        chain.assert_not_called()
        self.assertEqual(layer.call_args.kwargs, {})

    def test_sdscheduler_vm_retain_failures_keeps_writing_to_bound_artifacts_and_skips_pruning(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        artifacts = root / "artifacts"
        artifacts.mkdir()
        output = root / "work"
        output.mkdir()
        with mock.patch.object(failure_artifacts, "ARTIFACTS", artifacts):
            with mock.patch.dict(os.environ, {
                "SEEDDESK_JOB_OUTPUT_DIRECTORY": str(output),
                "SEEDDESK_VM_RETAIN_FAILURES": "1",
                "SDSCHEDULER_WORK_DIR": str(output),
            }):
                self.assertEqual(failure_artifacts.artifact_store(), artifacts)
                for _ in range(failure_artifacts.RETAINED_FAILURES_PER_MODE + 2):
                    (artifacts / f"mutator-{uuid.uuid4()}").mkdir()
                self.assertEqual(failure_artifacts.prune_vm_failure_artifacts("mutator", None), 0)
                self.assertEqual(len(list(artifacts.iterdir())), failure_artifacts.RETAINED_FAILURES_PER_MODE + 2)
            env_without_sds = {k: v for k, v in os.environ.items() if k != "SDSCHEDULER_WORK_DIR"}
            env_without_sds.update({
                "SEEDDESK_JOB_OUTPUT_DIRECTORY": str(output),
                "SEEDDESK_VM_RETAIN_FAILURES": "1",
            })
            with mock.patch.dict(os.environ, env_without_sds, clear=True):
                self.assertEqual(failure_artifacts.artifact_store(), output / "vm-failures")


# Fixtures/experiments called by the shared session setup and the shell's own checks on top of it;
# together they match everything `shell-input` did before the session moved out, so neither list may
# drop an entry without a check going with it.
SESSION_SETUP = {
    "full": frozenset({
        "launch_normal_desktop",
        "plant_system_x_server_decoys",
        "ShellInputExperiment.SESSION_START",
        "ShellInputExperiment.PARK_POINTER",
    }),
    "desktop": frozenset({
        "install_test_polkit_policy",
        "launch_desktop_session",
        "shell_is_drawn",
    }),
}
SHELL_INPUT_CHECKS = {
    "full": frozenset({
        "verify_console_is_not_a_parallel_graphical_session",
        "screen_capture_baseline",
        "snapshot_grid_has_one_public_pointer_rectangle",
        "ShellInputExperiment.SNIP_CAPTURE",
        "ShellInputExperiment.DRAG_SELECT",
        "clock_advances_by_itself",
    }),
    "desktop": frozenset({"FocusedDesktopExperiment.SHELL_AND_INPUT"}),
}
SESSION_RESOURCES = {
    "full": ScenarioResources.SHELL_INPUT,
    "desktop": ScenarioResources.FOCUSED_DESKTOP,
}
SELECTING_JOB = {"full": "vm-full-session-chain", "desktop": "vm-desktop-services"}
DEPENDENT_JOBS = {
    "full": ("vm-full-fault-lifecycle", "vm-full-media-reload", "vm-full-protocols",
             "vm-full-shutdown"),
    "desktop": ("vm-desktop-appearance", "vm-desktop-application-shortcuts",
                "vm-desktop-pam-unlock"),
}


def session_calls(graph: VmScenarioGraph, cases: tuple[str, ...]) -> set[str]:
    """Record every fixture and experiment requested by session-resource bodies in this selection
    using a recording-only context matching what the guest would ask for.
    """
    names: list[str] = []

    class Fixtures:
        def __getattr__(self, name):
            def call(*_arguments, **_keywords):
                names.append(name)
                return mock.MagicMock()
            return call

    class Experiments:
        def run(self, identity, _parameters, *, deadline):
            names.append(f"{type(identity).__name__}.{identity.name}")
            return mock.MagicMock()

    context = SimpleNamespace(
        fixtures=Fixtures(), experiments=Experiments(),
        deadline=lambda _seconds, **_keywords: object(),
        continuity=mock.MagicMock(), observations=mock.MagicMock())
    for case in graph.plan(cases).cases:
        if case.resources is SESSION_RESOURCES[graph.mode]:
            case.function(context, *(object() for _ in case.requires))
    return set(names)


class SessionReadyTests(unittest.TestCase):
    """A job needing only a running desktop starts it without the shell's checks."""

    @classmethod
    def setUpClass(cls) -> None:
        definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        if definitions is None or problems:
            raise AssertionError("TestJobDefinitions.json is not well formed: " + "; ".join(problems[:20]))
        cls.runs = {run.job: run for run in test_job_coverage.declared(definitions).vm_runs}

    def test_a_dependent_job_starts_a_verified_session_and_makes_no_shell_check(self) -> None:
        for mode, jobs in DEPENDENT_JOBS.items():
            for job in jobs:
                with self.subTest(job=job):
                    run = self.runs[job]
                    self.assertEqual(run.mode, mode)
                    plan = VM_SCENARIO_GRAPHS[mode].plan(run.cases)
                    self.assertIn("session-ready", plan.case_ids)
                    self.assertNotIn("shell-input", plan.case_ids)
                    calls = session_calls(VM_SCENARIO_GRAPHS[mode], run.cases)
                    self.assertLessEqual(SESSION_SETUP[mode], calls)
                    self.assertEqual(SHELL_INPUT_CHECKS[mode] & calls, set())

    def test_the_job_selecting_shell_input_still_makes_every_check(self) -> None:
        for mode, job in SELECTING_JOB.items():
            with self.subTest(job=job):
                run = self.runs[job]
                self.assertIn("shell-input", run.cases)
                calls = session_calls(VM_SCENARIO_GRAPHS[mode], run.cases)
                self.assertLessEqual(SESSION_SETUP[mode] | SHELL_INPUT_CHECKS[mode], calls)

    def test_no_other_job_makes_a_shell_check(self) -> None:
        for job, run in sorted(self.runs.items()):
            if run.mode not in SELECTING_JOB or job == SELECTING_JOB[run.mode]:
                continue
            with self.subTest(job=job):
                calls = session_calls(VM_SCENARIO_GRAPHS[run.mode], run.cases)
                self.assertEqual(SHELL_INPUT_CHECKS[run.mode] & calls, set())

    def test_a_check_moved_into_the_session_setup_is_seen_in_every_dependent(self) -> None:
        """What a body calls is what counts, not which case it is filed under."""
        real = VM_SCENARIO_GRAPHS["full"]
        ready = real.case("session-ready")

        def heavier(context):
            context.experiments.run(ShellInputExperiment.SNIP_CAPTURE, None, deadline=None)
            return ready.function(context)

        graph = VmScenarioGraph("full", tuple(
            replace(case, function=heavier) if case is ready else case for case in real.cases))
        self.assertIn("ShellInputExperiment.SNIP_CAPTURE", session_calls(graph, ("protocols",)))


class SelectionTests(unittest.TestCase):
    def validate(self, **overrides) -> argparse.Namespace:
        values = {"modes": ["desktop"], "case": ["appearance", "reload"],
                  "repeat": None, "repetition_first": None,
                  "repetition_profile": None, "repetition_profile_plan": None, "repetition_seed": None}
        values.update(overrides)
        arguments = argparse.Namespace(**values)
        runner.validate_case_selection(arguments, VM_SCENARIO_GRAPHS)
        return arguments

    def test_several_cases_are_accepted_for_one_mode(self) -> None:
        self.validate()
        self.assertEqual(runner.selected_cases(argparse.Namespace(case=["a", "b"])), ("a", "b"))
        self.assertEqual(runner.selected_cases(argparse.Namespace(case="a")), ("a",))
        self.assertIsNone(runner.selected_cases(argparse.Namespace(case=None)))
        self.assertIsNone(runner.selected_cases(argparse.Namespace()))

    def test_keep_going_is_opt_in_and_cannot_mix_with_snapshot_repetition(self):
        self.validate(keep_going=True)
        with self.assertRaisesRegex(ValueError, "cannot be combined"):
            self.validate(keep_going=True, case=["appearance"], repeat=2)

    def test_a_repetition_repeats_exactly_one_case(self) -> None:
        with self.assertRaisesRegex(ValueError, "exactly one case"):
            self.validate(repeat=3)
        self.validate(case=["appearance"], repeat=3)
        # Reload's terminal continuity is a resource no guest snapshot owns.
        with self.assertRaisesRegex(ValueError, "snapshot ownership transaction"):
            self.validate(case=["reload"], repeat=3)

    def test_several_cases_still_need_one_mode(self) -> None:
        with self.assertRaisesRegex(ValueError, "exactly one VM mode"):
            self.validate(modes=["desktop", "full"])
        with self.assertRaises(ValueError):
            self.validate(case=["appearance", "no-such-case"])

    def test_a_report_names_every_selected_case(self) -> None:
        plan = VM_SCENARIO_GRAPHS["desktop"].plan(("appearance", "reload"))
        self.assertEqual(runner.selection_subject("desktop", plan),
                         "desktop VM diagnostic cases appearance, reload")
        self.assertEqual(runner.selection_subject("desktop", VM_SCENARIO_GRAPHS["desktop"].plan("reload")),
                         "desktop VM diagnostic case reload")
        self.assertEqual(runner.selection_subject("desktop", VM_SCENARIO_GRAPHS["desktop"].plan()),
                         "desktop VM layer")

    def test_the_harness_collects_every_case_argument(self) -> None:
        import vm_test

        seen = []
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(
                vm_test, "_run_vm_attempt", side_effect=lambda arguments: seen.append(arguments) or 0):
            artifacts = [f"--{name}={directory}/{name}" for name in (
                "compositor", "controller", "desktop", "renderer", "xwayland", "wayland-probe",
                "shutdown-probe", "fault-compositor", "fault-controller", "fault-desktop",
                "fault-renderer")]
            with mock.patch.object(sys, "argv", ["vm_test.py", "--mode", "desktop", "--case", "appearance",
                                                 "--case", "reload", "--keep-going", *artifacts]):
                self.assertEqual(vm_test.main(), 0)
        self.assertEqual(seen[0].case, ["appearance", "reload"])
        self.assertTrue(seen[0].keep_going)


class LayerScriptTests(unittest.TestCase):
    """`scripts/run-vm-layer.sh` hands every case to the harness it starts."""

    @staticmethod
    def write_executable(path: Path, content: str = "#!/bin/sh\n") -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, content)
        path.chmod(0o755)
        return path

    def setUp(self) -> None:
        base = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.production = base / "production"
        self.fault = base / "fault"
        for directory in (self.production, self.fault):
            self.write_executable(directory / "seeddesk-app-catalog")
        self.write_executable(self.production / "Xwayland")
        stubs = base / "bin"
        self.arguments = base / "arguments"
        self.write_executable(
            stubs / "python3",
            f'#!/bin/sh\nprintf "%s\\n" "$@" > "{self.arguments}"\n',  # atomic-write: exempt read after run-vm-layer.sh returned
        )
        self.environment = {**os.environ, "PATH": f"{stubs}:{os.environ.get('PATH', '/usr/bin:/bin')}"}
        self.environment.pop(runtime_snapshots.ENVIRONMENT, None)
        self.environment.pop("SEEDDESK_VM_CASE_CHAIN_KEEP_GOING", None)
        self.environment.pop("VM_KEEP_GOING", None)
        self.published = self.publish()

    def publish(self) -> Path:
        return runtime_snapshots.publish(
            self.production, self.fault, None,
            runtime_snapshots.run_inputs(self.production, self.fault), report=lambda _text: None)

    def passed_application(self, identifier: str) -> Path:
        passed = self.arguments.read_text().split("\n")
        values = [passed[index + 1] for index, word in enumerate(passed) if word == "--application"]
        return Path(next(value for value in values if value.startswith(f"{identifier}=")).split("=", 1)[1])

    def run_layer(self, *selection: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [os.fspath(ROOT / "scripts" / "run-vm-layer.sh"), "--mode", "desktop", *selection,
             "--production-release-directory", os.fspath(self.production),
             "--fault-release-directory", os.fspath(self.fault)],
            env=self.environment, capture_output=True, text=True, timeout=60,
        )

    def run_layer_ok(self, *selection: str) -> subprocess.CompletedProcess:
        completed = self.run_layer(*selection)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        return completed

    def test_every_case_reaches_the_harness_in_the_order_given(self) -> None:
        self.run_layer_ok("--case", "reload", "--case", "appearance")
        passed = self.arguments.read_text().split("\n")
        self.assertEqual(passed[0], "tests/vm/vm_test.py")
        cases = [passed[index + 1] for index, word in enumerate(passed) if word == "--case"]
        self.assertEqual(cases, ["reload", "appearance"])
        self.assertNotIn("--keep-going", passed)

    def test_shared_font_data_needs_no_application_identity_or_fault_twin(self):
        font = self.production / "seeddesk-font-cjk"
        atomic_file.write_bytes(font, b"fixture data bytes")
        font.chmod(0o500)
        self.publish()
        self.run_layer_ok("--case", "reload")
        passed = self.arguments.read_text().splitlines()
        self.assertFalse(any(word.startswith("font-cjk=") for word in passed))
        catalog = self.passed_application("app-catalog")
        self.assertEqual((catalog.parent / font.name).read_bytes(), b"fixture data bytes")

    def test_build_tools_left_in_release_are_not_runtime_applications(self):
        for name in ("seeddesk-theme-check", "seeddesk-fixture-build-tool", "seeddesk-app-fixture"):
            self.write_executable(self.production / name)
        self.publish()
        self.run_layer_ok("--case", "reload")
        catalog = self.passed_application("app-catalog")
        self.assertEqual(self.passed_application("app-fixture").parent, catalog.parent)
        for name in ("seeddesk-theme-check", "seeddesk-fixture-build-tool"):
            self.assertFalse((catalog.parent / name).exists())

    def test_explicit_job_choice_enables_vm_case_keep_going(self):
        self.environment["SEEDDESK_VM_CASE_CHAIN_KEEP_GOING"] = "1"
        self.run_layer_ok("--case", "reload")
        self.assertIn("--keep-going", self.arguments.read_text().splitlines())

    def test_keep_going_reaches_the_harness_only_when_requested(self):
        self.run_layer_ok("--keep-going", "--case", "reload", "--case", "appearance")
        self.assertEqual(self.arguments.read_text().splitlines().count("--keep-going"), 1)
        completed = self.run_layer("--keep-going", "--case", "appearance", "--repeat", "2")
        self.assertEqual(completed.returncode, 2)
        self.assertIn("cannot be combined", completed.stderr)

    def test_the_harness_stages_the_runtime_published_last_never_the_release_directory(self) -> None:
        # A build that rewrites the release directory after publication, as
        # one running in the same checkout does, reaches no run.
        catalog = self.production / "seeddesk-app-catalog"
        replacement = self.write_executable(self.production / ".rebuilt", "#!/bin/sh\nexit 1\n")
        replacement.replace(catalog)
        self.run_layer_ok("--case", "reload")
        staged = self.passed_application("app-catalog")
        self.assertEqual(staged, self.published / "production" / "seeddesk-app-catalog")
        self.assertEqual(staged.read_text(), "#!/bin/sh\n")
        republished = self.publish()
        self.run_layer_ok("--case", "reload")
        self.assertEqual(self.passed_application("app-catalog").parent.parent, republished)

    def test_without_a_published_runtime_the_run_refuses_before_the_harness(self) -> None:
        (self.published.parent / runtime_snapshots.CURRENT).unlink()
        completed = self.run_layer("--case", "reload")
        self.assertEqual(completed.returncode, 1)
        self.assertIn("no finished runtime has been published", completed.stderr)
        self.assertIn("make job ID=build-runtime", completed.stderr)
        self.assertFalse(self.arguments.exists())

    def test_a_case_named_twice_or_a_repetition_of_two_cases_is_refused(self) -> None:
        twice = self.run_layer("--case", "reload", "--case", "reload")
        self.assertEqual(twice.returncode, 2)
        self.assertIn("cannot select case reload twice", twice.stderr)
        repeated = self.run_layer("--case", "reload", "--case", "appearance", "--repeat", "3")
        self.assertEqual(repeated.returncode, 2)
        self.assertIn("repeats exactly one case", repeated.stderr)
        self.assertFalse(self.arguments.exists())

    def test_mutator_seed_helper_is_forwarded_to_the_vm_harness(self) -> None:
        self.run_layer_ok("--case", "reload")
        passed = self.arguments.read_text().splitlines()
        self.assertIn("--mutator-seed", passed)
        value = passed[passed.index("--mutator-seed") + 1]
        self.assertTrue(value.endswith("/production/seeddesk_vm_mutator_seed"), value)


class StandInNoteTests(unittest.TestCase):
    """A failure mentions stand-in payloads exactly when the runtime staged some."""

    def setUp(self) -> None:
        target = Path(self.enterContext(tempfile.TemporaryDirectory())) / "target"
        self.release = target / "release"
        self.release.mkdir(parents=True)
        atomic_file.write_bytes(self.release / "seeddesk", b"compositor")
        self.standin = target / runner.FOCUSED_STANDIN_DIRECTORY / runner.FOCUSED_STANDIN_BINARY
        self.standin.parent.mkdir()
        atomic_file.write_bytes(self.standin, b"refuses to run")
        self.plan = VM_SCENARIO_GRAPHS["desktop"].plan("sshfs")

    def arguments(self, **payloads: bytes) -> argparse.Namespace:
        applications = []
        for identifier, data in payloads.items():
            path = self.release / f"seeddesk-{identifier.replace('_', '-')}"
            atomic_file.write_bytes(path, data)
            applications.append((identifier.replace("_", "-"), path))
        return argparse.Namespace(compositor=self.release / "seeddesk", application=applications)

    def test_a_focused_runtime_names_each_stand_in(self) -> None:
        arguments = self.arguments(app_notepad=b"refuses to run", app_file_explorer=b"the explorer",
                                   app_catalog=b"refuses to run", desktop=b"refuses to run")
        stand_ins = runner.staged_stand_ins(arguments)
        self.assertEqual(stand_ins, ("notepad",))
        note = runner._focused_application_note(self.plan, stand_ins)
        self.assertIn("a stand-in that refuses to run in place of 1 repository application(s): notepad.", note)
        self.assertIn("The selected cases declared file-explorer, notepad, seedterm.", note)

    def test_a_runtime_built_whole_says_nothing_of_stand_ins(self) -> None:
        arguments = self.arguments(app_notepad=b"the editor", app_file_explorer=b"the explorer")
        self.assertEqual(runner.staged_stand_ins(arguments), ())
        self.assertEqual(runner._focused_application_note(self.plan, ()), "")
        self.standin.unlink()
        self.assertEqual(runner.staged_stand_ins(self.arguments(app_notepad=b"refuses to run")), ())

    def staged(self) -> argparse.Namespace:
        catalog = self.release / "seeddesk-app-catalog"
        answer = {"schema": 1, "build_id": "fixture-build", "applications": [
            {"id": identifier, "artifact": f"app-{identifier}", "background": identifier == "stopwatch"}
            for identifier in ("notepad", "calculator", "stopwatch")]}
        atomic_file.write_text(catalog, f"#!/bin/sh\ncat <<'EOF'\n{json.dumps(answer)}\nEOF\n")
        catalog.chmod(0o755)
        arguments = self.arguments(app_notepad=b"the editor", app_calculator=b"the calculator",
                                   app_stopwatch=b"the stopwatch", mutator=b"the mutator")
        arguments.application.append(("app-catalog", catalog))
        arguments.fault_application = list(arguments.application)
        arguments.mode = "desktop"
        return arguments

    def test_every_repository_application_no_case_declared_is_staged_as_the_stand_in(self) -> None:
        arguments = self.staged()
        before = dict(arguments.application)
        with mock.patch.object(runner.app_standin, "ensure_standin", return_value=self.standin) as ensure:
            self.assertEqual(runner.stand_in_undeclared_applications(arguments, self.plan), ("calculator",))
        self.assertEqual(ensure.call_args.args[1:], (self.release.parent, "fixture-build"))
        for option in (arguments.application, arguments.fault_application):
            staged = dict(option)
            self.assertEqual(staged["app-calculator"], self.standin)
            # Declared, started by the session itself, and not a repository application.
            for kept in ("app-notepad", "app-stopwatch", "mutator", "app-catalog"):
                self.assertEqual(staged[kept], before[kept])
        self.assertEqual(runner.staged_stand_ins(arguments), ("calculator",))

    def test_a_selection_that_cannot_say_what_it_uses_keeps_every_application(self) -> None:
        arguments = self.staged()
        before = list(arguments.application)
        undeclared = argparse.Namespace(applications=None)
        with mock.patch.object(runner.app_standin, "ensure_standin") as ensure:
            self.assertEqual(runner.stand_in_undeclared_applications(arguments, undeclared), ())
        ensure.assert_not_called()
        self.assertEqual(arguments.application, before)

    def test_the_stand_in_is_looked_for_where_the_catalog_builds_it(self) -> None:
        import app_catalog

        self.assertEqual(runner.FOCUSED_STANDIN_DIRECTORY, app_catalog.FOCUSED_VM_STANDIN_TARGET)
        self.assertEqual(runner.FOCUSED_STANDIN_BINARY, app_catalog.FOCUSED_VM_STANDIN_BINARY)
        self.assertEqual(f"seeddesk-{runner.BUNDLE_APP_PREFIX}", app_catalog.RELEASE_APP_PREFIX)

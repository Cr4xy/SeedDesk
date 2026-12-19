import unittest

from fake_codex import selection_fixture_message

from vm_acceptance.mutator_selection_fixture_backend import (
    selection_motion_commands, selection_work_delta,
)
from vm_acceptance.pointer import absolute_axis
from vm_acceptance.registry import VM_SCENARIO_GRAPHS
from vm_acceptance.scenario_graph import VmCaseKind


class SelectionDiagnosticTests(unittest.TestCase):
    def test_large_message_stays_whole_inside_the_frontend_projection(self):
        source = selection_fixture_message(0, 20000)
        self.assertEqual(len(source.splitlines()), 20000)
        self.assertLess(len(source.encode()), 256 * 1024)
        self.assertTrue(source.splitlines()[-1].endswith("alpha beta gamma delta."))

    def test_selection_is_only_an_explicit_diagnostic(self):
        graph = VM_SCENARIO_GRAPHS["mutator"]
        self.assertNotIn("selection-drag", graph.plan().case_ids)
        plan = graph.plan("selection-drag")
        self.assertEqual(plan.case_ids, ("guest-preflight", "selection-drag"))
        self.assertEqual(plan.cases[-1].kind, VmCaseKind.STRESS)

    def test_sweep_stays_in_the_bubble_and_ends_away_from_its_anchor(self):
        commands = selection_motion_commands((350, 220), (550, 620), (100, 20, 1920, 1080))
        self.assertEqual(len(commands), 1000)
        points = [tuple(event["data"]["value"] for event in args["events"])
                  for _, args in commands]
        first = (absolute_axis(250, 1920), absolute_axis(200, 1080))
        last = (absolute_axis(450, 1920), absolute_axis(600, 1080))
        self.assertEqual(points[-1], last)
        self.assertIn(first, points)
        self.assertTrue(all(first[0] <= x <= last[0] and first[1] <= y <= last[1]
                            for x, y in points))

    @staticmethod
    def snapshot(sequence, count, total):
        return {"run_id": "session", "sequence": sequence, "session": {
            "application_work": {f"mutator.{phase}": {
                "count": count, "total_ms": total, "max_ms": 900,
            } for phase in ("event", "layout", "paint", "present")},
        }}

    def test_historical_work_and_maximum_do_not_enter_the_drag_measurement(self):
        result = selection_work_delta(self.snapshot(10, 200, 1200), self.snapshot(15, 210, 1220))
        self.assertEqual(result["paint"], {"count": 10, "total_ms": 20, "mean_ms": 2})
        self.assertIsNone(selection_work_delta(self.snapshot(10, 200, 1200),
                                             self.snapshot(15, 200, 1200))["paint"]["mean_ms"])

    def test_restarts_resets_and_reversed_samples_are_refused(self):
        before = self.snapshot(10, 200, 1200)
        restart = self.snapshot(15, 210, 1220)
        restart["run_id"] = "other-session"
        for after in (restart, self.snapshot(9, 210, 1220), self.snapshot(15, 199, 1220),
                      self.snapshot(15, 210, 1100)):
            with self.subTest(after=after), self.assertRaises(ValueError):
                selection_work_delta(before, after)

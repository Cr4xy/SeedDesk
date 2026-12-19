"""Guards scripts/launch_focus_check.py (run by make tree-check), preventing 450s hangs like
vm-desktop-sshfs-recovery when a window arrived ~20s late (past FOREGROUND_LAUNCH_MICROS) without
focus. Launch waits must not demand focus; a declared step grants it afterward.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import launch_focus_check as check  # noqa: E402

PATH = "tests/vm/vm_acceptance/fixture_backend.py"


class ALaunchWaitNeverDemandsTheKeyboard(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = check
    default_path = PATH
    split_finding = False
    scanned_cases = [
        (["scripts/tool.py", "tests/vm/test_ui_outcomes.py", "README.md"], []),
        (["tests/vm/vm_acceptance/x.py", "tools/y/z.py"], ["tests/vm/vm_acceptance/x.py", "tools/y/z.py"]),
    ]
    unreadable_samples = (b"def broken(:\n    NewApplication('x', focused=True)\n",)
    unreadable_expected = (f"{PATH}: cannot be read (SyntaxError)",)

    def test_a_launch_outcome_demanding_the_keyboard_is_refused(self):
        self.assertEqual(self.found('''
            result = executor.perform(Press(control), NewApplication("seedterm", focused=True), deadline=bound)
            other = ui_outcomes.NewApplication(application, focused=require_window, require_window=require_window)
        '''), [f"{PATH}:2: a launch outcome demands the keyboard (NewApplication(..., focused=...))",
               f"{PATH}:3: a launch outcome demands the keyboard (NewApplication(..., focused=...))"])

    def test_a_launch_watch_demanding_the_keyboard_is_refused(self):
        self.assertEqual(self.found('''
            terminal = WindowRef(watch.await_instance(deadline=bound, focused=True))
            other = watch.await_instance(deadline=bound, require_window=True, focused=False)
        '''), [f"{PATH}:2: a launch watch demands the keyboard (await_instance(..., focused=...))",
               f"{PATH}:3: a launch watch demands the keyboard (await_instance(..., focused=...))"])

    def test_a_wait_over_launch_candidates_demanding_the_keyboard_is_refused(self):
        self.assertEqual(self.found('''
            asking = await_condition(
                lambda: observer.candidates(observer.read(bound), "file-explorer", excluding=open_before),
                lambda found: len(found) == 1 and found[0].focused,
                boundary="the question", seconds=bound.remaining, interval=0.2)[0]

            def newly_mapped():
                candidates = observer.candidates(observer.read(deadline), "mutator", excluding=excluded)
                return candidates[0] if candidates else None

            opened = await_condition(newly_mapped, lambda value: value is not None and value.focused,
                                     boundary="the new Mutator", seconds=deadline.remaining)

            def ready(snapshot):
                found = self._applications.candidates(snapshot, "mutator", excluding=excluded)
                return len(found) == 1 and found[0].focused

            snapshot = await_condition(lambda: self._applications.read(deadline), ready,
                                       boundary="the survivor", seconds=deadline.remaining, interval=0.1)
        '''), [f"{PATH}:2: a launch wait demands the keyboard (.focused over launch candidates)",
               f"{PATH}:11: a launch wait demands the keyboard (.focused over launch candidates)",
               f"{PATH}:18: a launch wait demands the keyboard (.focused over launch candidates)"])

    def test_a_candidates_wait_with_its_functions_passed_by_keyword_is_refused(self):
        self.assertEqual(self.found('''
            asking = await_condition(
                observe=lambda: observer.candidates(observer.read(bound), "file-explorer"),
                accepts=lambda found: len(found) == 1 and found[0].focused,
                boundary="the question", seconds=bound.remaining)
        '''), [f"{PATH}:2: a launch wait demands the keyboard (.focused over launch candidates)"])

    def test_waiting_for_the_window_and_then_giving_the_keyboard_is_accepted(self):
        self.assertEqual(self.found('''
            result = executor.perform(Press(control), NewApplication("seedterm"), deadline=bound)
            instance = watch.await_instance(deadline=bound, require_window=True)
            executor.ensure(GiveKeyboard(window), WindowState(window, mapped=True, focused=True), deadline=bound)
            context.ui.ensure(Press(row), ControlFlags(row, selected=True, focused=True), deadline=bound)
            found = await_condition(lambda: observer.candidates(observer.read(bound), "notepad"),
                                    lambda found: len(found) == 1, boundary="the window", seconds=bound.remaining)
            held = await_condition(lambda: observer.refresh(instance, bound),
                                   lambda current: current is not None and current.focused,
                                   boundary="the hand-over", seconds=bound.remaining)
        '''), [])

    def test_unit_tests_are_not_checked_by_findings(self):
        source = 'spec = NewApplication("fixture", focused=True)\n'
        self.assertEqual(self.found(source, "tests/vm/test_ui_outcomes.py"), [])


if __name__ == "__main__":
    unittest.main()

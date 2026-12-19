"""Tests scripts/widget_pick_check.py (run in every gate via make tree-check) and holds the repo to
it: vm-desktop-removable-media (item 45) lost its failure reason in "cancelled", so "finished"
requires "cancelled", "error", and a caller bound.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import TreeCheckContractMixin
import widget_pick_check as check  # noqa: E402

PATH = "tests/vm/vm_acceptance/fixture.py"


def _lines(source: str, path: str = PATH, *, pick: bool = True) -> list[str]:
    """What the rule finds in `source`. Its examples name the refused forms as `<RECORD>` and `<PICK>`, so that this
    module, which the rule reads too, holds none of them itself. `pick` places the pick's own state directory at the
    end of the example, as the module that starts the pick names it."""
    source = textwrap.dedent(source).replace("<RECORD>", "finished").replace("<PICK>", "--widget-pick")
    if pick:
        source += '\nSTATE = "/run/user/1000/seeddesk-vm-inventory-pick"\n'
    return [finding for finding, _rule in check.findings(path, source.encode())]


def _unread(line: int, missing: str = "cancelled") -> str:
    return f"{PATH}:{line}: reads a pick's finished record without its {missing} record"


def _unbounded(line: int) -> str:
    return f"{PATH}:{line}: starts a widget pick without passing the caller's bound (--timeout-seconds)"


class AFinishedPickIsReadWithItsReason(TreeCheckContractMixin, unittest.TestCase):
    check_module = check

    def test_the_met_case_is_refused(self):
        # vm_acceptance.interactive before its repair: `error` read, `cancelled` never.
        self.assertEqual(_lines('''
            def require_running_picker():
                if guest.ssh(f"test -f {state}/finished", check=False).returncode == 0:
                    reason = guest.ssh(f"head -c 512 {state}/error 2>/dev/null", check=False).stdout.strip()
                    raise RuntimeError("the point picker ended before acquiring input")
        '''), [_unread(3)])

    def test_a_wait_for_the_finished_record_alone_is_refused(self):
        self.assertEqual(_lines('''
            def confirm():
                wait_for_guest_path(guest, f"{state}/finished", present=True, seconds=5)
                wait_for_guest_path(guest, "/run/user/1000/pick/<RECORD>", present=True, seconds=5)
        '''), [_unread(3, "cancelled and error")])

    def test_the_three_records_named_together_are_accepted(self):
        self.assertEqual(_lines('''
            def pick_markers(state):
                return PickMarkers(f"{state}/finished", f"{state}/cancelled", f"{state}/error")

            def confirm(markers):
                wait_for_guest_path(guest, markers.finished, present=True, seconds=5)
        '''), [])

    def test_unrelated_names_and_docstrings_are_not_records(self):
        self.assertEqual(_lines('''
            def plan():
                """Wait for {state}/<RECORD> as /run/x/<RECORD> says."""
                entities = ["job/finished", "environment/finished-1", "/finished"]
                return "finished" in entities
        '''), [])

    def test_each_function_answers_for_its_own_records(self):
        self.assertEqual(_lines('''
            def complete(state):
                return f"{state}/finished", f"{state}/cancelled", f"{state}/error"

            def partial(state):
                def inner():
                    return f"{state}/cancelled", f"{state}/error"
                return f"{state}/finished"
        '''), [_unread(8, "cancelled and error")])


class OnlyThePicksRecordsAreJudged(unittest.TestCase):
    def test_another_probe_s_finished_record_is_not_the_pick_s(self):
        # REVIEW 120, DY.5: a probe of another kind may honestly have a
        # finished marker and nothing beside it.
        self.assertEqual(_lines('''
            def await_capture():
                wait_for_guest_path(guest, f"{state}/<RECORD>", present=True, seconds=5)
        ''', pick=False), [])


class APickLivesAsLongAsItsCaller(unittest.TestCase):
    def test_a_probe_started_without_the_caller_s_bound_is_refused(self):
        self.assertEqual(_lines('''
            guest.ssh(f"{environment} setsid /opt/seeddesk/seeddesk-wayland-probe "
                      f"<PICK> --state-directory {state} </dev/null &")
        '''), [_unbounded(2)])

    def test_the_caller_s_bound_is_accepted_and_a_mere_mention_is_not_a_start(self):
        self.assertEqual(_lines('''
            guest.ssh(f"{environment} setsid /opt/seeddesk/seeddesk-wayland-probe "
                      f"--widget-pick --state-directory {state} --timeout-seconds {seconds} &")
            launches = [command for command in commands if "--widget-pick" in command]
        '''), [])


if __name__ == "__main__":
    unittest.main()

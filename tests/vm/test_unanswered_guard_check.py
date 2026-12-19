"""
Tests scripts/unanswered_guard_check.py (run by make tree-check), which forbids type tests outside
AllOf and ControlRef in _unanswered_providers / _provider_unanswered.
Omitting condition kinds caused loaded-machine VM failures (e.g., desktop.transfer-devices Import
press) when apps missed the inventory window and needed retries.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import unanswered_guard_check  # noqa: E402
from unanswered_guard_check import MOVED, RULE, findings  # noqa: E402

PATH = "tests/vm/vm_acceptance/operation_executor.py"


class TheCheckerFindsKindsOfConditionInTheSilentProviderDecision(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = unanswered_guard_check
    default_path = PATH
    scanned_cases = [(["tests/vm/vm_acceptance/ui_outcomes.py", PATH, "tests/vm/test_operation_executor.py"], [PATH])]
    unreadable_samples = (b"def broken(:\n", b"\xff")

    def test_the_list_of_kinds_that_failed_the_gate_is_refused(self):
        self.assertEqual(self.found('''
            class OperationExecutor:
                def _unanswered_providers(self, guard, observation):
                    for atom in atoms:
                        if (value.proves_not_satisfied or type(atom) not in (ControlFlags, FieldValue, TextSelection, ModalState)
                                or type(atom.target) is not ControlRef):
                            return ()
            '''), ['if (value.proves_not_satisfied or type(atom) not in (ControlFlags, FieldValue, TextSelection, ModalState)'])

    def test_every_way_of_naming_a_kind_is_refused(self):
        self.assertEqual(self.found('''
            class OperationExecutor:
                def _unanswered_providers(self, guard, observation):
                    if type(atom) is ResourceIdentity:
                        return ()
                    if isinstance(atom, (LocationState, ui_outcomes.ModalState)):
                        return ()
                    if ControlFlags == type(atom):
                        return ()
                def _provider_unanswered(self, guard, observation):
                    return type(guard) in {FieldValue} and bool(self._unanswered_providers(guard, observation))
            '''), ['if type(atom) is ResourceIdentity:', 'if isinstance(atom, (LocationState, ui_outcomes.ModalState)):',
                   'if ControlFlags == type(atom):',
                   'return type(guard) in {FieldValue} and bool(self._unanswered_providers(guard, observation))'])

    def test_walking_a_conjunction_and_reading_a_control_pass(self):
        self.assertEqual(self.found('''
            class OperationExecutor:
                def _provider_unanswered(self, guard, observation):
                    return bool(self._unanswered_providers(guard, observation))
                def _unanswered_providers(self, guard, observation):
                    atoms = [guard]
                    while atoms:
                        atom = atoms.pop()
                        if type(atom) is AllOf:
                            atoms.extend(atom.outcomes)
                            continue
                        if value.status is EvaluationStatus.SATISFIED:
                            continue
                        target = getattr(atom, "target", None)
                        if value.proves_not_satisfied or type(target) is not ControlRef:
                            return ()
                    return tuple(providers)
            '''), [])

    def test_kinds_named_elsewhere_in_the_executor_are_not_this_rules(self):
        self.assertEqual(self.found('''
            def _structural(spec):
                return type(spec) in (ControlFlags, ModalState)
            class OperationExecutor:
                def _guard_may_settle(self, guard, observation):
                    return type(guard) is ControlFlags
                def _unanswered_providers(self, guard, observation):
                    return ()
            '''), [])

    def test_a_decision_that_moved_is_a_finding(self):
        found = self.raw_findings('''
            class OperationExecutor:
                def _provider_unanswered(self, guard, observation):
                    return False
            ''')
        self.assertEqual(found, [(f"{PATH}: defines no _unanswered_providers", MOVED)])

    def test_non_utf8_wording_and_rule_text(self):
        self.assertEqual(findings(PATH, b"\xff"), [(f"{PATH}: is not UTF-8 text (invalid start byte)",
                                                    "its silent-provider decision cannot be checked")])
        self.assertIn("never by the kind of condition", RULE)


if __name__ == "__main__":
    unittest.main()

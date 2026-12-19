"""Tests scripts/idle_clock_check.py (run by make tree-check): vm-desktop-removable-media (item 45)
failed when the desktop locked after 5 quiet minutes, so VM launches must disable every declared
idle deadline and harness code must not enable one.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import TreeCheckContractMixin
import idle_clock_check as check  # noqa: E402

POWER = b"""
pub(super) struct PowerPreferences {
    pub blank_ac_seconds: u64,
    pub blank_battery_seconds: u64,
    pub off_ac_seconds: u64,
    pub manage_lid: bool,
}
"""
STATE = b"""
pub(super) struct PersistentState {
    #[serde(default)]
    pub(super) lock_after_seconds: LockAfterSeconds,
    pub(super) hidden_bars: BTreeSet<String>,
    #[serde(
        default,
        skip_serializing_if = "TouchpadGesturePreferences::is_default"
    )]
    pub(super) touchpad_gestures: TouchpadGesturePreferences,
    #[serde(flatten)]
    pub(super) carried: BTreeMap<String, serde_json::Value>,
}
"""
LAUNCH = '''
IDLE_POWER = ("blank_ac_seconds", "blank_battery_seconds", "off_ac_seconds")
REQUIRED_GENERATION = {"hidden_bars": []}
PROGRAM = """g['lock_after_seconds']=0"""
'''


def _findings(path: str, source: str, power: bytes = POWER, state: bytes = STATE) -> list[str]:
    settled = check.settle({check.POWER: power, check.STATE: state})
    return [finding for finding, _rule in check.findings(path, textwrap.dedent(source).encode(), **settled)]


class TheProductsDeadlinesAreAllTurnedOff(TreeCheckContractMixin, unittest.TestCase):
    check_module = check

    def test_the_settled_deadlines_are_the_products_seconds_fields(self):
        self.assertEqual(check.settle({check.POWER: POWER, check.STATE: STATE}),
                         {"power": frozenset({"blank_ac_seconds", "blank_battery_seconds", "off_ac_seconds"}),
                          "lock": True, "required": frozenset({"hidden_bars"})})

    def test_a_launch_that_turns_every_deadline_off_is_accepted(self):
        self.assertEqual(_findings(check.LAUNCH, LAUNCH), [])

    def test_a_deadline_the_product_adds_is_refused_until_launches_turn_it_off(self):
        power = POWER.replace(b"    pub manage_lid", b"    pub dim_ac_seconds: u64,\n    pub manage_lid")
        self.assertEqual(_findings(check.LAUNCH, LAUNCH, power=power), [
            f"{check.LAUNCH}:2: leaves the product's dim_ac_seconds out of IDLE_POWER, so launches keep that deadline"])

    def test_a_launch_that_keeps_the_session_lock_is_refused(self):
        self.assertEqual(_findings(check.LAUNCH, 'IDLE_POWER = ("blank_ac_seconds", "blank_battery_seconds", '
                                                 '"off_ac_seconds")\nREQUIRED_GENERATION = {"hidden_bars": []}\n'), [
            f"{check.LAUNCH}:1: has no launch preparation setting lock_after_seconds to zero, so launches keep "
            "the session lock"])

    def test_a_fresh_store_the_desktop_would_refuse_is_refused(self):
        # REVIEW 120, DY.1: a launch on a removed store wrote a generation
        # without hidden_bars, a field PersistentState requires, and the
        # desktop refused it. The seed is held to the product's declaration.
        state = STATE.replace(b"    pub(super) hidden_bars: BTreeSet<String>,\n",
                              b"    pub(super) hidden_bars: BTreeSet<String>,\n    pub(super) pinned: Vec<String>,\n")
        self.assertEqual(_findings(check.LAUNCH, LAUNCH, state=state), [
            f"{check.LAUNCH}:3: leaves the product's required pinned out of REQUIRED_GENERATION, so a launch on "
            "a removed store writes a generation the desktop refuses"])
        self.assertEqual(_findings(check.LAUNCH, LAUNCH.replace('REQUIRED_GENERATION = {"hidden_bars": []}\n', "")), [
            f"{check.LAUNCH}:1: declares no REQUIRED_GENERATION, so a launch on a removed store writes a generation "
            "the desktop refuses"])

    def test_only_a_serde_default_makes_a_field_optional(self):
        # A field whose attribute only names a function called is_default is
        # still required; `default` itself and `flatten` are what make it not.
        state = STATE.replace(b"    pub(super) hidden_bars: BTreeSet<String>,\n", (
            b"    pub(super) hidden_bars: BTreeSet<String>,\n"
            b"    #[serde(skip_serializing_if = \"Vec::is_empty\")]\n    pub(super) pinned: Vec<String>,\n"
            b"    #[serde(skip_serializing_if = \"Gestures::is_default\")]\n    pub(super) gestures: Gestures,\n"
            b"    #[serde(default = \"seven\")]\n    pub(super) dwell: u8,\n"))
        self.assertEqual(check.settle({check.POWER: POWER, check.STATE: state})["required"],
                         frozenset({"hidden_bars", "pinned", "gestures"}))

    def test_an_unreadable_product_declaration_is_said_rather_than_passed(self):
        self.assertEqual(_findings(check.LAUNCH, LAUNCH, power=b""), [
            f"{check.LAUNCH}:1: cannot be checked: the product's PowerPreferences in {check.POWER} declares no "
            "*_seconds field"])


class HarnessCodeNeverTurnsTheClockOn(unittest.TestCase):
    PATH = "tests/vm/vm_acceptance/fixture_backend.py"

    def test_a_deadline_set_to_a_number_is_refused(self):
        self.assertEqual(_findings(self.PATH, '''
            GENERATION = {"hidden_bars": [], "lock_after_seconds": 300,
                          "power": {"blank_battery_seconds": 0, "off_ac_seconds": 60}}
        '''), [f"{self.PATH}:2: turns the desktop's idle clock on (lock_after_seconds: 300)",
               f"{self.PATH}:3: turns the desktop's idle clock on (off_ac_seconds: 60)"])

    def test_zero_and_unit_tests_scratch_stores_are_accepted(self):
        self.assertEqual(_findings(self.PATH, 'GENERATION = {"lock_after_seconds": 0}\n'), [])
        self.assertEqual(_findings("tests/vm/test_fixture.py", 'KEPT = {"lock_after_seconds": 600}\n'), [])


if __name__ == "__main__":
    unittest.main()

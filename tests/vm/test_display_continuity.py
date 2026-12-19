"""
Tests display continuity across background launch completion.
Drives `display_configuration_fixture_backend`'s canonical window-identity and layout/store snapshot
derivations directly.
"""

import copy
import unittest

from vm_acceptance.display_configuration_fixture_backend import (
    output_record, stored_display, window_identities_of,
)
from vm_acceptance.reload_refusal import (
    RefusedAttempt, io_stall_microseconds, repeat_starved_refusals,
)


class DisplayContinuityTests(unittest.TestCase):
    def observation(self):
        return {
            "session_id": "display-session",
            "windows_complete": True,
            "launches_complete": True,
            "windows": [{"id": 1, "application_id": "seedterm", "launch_serial": 6}],
            "launches": [
                {"serial": 6, "application_id": "seedterm", "process": {"pid": 4172, "start_ticks": 11300}},
                {"serial": 7, "application_id": "desktop-autostart", "process": {"pid": 4194, "start_ticks": 11317}},
            ],
        }

    def identities(self, observation):
        return window_identities_of(observation)

    def test_background_startup_can_finish_without_replacing_a_window(self):
        before = self.observation()
        after = copy.deepcopy(before)
        after["launches"].pop()
        self.assertEqual(self.identities(before), self.identities(after))
        # A new windowless background launch is equally independent of the
        # window/process continuity contract.
        after["launches"].append({"serial": 8, "application_id": "service", "process": None})
        self.assertEqual(self.identities(before), self.identities(after))

    def test_window_owner_process_and_session_changes_still_fail(self):
        before = self.observation()
        expected = self.identities(before)
        for field, value in (("id", 2), ("application_id", "replacement"), ("launch_serial", 7)):
            after = copy.deepcopy(before)
            after["windows"][0][field] = value
            with self.subTest(field=field):
                self.assertNotEqual(expected, self.identities(after))
        for field, value in (("pid", 5000), ("start_ticks", 12000)):
            after = copy.deepcopy(before)
            after["launches"][0]["process"][field] = value
            with self.subTest(field=field):
                self.assertNotEqual(expected, self.identities(after))
        after = copy.deepcopy(before)
        after["session_id"] = "replacement-session"
        self.assertNotEqual(expected, self.identities(after))

    def test_missing_or_incomplete_owner_evidence_cannot_pass(self):
        for field in ("windows_complete", "launches_complete"):
            observation = self.observation()
            observation[field] = False
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, "could not observe every"):
                self.identities(observation)
        observation = self.observation()
        observation["launches"].pop(0)
        with self.assertRaisesRegex(RuntimeError, "no observed owning launch"):
            self.identities(observation)


class DisplaySnapshotDerivationTests(unittest.TestCase):

    def test_output_records_compare_by_their_complete_advertised_record(self):
        landscape = {"name": "DP-1", "snapshot": [0, 0, 1920, 1080],
                     "guest_rectangle": {"width": 1920, "height": 1080},
                     "mode": {"refresh_mhz": 60000}, "scale_percent": 100, "mirror_of": None}
        first = output_record(landscape)
        self.assertEqual((first.guest_width, first.guest_height), (1920, 1080))
        self.assertEqual((first.refresh_mhz, first.scale_percent), (60000, 100))
        self.assertIsNone(first.mirror_of)
        turned = dict(landscape, snapshot=[0, 0, 1080, 1920],
                      guest_rectangle={"width": 1080, "height": 1920})
        self.assertNotEqual(first, output_record(turned))
        self.assertNotEqual(first.snapshot, output_record(turned).snapshot)
        # An identical record compares equal, so a restored layout is detected.
        self.assertEqual(first, output_record(dict(landscape)))

    def test_stored_display_exposes_independent_projector_settings(self):
        source = stored_display({"name": "DP-1", "orientation": "landscape", "mirror_of": None,
                                 "mode": {"refresh_mhz": 60000}, "scale_percent": 100})
        projector = stored_display({"name": "HDMI-1", "orientation": "landscape", "mirror_of": "DP-1",
                                    "mode": {"refresh_mhz": 50000}, "scale_percent": 150})
        self.assertEqual(projector.mirror_of, source.name)
        self.assertNotEqual(projector.mode_raw, source.mode_raw)
        self.assertNotEqual(projector.refresh_mhz, source.refresh_mhz)
        self.assertNotEqual(projector.scale_percent, source.scale_percent)


# What the broker's controller printed when a gate running 22 guests starved
# the display-configuration guest's disk: the recovery worker took twelve
# seconds to start, and the broker's ten seconds of silence ran out first.
_STARVED_HELLO = ("SeedDesk controller failed: broker rejected preview activation: "
                  "desktop generation response read timed out; the pipe holds 0 of 1048576 bytes")


def _pressure(total):
    return (f"some avg10=44.09 avg60=49.21 avg300=41.01 total={total}\n"
            f"full avg10=38.92 avg60=41.90 avg300=34.87 total={total // 2}\n")


class ReloadRefusalTests(unittest.TestCase):
    """A reload refused by a starved guest is repeated; any other one is not."""

    def test_the_pressure_reading_is_the_kernels_some_total(self):
        self.assertEqual(io_stall_microseconds(_pressure(8231843375)), 8231843375)
        self.assertIsNone(io_stall_microseconds("full avg10=0.00 total=5\n"))
        self.assertIsNone(io_stall_microseconds(""))

    def test_only_a_reload_clock_on_a_stalled_guest_counts_as_starved(self):
        snapshot = 'copy generation entry "app-paint" exceeded the generation snapshot deadline'
        self.assertTrue(RefusedAttempt(snapshot, 0, 20_000_000).starved)
        self.assertTrue(RefusedAttempt(_STARVED_HELLO, 0, 1_000_000).starved)
        # The same clock on a guest that barely waited on its disk is the
        # candidate's own slowness.
        quiet = RefusedAttempt(_STARVED_HELLO, 0, 200_000)
        self.assertFalse(quiet.starved)
        self.assertIn("the candidate itself was slow", quiet.failure("the activation"))
        unknown = RefusedAttempt(_STARVED_HELLO, None, 5_000_000)
        self.assertFalse(unknown.starved)
        self.assertIn("could not report its I/O pressure", unknown.failure("the activation"))
        # A refusal that names no clock is never repeated, however starved.
        other = RefusedAttempt("desktop generation rejected state migration: bad", 0, 60_000_000)
        self.assertFalse(other.starved)
        self.assertEqual(other.failure("the activation"),
                         "the activation was refused: desktop generation rejected state migration: bad")

    def test_repetition_stops_at_the_operation_deadline(self):
        stalls = iter(range(0, 10**12, 5_000_000))
        checks = []

        def check_deadline():
            checks.append(1)
            if len(checks) > 3:
                raise TimeoutError("operation deadline")

        with self.assertRaises(TimeoutError):
            repeat_starved_refusals(lambda: _STARVED_HELLO, lambda: next(stalls), check_deadline, "it")
        self.assertEqual(len(checks), 4)

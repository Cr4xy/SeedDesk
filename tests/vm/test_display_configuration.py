"""Controlled delays and stale witnesses for the retained physical display case."""
from __future__ import annotations

import base64
import copy
import io
import json
import os
from pathlib import Path
import shlex
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from vm_acceptance.display_configuration_fixture_backend import (
    GuestDisplayConfigurationFixtures as Fixtures, _BACKUP_STORE, _READ_CRTCS, stored_display,
)
from vm_acceptance.display_configuration_experiments import bind_display_configuration_experiments
from vm_acceptance.display_configuration_fixtures import (
    DisplayConfigurationExperiment, PortraitTouch, StoredState,
)
from vm_acceptance.display_configuration_observations import (
    Confirmation, SettingsPanel, first_modeset_precedes_injected_failure, fresh_touch_down,
    matching_touch_release, touch_baseline,
    current_color_frame, display_pci_addresses, require_color_custody,
)
from vm_acceptance.display_color_reference import expected_pixel, monitor_profiles
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
import atomic_file


def display_fixtures(guest=None):
    """
    Builds `Fixtures` through its real constructor over a minimal guest (`observation_authority`
    only, no bridge/observations/adapter).
    Avoids `__new__`, which `scripts/bypassed_constructor_check.py` forbids because it leaves
    attributes uninitialized.
    """
    guest = SimpleNamespace() if guest is None else guest
    guest.observation_authority = ObservationAuthority()
    return Fixtures(guest, None, None, None)


class SdrEvidenceTests(unittest.TestCase):
    def test_absent_old_foreign_and_unapplied_cursor_frames_cannot_pass(self):
        frame = SimpleNamespace(kind="scanout", state_revision=30, device=1, connector=2,
            crtc=3, submission=11, pointer=(70, 70), generation_motion_pending=False)
        target = dict(state_revision=30, baseline=(1, 2, 3, 10), pointer=(70, 70))
        self.assertTrue(current_color_frame(frame, **target))
        self.assertFalse(current_color_frame(None, **target))
        for changed in ({"kind": "readback"}, {"state_revision": 29}, {"submission": 10},
                        {"device": 9}, {"connector": 9}, {"crtc": 9},
                        {"pointer": (60, 70)}, {"pointer": ()}, {"pointer": (70, float("nan"))},
                        {"generation_motion_pending": True}):
            with self.subTest(changed=changed):
                self.assertFalse(current_color_frame(SimpleNamespace(**(vars(frame) | changed)), **target))

    def test_clock_updates_and_output_reordering_cannot_replace_custody(self):
        before = {"session_id": "session", "windows_complete": True,
            "windows": [{"id": 7, "application_id": "desktop-entry", "launch_serial": 2,
                "client_process": {"pid": 3, "start_ticks": 4}, "mapped": True, "shown": True,
                "geometry": {"x": 200, "y": 200, "width": 360, "height": 260}}],
            "outputs": [{"name": name, "geometry": {"x": 0, "y": 0, "width": 800, "height": 600},
                "scale_percent": 100, "rendering": {"incarnation": index+1}}
                for index, name in enumerate(("A", "B"))]}
        unrelated = copy.deepcopy(before)
        unrelated.update(sequence=999, scene_revision=999)
        unrelated["outputs"].reverse()
        require_color_custody(before, unrelated)
        for change in (lambda v: v.update(session_id="foreign"), lambda v: v.update(session_id=None),
                       lambda v: v["outputs"][0]["rendering"].update(incarnation=9),
                       lambda v: v["outputs"][0].update(name="foreign"),
                       lambda v: v["windows"][0]["client_process"].update(start_ticks=5),
                       lambda v: v["windows"][0]["geometry"].update(x=100),
                       lambda v: v.update(windows_complete=False)):
            value = copy.deepcopy(before)
            change(value)
            with self.assertRaises(StaleObservation):
                require_color_custody(before, value)

    def test_pci_identity_is_explicit_and_missing_or_aliased_devices_refuse(self):
        text = ('  Bus  0, device  5, function 0:\n    id "display1"\n'
                '  Bus  0, device  3, function 0:\n    id "display0"\n')
        self.assertEqual(display_pci_addresses(text),
                         {"display0": "0000:00:03.0", "display1": "0000:00:05.0"})
        for invalid in (text.replace('    id "display0"', ''),
                        text.replace('device  3', 'device  5'),
                        text + '    id "display0"\n'):
            with self.assertRaises(StaleObservation):
                display_pci_addresses(invalid)


class DisplayColorReferenceTests(unittest.TestCase):
    def test_untinted_unprofiled_srgb_preserves_all_byte_codes(self):
        for value in range(256):
            rgb = (value, 255 - value, value // 2)
            self.assertEqual(expected_pixel(rgb), rgb)

    def test_black_and_white_establish_separate_once_only_calibration(self):
        first, second = monitor_profiles()
        for profile in (first, second):
            self.assertEqual(expected_pixel((0, 0, 0), profile=profile), (0, 0, 0))
        self.assertEqual(expected_pixel((255, 255, 255), profile=first), (255, 241, 255))
        self.assertEqual(expected_pixel((255, 255, 255), profile=second), (233, 255, 210))
        # sRGB EOTF(.50196) is .21586, whose square root is .46461.
        # The green calibration's 62000/65535 scale follows that device TRC.
        self.assertEqual(expected_pixel((128, 128, 128), profile=first), (118, 112, 118))

    def test_distinct_gamuts_and_white_adjustment_have_static_pixel_references(self):
        first, second = monitor_profiles()
        self.assertEqual(expected_pixel((211, 174, 42), profile=first), (206, 157, 39))
        self.assertEqual(expected_pixel((211, 174, 42), profile=second), (184, 166, 58))
        # Night Light fits adapted reference white into SDR with one common
        # light multiplier, preserving warmth before destination gamut mapping.
        self.assertEqual(expected_pixel((255, 255, 255), night_light=True), (255, 211, 165))
        self.assertEqual(expected_pixel((255, 255, 255), profile=first, night_light=True),
                         (255, 195, 157))
        self.assertEqual(expected_pixel((255, 255, 255), profile=second, night_light=True),
                         (223, 206, 144))

    def test_profiles_are_original_bounded_aligned_icc_with_different_content(self):
        first, second = monitor_profiles()
        self.assertNotEqual(first.fingerprint, second.fingerprint)
        for profile in (first, second):
            self.assertLess(len(profile.icc), 1024)
            self.assertEqual(struct.unpack_from(">I", profile.icc)[0], len(profile.icc))
            self.assertEqual(profile.icc[12:24], b"mntrRGB XYZ ")
            count = struct.unpack_from(">I", profile.icc, 128)[0]
            signatures = set()
            previous_end = 132 + count * 12
            for entry in range(count):
                signature, offset, size = struct.unpack_from(">4sII", profile.icc, 132 + entry * 12)
                self.assertNotIn(signature, signatures)
                signatures.add(signature)
                self.assertEqual(offset % 4, 0)
                self.assertGreaterEqual(offset, previous_end)
                previous_end = offset + size
                self.assertLessEqual(previous_end, len(profile.icc))
            self.assertTrue({b"wtpt", b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC",
                             b"bTRC", b"vcgt"} <= signatures)

    def test_ambiguous_pixel_inputs_cannot_produce_an_expected_color(self):
        for rgb in ((True, 0, 0), (-1, 0, 0), (256, 0, 0), (1.0, 2, 3), (0, 0)):
            with self.subTest(rgb=rgb), self.assertRaises(ValueError):
                expected_pixel(rgb)
        with self.assertRaises(ValueError):
            expected_pixel((1, 2, 3), night_light=1)


def inventory(state="pending", *, modal=True):
    return {"session_id": "session", "desktop_build_id": "desktop", "sources": [{
        "application_id": "seeddesk-desktop", "build_id": "desktop", "status": "complete",
        "nodes_complete": True, "nodes": [
            {"role": "output", "control_id": "output:A", "value": {
                "kind": "scope", "complete": True,
                "modal": {"identity": "display:7", "title": "Display confirmation"} if modal else None,
                "work": {"identity": "7", "state": state}}},
            {"role": "dialog", "label": "Display confirmation", "control_id": "display:7:output:A", "parent": 0},
            {"role": "button", "label": "Keep", "parent": 1,
             "interaction": {"enabled": True, "supports_press": True}},
        ]}]}


class ManualClock:
    def __init__(self):
        self.time = 0.0

    def monotonic(self):
        return self.time

    def sleep(self, seconds):
        self.time += seconds


class DisplayConfirmationWitnessTests(unittest.TestCase):
    def test_delayed_same_work_requires_success_and_modal_retirement(self):
        pending = Confirmation.pending(inventory())
        self.assertIsNotNone(pending.button(inventory(), "Keep"))
        observations = iter([inventory(), inventory(), inventory("succeeded"), inventory("succeeded", modal=False)])
        clock = ManualClock()
        seen = []

        def sample():
            value = next(observations)
            seen.append(value)
            return True if pending.completed(value, kept=True) else None

        self.assertTrue(Fixtures._await(Deadline.after(5, dilate=False, clock=clock), "exact save", sample))
        self.assertEqual(len(seen), 4)
        self.assertAlmostEqual(clock.time, 0.6)

    def test_wrong_work_or_owner_cannot_complete_the_retained_confirmation(self):
        pending = Confirmation.pending(inventory())
        for mutate in (
            lambda value: value.update(session_id="other"),
            lambda value: value.update(desktop_build_id="other"),
            lambda value: value["sources"][0].update(build_id="other"),
            lambda value: value["sources"][0]["nodes"][0]["value"]["work"].update(identity="8"),
            lambda value: value["sources"][0]["nodes"][0].update(control_id="output:B"),
        ):
            current = inventory("succeeded", modal=False)
            mutate(current)
            with self.assertRaises(StaleObservation):
                pending.completed(current, kept=True)

    def test_failed_save_or_truncated_inventory_never_reports_kept(self):
        pending = Confirmation.pending(inventory())
        with self.assertRaisesRegex(StaleObservation, "wrong result"):
            pending.completed(inventory("failed", modal=False), kept=True)
        truncated = inventory("succeeded", modal=False)
        truncated["sources"][0]["status"] = "truncated"
        self.assertFalse(pending.completed(truncated, kept=True))
        self.assertIsNone(Confirmation.pending(truncated))

    def test_a_matching_label_outside_the_retained_dialog_is_not_authority(self):
        pending = Confirmation.pending(inventory())
        current = inventory()
        current["sources"][0]["nodes"][2]["parent"] = 0
        self.assertIsNone(pending.button(current, "Keep"))
        current = inventory()
        current["sources"][0]["nodes"][2]["interaction"]["enabled"] = False
        self.assertIsNone(pending.button(current, "Keep"))

    def test_an_unidentified_output_or_duplicate_scope_cannot_be_silently_omitted(self):
        value = inventory()
        source = value["sources"][0]
        source["nodes"].append({"role": "output", "control_id": None, "value": None})
        self.assertIsNone(Confirmation.pending(value))
        source["nodes"][-1] = copy.deepcopy(source["nodes"][0])
        with self.assertRaisesRegex(StaleObservation, "repeats"):
            Confirmation.pending(value)

    def test_truthy_values_and_boolean_parent_aliases_are_not_display_authority(self):
        for claimed_complete in (1, "true"):
            value = inventory()
            value["sources"][0]["nodes_complete"] = claimed_complete
            self.assertIsNone(Confirmation.pending(value))
        pending = Confirmation.pending(inventory())
        for field, value in (("enabled", 1), ("enabled", "false"), ("supports_press", 1)):
            current = inventory()
            current["sources"][0]["nodes"][2]["interaction"][field] = value
            self.assertIsNone(pending.button(current, "Keep"))
        current = inventory()
        current["sources"][0]["nodes"][2]["parent"] = True
        self.assertIsNone(pending.button(current, "Keep"))


class DisplayTouchWitnessTests(unittest.TestCase):
    def test_retained_coordinates_and_old_contact_do_not_satisfy_new_touch(self):
        old = {"input_sequence": 21, "active_touch_contacts": [], "last_touch_position": [40, 30],
               "last_touch_down": {"sequence": 20, "id": 3, "position": [40, 30]}}
        baseline = touch_baseline(old)
        self.assertIsNone(fresh_touch_down(old, baseline, (40, 30)))
        clock = ManualClock()
        with self.assertRaises(OperationExpired):
            Fixtures._await(Deadline.after(1, dilate=False, clock=clock), "fresh touch",
                            lambda: fresh_touch_down(old, baseline, (40, 30)))

    def test_down_requires_exact_coordinates_and_release_requires_its_contact(self):
        down = {"sequence": 22, "id": 4, "position": [40.2, 29.8]}
        report = {"input_sequence": 22, "active_touch_contacts": [4], "last_touch_down": down}
        self.assertEqual(fresh_touch_down(report, 21, (40, 30)), down)
        with self.assertRaisesRegex(StaleObservation, "intended"):
            fresh_touch_down(report, 21, (30, 40))
        for sequence, identity, active in ((21, 4, []), (23, 5, []), (23, 4, [4])):
            self.assertFalse(matching_touch_release({"last_touch_up": {"sequence": sequence, "id": identity},
                                                    "active_touch_contacts": active}, down))
        self.assertTrue(matching_touch_release({"last_touch_up": {"sequence": 23, "id": 4},
                                               "active_touch_contacts": []}, down))

    def test_nonidle_and_malformed_consumer_receipts_are_refused(self):
        with self.assertRaises(StaleObservation):
            touch_baseline({"input_sequence": 4, "active_touch_contacts": [0]})
        with self.assertRaises(StaleObservation):
            touch_baseline({"input_sequence": True, "active_touch_contacts": []})
        with self.assertRaisesRegex(StaleObservation, "malformed"):
            fresh_touch_down({"active_touch_contacts": [0], "last_touch_down": {
                "sequence": 5, "id": 0, "position": [float("nan"), 10]}}, 4, (20, 10))

    def test_boolean_contact_aliases_cannot_be_down_or_release_receipts(self):
        for identity in (0, 1):
            down = {"sequence": 5, "id": identity, "position": [20, 10]}
            with self.assertRaisesRegex(StaleObservation, "sole active"):
                fresh_touch_down({"active_touch_contacts": [bool(identity)],
                                  "last_touch_down": down}, 4, (20, 10))
            self.assertFalse(matching_touch_release({"active_touch_contacts": [],
                "last_touch_up": {"sequence": 6, "id": bool(identity)}}, down))
            with self.assertRaisesRegex(StaleObservation, "malformed"):
                fresh_touch_down({"active_touch_contacts": [identity],
                    "last_touch_down": dict(down, id=bool(identity))}, 4, (20, 10))

    def test_private_report_read_brackets_the_exact_launch_birth(self):
        fixture = display_fixtures()
        command = shlex.split(fixture.probe_report_command({"launches": [{
            "application_id": "desktop-entry", "process": {"pid": 43, "start_ticks": 91}}]}))
        self.assertEqual(command[:3], ["sudo", "python3", "-c"])

        def process_stat(birth):
            return "43 (probe) " + " ".join(["S"] + ["0"] * 18 + [str(birth)])

        for after_birth in (91, 92):
            output = io.StringIO()
            with mock.patch.object(sys, "argv", ["reader", *command[4:]]), \
                 mock.patch("pathlib.Path.read_text", side_effect=[
                     process_stat(91), '{"input_sequence": 7}', process_stat(after_birth)]) as reads, \
                 mock.patch.object(sys, "stdout", output):
                if after_birth == 91:
                    exec(command[3], {"__name__": "__main__"})
                    self.assertEqual(json.loads(output.getvalue()), {"input_sequence": 7})
                else:
                    with self.assertRaisesRegex(AssertionError, "during read"):
                        exec(command[3], {"__name__": "__main__"})
                    self.assertEqual(output.getvalue(), "")
            self.assertEqual(reads.call_count, 3)

    def test_replaced_client_or_output_during_report_read_prevents_touch_dispatch(self):
        original = {"session_id": "session", "windows_complete": True, "launches_complete": True,
            "windows": [{"id": 7, "application_id": "desktop-entry", "launch_serial": 1,
                         "mapped": True, "shown": True, "client_process": {"pid": 42, "start_ticks": 89},
                         "geometry": {"x": 10, "y": 20, "width": 100, "height": 100}}],
            "launches": [{"serial": 1, "application_id": "desktop-entry",
                          "process": {"pid": 43, "start_ticks": 91}}],
            "outputs": [{"geometry": {"x": 0, "y": 0, "width": 800, "height": 600},
                         "rendering": {"incarnation": 4}}]}
        for replace in (
            lambda value: value["windows"][0]["client_process"].update(start_ticks=90),
            lambda value: value["outputs"][0]["rendering"].update(incarnation=5),
            lambda value: value["launches"][0]["process"].update(start_ticks=92),
            lambda value: value.update(session_id="new session"),
        ):
            after = copy.deepcopy(original)
            replace(after)
            fixture = mock.Mock()
            fixture.read_observation.side_effect = [original, original, after]
            fixture._await = Fixtures._await
            fixture.probe_report_command.return_value = "retained process read"
            guest = SimpleNamespace(ssh=mock.Mock(return_value=SimpleNamespace(
                returncode=0, stdout='{"input_sequence":7,"active_touch_contacts":[]}')))
            handler = bind_display_configuration_experiments(guest, fixture)[
                DisplayConfigurationExperiment.PORTRAIT_TOUCH].handler
            with mock.patch("vm_acceptance.display_configuration_experiments.send_multitouch_frame") as send:
                with self.assertRaisesRegex(StaleObservation, "replaced"):
                    handler(PortraitTouch(), deadline=Deadline.after(5, dilate=False, clock=ManualClock()))
                send.assert_not_called()
            guest.ssh.assert_called_once()
            self.assertEqual(fixture.read_observation.call_count, 3)


class DisplaySettingsCloseTests(unittest.TestCase):
    def opened(self):
        value = inventory("failed")
        nodes = value["sources"][0]["nodes"]
        nodes[0]["value"]["modal"] = {"title": "Displays & Power", "identity": "settings:8"}
        nodes[1].update(role="panel", label="Displays & Power", control_id="settings:8")
        nodes[2].update(label="Close")
        nodes.insert(1, {"role": "button", "label": "Close", "parent": 0,
                         "interaction": {"enabled": True, "supports_press": True}})
        nodes[3]["parent"] = 2
        return value

    def test_the_titlebar_close_is_never_the_settings_close(self):
        value = self.opened()
        panel = SettingsPanel.observe(value)
        self.assertIsNotNone(panel)
        self.assertEqual(panel.close_button(value)["parent"], 2)
        self.assertFalse(panel.retired(value))
        value["sources"][0]["nodes"] = value["sources"][0]["nodes"][:2]
        self.assertFalse(panel.retired(value), "missing nodes alone are not modal retirement")
        value["sources"][0]["nodes"][0]["value"]["modal"] = None
        self.assertTrue(panel.retired(value))

    def test_reopened_settings_or_a_new_provider_do_not_complete_the_old_close(self):
        value = self.opened()
        panel = SettingsPanel.observe(value)
        value["sources"][0]["nodes"][0]["value"]["modal"]["identity"] = "settings:9"
        with self.assertRaisesRegex(StaleObservation, "replaced"):
            panel.retired(value)
        value = self.opened()
        value["desktop_build_id"] = "replacement"
        with self.assertRaisesRegex(StaleObservation, "owner"):
            panel.close_button(value)


class DisplayPhysicalWitnessTests(unittest.TestCase):
    def test_only_a_new_successful_first_modeset_before_the_fault_counts(self):
        changed = json.dumps({"event": "output_mode_changed", "output": "A", "width": 1024, "height": 768}, separators=(",", ":")) + "\n"
        failure = "injected second-output modeset failure\n"
        original = {"name": "A", "width": 800, "height": 600}
        for before, after in ((changed, changed + failure), (failure, failure), ("", failure + changed)):
            self.assertFalse(first_modeset_precedes_injected_failure(before, after, original))
        self.assertTrue(first_modeset_precedes_injected_failure("", changed + failure, original))
        self.assertTrue(first_modeset_precedes_injected_failure(failure, failure + changed + failure, original))

    def test_a_different_connector_or_unchanged_mode_is_not_the_first_modeset(self):
        original = {"name": "A", "width": 800, "height": 600}
        for output, width, height in (("B", 1024, 768), ("A", 800, 600)):
            changed = json.dumps({"event": "output_mode_changed", "output": output, "width": width, "height": height}, separators=(",", ":")) + "\n"
            self.assertFalse(first_modeset_precedes_injected_failure("", changed + "injected second-output modeset failure\n", original))

    def physical(self):
        return {"session": "session", "outputs": [{"name": "A", "device": 1, "connector": 2,
                 "crtc": 3, "incarnation": 4, "submission": 9, "geometry": {"width": 800, "height": 600},
                 "scale_percent": 100}], "modes": [{"name": "A", "device": 1, "crtc": 3,
                 "width": 800, "height": 600, "refresh_mhz": 60000, "timing": "actual timings"}]}

    def test_equal_geometry_cannot_hide_wrong_physical_mode_or_refresh(self):
        before = self.physical()
        for field, value in (("width", 1024), ("height", 768), ("refresh_mhz", 50000), ("timing", "other")):
            after = copy.deepcopy(before)
            after["modes"][0][field] = value
            self.assertFalse(Fixtures.same_physical_configuration(before, after))
        after = copy.deepcopy(before)
        after["outputs"][0].update(incarnation=5, submission=1)
        self.assertTrue(Fixtures.same_physical_configuration(before, after))

    def test_restored_configuration_still_requires_a_new_output_lifetime(self):
        fixture = display_fixtures()
        before = self.physical()
        fixture.physical_configuration = lambda _deadline: before
        with self.assertRaisesRegex(StaleObservation, "reused a frame"):
            fixture.await_physical_rollback(before, None)

    def test_store_cannot_claim_a_refresh_or_scale_different_from_the_kernel(self):
        record = {"name": "A", "mode": {"width": 800, "height": 600, "refresh_mhz": 60000}, "scale_percent": 100}
        stored = StoredState(json.dumps([record]), (stored_display(record),))
        Fixtures.verify_stored_physical(stored, self.physical())
        physical = self.physical()
        physical["modes"][0]["refresh_mhz"] = 50000
        with self.assertRaisesRegex(StaleObservation, "differs"):
            Fixtures.verify_stored_physical(stored, physical)
        physical = self.physical()
        physical["outputs"][0]["scale_percent"] = 125
        with self.assertRaisesRegex(StaleObservation, "differs"):
            Fixtures.verify_stored_physical(stored, physical)

    def test_kernel_reader_names_the_exact_device_and_crtc_and_decodes_real_abi(self):
        # Scripted ioctl boundary only. Real DRM execution remains the VM job.
        device = os.makedev(226, 0)

        def ioctl(fd, operation, buffer, mutate):
            self.assertEqual((fd, operation, len(buffer), mutate), (91, 0xc06864a1, 104, True))
            self.assertEqual(struct.unpack_from("=I", buffer, 12)[0], 42)
            struct.pack_into("=I", buffer, 32, 1)
            struct.pack_into("=I10HIII32s", buffer, 36,
                40000, 800, 840, 968, 1056, 0, 600, 601, 605, 628, 0, 60, 0, 0, b"800x600")

        stdout = io.StringIO()
        with mock.patch.object(sys, "argv", ["reader", json.dumps([{"name": "A", "device": device, "crtc": 42}])]), \
             mock.patch("pathlib.Path.read_text", return_value="DEVNAME=dri/card0\n"), \
             mock.patch("os.open", return_value=91) as opened, \
             mock.patch("os.fstat", return_value=type("Stat", (), {"st_mode": 0o20600, "st_rdev": device})()), \
             mock.patch("os.close") as closed, mock.patch("fcntl.ioctl", side_effect=ioctl), \
             mock.patch.object(sys, "stdout", stdout):
            exec(_READ_CRTCS, {"__name__": "__main__"})
        mode = json.loads(stdout.getvalue())[0]
        self.assertEqual((mode["width"], mode["height"], mode["refresh_mhz"]), (800, 600, 60317))
        self.assertEqual(opened.call_args.args[0], "/dev/dri/card0")
        closed.assert_called_once_with(91)

    def test_an_old_completed_frame_does_not_authorize_the_new_configurations_read(self):
        fixture = display_fixtures()
        mode = self.physical()["modes"][0]
        output = {"name": "A", "geometry": {"width": 800, "height": 600}, "scale_percent": 100,
                  "rendering": {"incarnation": 4, "completed": {"submission": 9,
                    "composition": {"state_revision": 1, "scene_revision": 3,
                                    "pointer": {"x": 0, "y": 0}, "dispatched_pointer": {"x": 0, "y": 0},
                                    "generation_motion_pending": False},
                    "completion": {"kind": "scanout", "sequence": 2, "device": 1,
                                   "connector": 2, "crtc": 3, "raw_sequence": 2}}}}
        other = copy.deepcopy(output)
        other["name"] = "B"
        before = {"session_id": "session", "outputs": [output, other]}
        after = copy.deepcopy(before)
        for row in after["outputs"]:
            row["rendering"]["completed"]["composition"]["scene_revision"] = 7
        reads = iter([before, after, after])
        fixture.read_observation = lambda _deadline: next(reads)
        fixture._guest = mock.Mock()
        fixture._guest.ssh.return_value.stdout = json.dumps([mode, dict(mode, name="B")])
        clock = ManualClock()
        result = fixture.physical_configuration(Deadline.after(2, dilate=False, clock=clock), after_scene=7)
        self.assertEqual([row["scene_revision"] for row in result["outputs"]], [7, 7])
        fixture._guest.ssh.assert_called_once()
        self.assertEqual(clock.time, 0.2)


class DisplayStoreCleanupTests(unittest.TestCase):
    def backup(self, path):
        return subprocess.run([sys.executable, "-c", _BACKUP_STORE, str(path)],
                              capture_output=True, text=True, timeout=5)

    def test_only_positive_absence_can_authorize_removing_the_original_store(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "store"
            missing = self.backup(path)
            self.assertEqual(missing.returncode, 0, missing.stderr)
            self.assertEqual(json.loads(missing.stdout), {"exists": False, "bytes": None})
            original = b"exact original bytes\n\x00\xff"
            atomic_file.write_bytes(path, original)
            present = self.backup(path)
            self.assertEqual(present.returncode, 0, present.stderr)
            self.assertEqual(base64.b64decode(json.loads(present.stdout)["bytes"]), original)
            path.unlink()
            path.symlink_to(Path(directory) / "missing")
            self.assertNotEqual(self.backup(path).returncode, 0)
            self.assertNotEqual(self.backup(Path(directory)).returncode, 0)

    def test_failed_stop_cannot_restore_under_a_live_writer(self):
        fixture = display_fixtures(mock.Mock())
        fixture._session_started = True
        fixture._guest.ssh.side_effect = RuntimeError("stop failed")
        fixture._backup = {"exists": False, "bytes": None}
        with self.assertRaisesRegex(RuntimeError, "stop failed"):
            fixture._stop_session()
        self.assertTrue(fixture._session_started)
        fixture._guest.ssh.reset_mock()
        with self.assertRaisesRegex(RuntimeError, "has not stopped"):
            fixture._restore_store()
        fixture._guest.ssh.assert_not_called()

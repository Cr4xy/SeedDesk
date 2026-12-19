"""Old queued samples cannot satisfy a new post-outcome capture checkpoint."""
from collections import deque
import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from capture_marker import CaptureMarker, MarkerScanner
import atomic_file


def pixels(marker, *, width=120, height=6, run=4, x=3, y=2):
    image = bytearray(bytes((0, 0, 0, 255)) * width * height)
    row = b"".join(bytes(color) * run for color in marker.colors)
    for offset in (y, y + 1):
        start = (offset * width + x) * 4
        image[start:start + len(row)] = row
    return bytes(image)


class CaptureMarkerTests(unittest.TestCase):
    def setUp(self):
        self.old = CaptureMarker("0123456789abcdef" * 2)
        self.new = CaptureMarker("fedcba9876543210" * 2)

    def test_delayed_old_buffers_never_match_the_new_marker(self):
        scanner = MarkerScanner()
        scanner.arm(self.new.token)
        for _ in range(6):
            self.assertIsNone(scanner.inspect(pixels(self.old), 120, 6))
            self.assertTrue(scanner.pending)
        self.assertEqual(scanner.inspect(pixels(self.new), 120, 6), self.new.token)
        self.assertFalse(scanner.pending)

    def test_each_nonce_byte_and_each_swatch_is_required(self):
        for index in range(32):
            token = self.new.token[:index] + ("0" if self.new.token[index] != "0" else "1") + self.new.token[index + 1:]
            self.assertFalse(self.new.matches_rgba(pixels(CaptureMarker(token)), 120, 6))
        corrupted = bytearray(pixels(self.new))
        corrupted[(2 * 120 + 3 + 4 * 7) * 4] ^= 1
        self.assertFalse(self.new.matches_rgba(bytes(corrupted), 120, 6))

    def test_unknown_cell_size_is_observed_without_accepting_row_wrap_or_partial_marker(self):
        for run in (2, 3, 4, 5):
            self.assertTrue(self.new.matches_rgba(pixels(self.new, run=run), 120, 6))
        truncated = bytearray(pixels(self.new))
        truncated[3 * 120 * 4:] = bytes((0, 0, 0, 255)) * 120 * 3
        self.assertFalse(self.new.matches_rgba(bytes(truncated), 120, 6))
        with self.assertRaises(ValueError):
            self.new.matches_rgba(pixels(self.new)[:-4], 120, 6)

    def test_new_request_cannot_replace_pending_or_reuse_a_completed_marker(self):
        scanner = MarkerScanner()
        scanner.arm(self.old.token)
        with self.assertRaises(RuntimeError):
            scanner.arm(self.new.token)
        scanner.inspect(pixels(self.old), 120, 6)
        scanner.arm(self.new.token)
        scanner.inspect(pixels(self.new), 120, 6)
        with self.assertRaises(ValueError):
            scanner.arm(self.old.token)

    def test_terminal_command_emits_all_opaque_colors_without_shell_interpretation(self):
        result = subprocess.run(self.new.terminal_command(), shell=True, check=True,
                                capture_output=True, timeout=10)
        for red, green, blue, _ in self.new.colors:
            self.assertEqual(result.stdout.count(f"\033[48;2;{red};{green};{blue}m  ".encode()), 3)
        self.assertTrue(result.stdout.endswith(b"\033[0m\n"))

    def test_bad_or_oversized_tokens_are_refused(self):
        for token in (None, "", "0" * 31, "0" * 33, "x" * 32, "F" * 32):
            with self.subTest(token=token), self.assertRaises(ValueError):
                CaptureMarker(token)

    def test_real_consumer_inspects_each_pending_sample_even_outside_sampling_cadence(self):
        # Only native imports and the media transport are doubles. The actual
        # consumer loop, marker decoder and atomic State publication run here.
        gi = SimpleNamespace(require_version=lambda *_: None)
        gst = SimpleNamespace(State=SimpleNamespace(PLAYING="playing"),
                              StateChangeReturn=SimpleNamespace(FAILURE="failure"))
        dbus = SimpleNamespace(ObjectPath=str, Dictionary=lambda values, **_: values, lowlevel=SimpleNamespace(),
                               connection=SimpleNamespace())
        modules = {"dbus": dbus, "dbus.lowlevel": dbus.lowlevel, "dbus.connection": dbus.connection,
                   "dbus.mainloop": SimpleNamespace(),
                   "dbus.mainloop.glib": SimpleNamespace(DBusGMainLoop=object), "gi": gi,
                   "gi.repository": SimpleNamespace(GLib=object, Gst=gst)}
        spec = importlib.util.spec_from_file_location("capture_client_under_test",
                                                     Path(__file__).with_name("portal_client.py"))
        client = importlib.util.module_from_spec(spec)
        with mock.patch.dict(sys.modules, modules):
            spec.loader.exec_module(client)
            # main() initializes these in the real guest. This direct consumer
            # fixture supplies the same initialization with its native doubles.
            client.load_guest_bindings()
        pending = deque()
        sink = SimpleNamespace(emit=lambda *_: pending.popleft() if pending else None)
        pipeline = SimpleNamespace(get_by_name=lambda _: sink, set_state=lambda _: "success")
        gst.parse_launch = lambda _: pipeline
        portal = SimpleNamespace(call=lambda *_args, **_kwargs: SimpleNamespace(take=lambda: 19))

        def sample(marker):
            data = pixels(marker)
            buffer = SimpleNamespace(get_size=lambda: len(data), extract_dup=lambda *_: data, pts=9000000)
            caps = SimpleNamespace(get_value=lambda name: {"format": "RGBA", "width": 120, "height": 6}[name])
            return SimpleNamespace(get_buffer=lambda: buffer,
                                   get_caps=lambda: SimpleNamespace(get_structure=lambda _: caps))

        with tempfile.TemporaryDirectory() as directory:
            state = client.State(Path(directory) / "state.json")
            _, pull, _ = client.consume_pipewire(portal, "/session", 12, 45, state)
            for _ in range(4):
                pending.append(sample(self.old))
                pull(inspect_pixels=True)
            atomic_file.write_text(Path(str(state.path) + ".marker"), self.new.token)
            # Arming is acknowledged even when the stream currently has no
            # sample, so the one subsequent terminal paint cannot be missed.
            pull(inspect_pixels=True)
            self.assertEqual(state.values["marker_armed"], self.new.token)
            pending.append(sample(self.old))
            pull(inspect_pixels=True)
            self.assertIsNone(state.values["marker_match"])
            self.assertEqual(state.values["inspected_frames"], 5)
            pending.append(sample(self.new))
            pull(inspect_pixels=True)
            self.assertEqual(state.values["marker_match"]["token"], self.new.token)
            self.assertEqual(state.values["marker_match"]["frame"], 6)
            self.assertEqual(state.values["inspected_frames"], 6)

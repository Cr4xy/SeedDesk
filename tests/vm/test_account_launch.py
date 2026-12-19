"""What every VM session launch establishes before SeedDesk starts.

vm-desktop-removable-media (item 45) met the desktop's own idle clock: a guest
whose power supply is not known to be mains blanks its display after 300
seconds without input and locks the session (`blank_battery_seconds`; ten
minutes on mains, and `lock_after_seconds` ten minutes either way). A harness
wait that went that long without input then found its pick refused by the lock
screen. A case that does not test idle must not be able to meet that clock, so
every launch built by `account_launch.launch_in_parallel` turns the automatic
blank, off, suspend and lock deadlines off in the account's desktop store
before the session reads it. These tests run that preparation against a
scratch store.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(ROOT / "tests/vm"))
import atomic_file  # noqa: E402
from vm_acceptance import account_launch, account_locations  # noqa: E402

SETTINGS = "/home/seedtest/.local/share/seeddesk/runtime/vm-launch-settings.json"
STORE = account_locations.resolve("DESKTOP_STATE_PATH")
IDLE_POWER = ("blank_ac_seconds", "blank_battery_seconds", "off_ac_seconds", "off_battery_seconds",
              "suspend_ac_seconds", "suspend_battery_seconds")


def _preparation(command: str) -> str:
    """The program a launch runs, after dropping credentials, before SeedDesk."""
    outer = shlex.split(command)
    inner = shlex.split(outer[outer.index("launch") + 1])
    return inner[inner.index("-c") + 1]


class EveryLaunchTurnsTheIdleClockOff(unittest.TestCase):
    def test_the_launch_writes_the_store_the_account_s_layout_names(self):
        self.assertEqual(account_launch.DESKTOP_STORE, STORE)

    def prepare(self, store: dict | None) -> dict:
        with tempfile.TemporaryDirectory() as scratch:
            settings = Path(scratch, "runtime", "vm-launch-settings.json")
            path = Path(scratch, "state", "desktop.json")
            if store is not None:
                path.parent.mkdir(parents=True)
                atomic_file.write_text(path, json.dumps(store))
            program = (_preparation(account_launch.launch_in_parallel("true"))
                       .replace(SETTINGS, os.fspath(settings)).replace(STORE, os.fspath(path)))
            subprocess.run([sys.executable, "-I", "-B", "-c", program], check=True)
            self.assertEqual(json.loads(settings.read_text()), {"fault": None})
            self.assertTrue(path.exists(), "the launch left the desktop store as it found it")
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            return json.loads(path.read_text())

    def assert_idle_off(self, store: dict) -> None:
        generation = store["generation"]
        self.assertEqual(generation["lock_after_seconds"], 0)
        self.assertEqual({key: generation["power"][key] for key in IDLE_POWER}, dict.fromkeys(IDLE_POWER, 0))

    def test_a_fresh_account_starts_with_no_idle_deadline(self):
        # A launch after `rm -f` of the store (session_logout, session_shutdown,
        # desktop_helpers, display_configuration) or a guest's first launch.
        store = self.prepare(None)
        self.assert_idle_off(store)
        self.assertEqual(store["displays"], [])
        # The desktop refuses a stored generation that lacks a field it
        # requires (PersistentState.hidden_bars has no default), and the
        # session then does not start (REVIEW 120, DY.1).
        self.assertEqual(store["generation"]["hidden_bars"], [])

    def test_a_store_without_a_generation_gets_one_the_desktop_reads(self):
        for generation in (None, [], "opaque"):
            with self.subTest(generation=generation):
                store = self.prepare({"schema": 2, "displays": [], "generation": generation})
                self.assert_idle_off(store)
                self.assertEqual(store["generation"]["hidden_bars"], [])

    def test_a_kept_store_keeps_everything_but_its_idle_deadlines(self):
        kept = {"schema": 2, "displays": [{"name": "Virtual-1", "enabled": True}],
                "generation": {"hidden_bars": ["Virtual-2"], "lock_after_seconds": 600,
                               "power": {"blank_battery_seconds": 300, "manage_lid": False}}}
        store = self.prepare(kept)
        self.assert_idle_off(store)
        self.assertEqual(store["displays"], kept["displays"])
        self.assertEqual(store["generation"]["hidden_bars"], ["Virtual-2"])
        self.assertIs(store["generation"]["power"]["manage_lid"], False)

    def test_every_level_the_launch_makes_for_the_store_is_private_under_any_file_mask(self):
        # `mkdir(parents=True, mode=...)` only applies mode to the leaf directory; intermediate
        # directories used the caller's umask (group-writable under 0o002), so every created
        # directory level must be private.
        for mask in (0o002, 0o022):
            with self.subTest(mask=oct(mask)), tempfile.TemporaryDirectory() as scratch:
                runtime = Path(scratch, "runtime")
                path = runtime / "data" / "state" / "desktop.json"
                program = (_preparation(account_launch.launch_in_parallel("true"))
                           .replace(SETTINGS, os.fspath(runtime / "vm-launch-settings.json"))
                           .replace(STORE, os.fspath(path)))
                subprocess.run([sys.executable, "-I", "-B", "-c", program], check=True, umask=mask)
                self.assertEqual(
                    {level.name: oct(level.stat().st_mode & 0o777) for level in (runtime, path.parent.parent, path.parent)},
                    {"runtime": "0o700", "data": "0o700", "state": "0o700"})
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main()

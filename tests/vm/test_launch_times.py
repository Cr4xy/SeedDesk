from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, os.fspath(Path(__file__).resolve().parents[2] / "scripts"))
import launch_times
import atomic_file


def snapshot(run, sequence, at, metrics):
    return {"run_id": run, "sequence": sequence, "captured_unix_seconds": at,
            "broker_build_id": "fixture-build", "session": {"application_launch": metrics}}


def tally(count, total, maximum):
    return {"count": count, "total_ms": total, "max_ms": maximum}


class LaunchTimesTests(unittest.TestCase):
    def test_cumulative_snapshots_count_once_and_means_are_weighted(self):
        old = snapshot("a", 1, 100, {"notepad.window": tally(1, 10, 10)})
        latest = snapshot("a", 3, 102, {"notepad.window": tally(3, 90, 50)})
        current = snapshot("b", 2, 201, {"notepad.window": tally(1, 200, 200)})
        selected = launch_times.latest_sessions([old, latest, current], current, "retained", None)
        self.assertEqual([s["sequence"] for s in selected], [3, 2])
        report = launch_times.summarize(selected, {})
        self.assertEqual(report["programs"][0]["stages"]["window"],
                         {"count": 4, "total_ms": 290, "mean_ms": 72.5, "max_ms": 200})
        self.assertEqual(launch_times.latest_sessions([old, latest], current, "session", None), [current])
        self.assertEqual(launch_times.latest_sessions([old, latest, current], None, "boot", 150), [current])
        with self.assertRaisesRegex(ValueError, "booted"):
            launch_times.latest_sessions([old], None, "boot", None)

    def test_external_names_resolve_locally_with_case_and_xdg_precedence(self):
        self.assertEqual(launch_times.entry_key("abc"),
                         "entry.ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        self.assertNotEqual(launch_times.entry_key("App"), launch_times.entry_key("app"))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for location, name in [("user", "Chosen"), ("system", "Other")]:
                entry = root / location / "applications/vendor/Program.desktop"
                entry.parent.mkdir(parents=True)
                atomic_file.write_text(entry, f"[Desktop Entry]\nName={name}\nExec=/private/path --secret\n")
            invalid = root / "user/applications" / (os.fsdecode(b"invalid-\xff") + ".desktop")
            atomic_file.write_text(invalid, "[Desktop Entry]\nName=Cannot be a desktop ID\n")
            environment = {"HOME": temporary, "XDG_DATA_HOME": str(root / "user"),
                           "XDG_DATA_DIRS": str(root / "system"),
                           "XDG_CONFIG_HOME": str(root / "config"),
                           "XDG_CONFIG_DIRS": str(root / "system-config")}
            names = launch_times.entry_names(environment)
            self.assertEqual(names, {launch_times.entry_key("vendor-Program"): "Chosen"})
            self.assertNotIn("secret", json.dumps(names))

    def test_incomplete_launches_never_become_completed_startups(self):
        external = launch_times.entry_key("org.example.Program")
        sample = snapshot("a", 1, 100, {
            "notepad.window": tally(2, 80, 60),
            external + ".window": tally(1, 900, 900),
            external + ".ended": tally(3, 3000, 1200),
            external + ".lost": tally(1, 2000, 2000),
            "headless.ended": tally(1, 20, 20),
            "bad.window": tally(1, float("nan"), 10),
        })
        sample["session"]["counters"] = {"samples_refused": 2}
        report = launch_times.summarize([sample], {external: "Example"})
        programs = report["programs"]
        self.assertEqual([r["name"] for r in programs], ["Example", "notepad", "headless"])
        self.assertEqual(programs[0]["stages"]["window"]["count"], 1)
        self.assertNotIn("window", programs[2]["stages"])
        text = launch_times.render_text(report)
        self.assertIn("Example", text)
        self.assertIn("No window", text)
        self.assertIn("Lost", text)
        self.assertIn("2 performance samples were refused", text)
        self.assertIn("does not prove the app is ready", text)

    def test_command_reads_rotated_history_and_current_without_double_counting(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = snapshot("a", 1, 100, {"notepad.window": tally(1, 10, 10)})
            last = snapshot("a", 2, 200, {"notepad.window": tally(2, 40, 30)})
            atomic_file.write_text(root / "history.previous.jsonl", json.dumps(first) + "\n")
            atomic_file.write_text(root / "history.jsonl", json.dumps(first) + "\n" + json.dumps(last) + "\n{partial")
            atomic_file.write_text(root / "current.json", json.dumps(last))
            output = StringIO()
            with patch.object(launch_times, "entry_names", return_value={}), redirect_stdout(output):
                self.assertEqual(launch_times.main(["--directory", temporary, "--json"]), 0)
            report = json.loads(output.getvalue())
            self.assertEqual(report["programs"][0]["stages"]["window"]["count"], 2)
            self.assertEqual(report["sessions"][0]["sequence"], 2)

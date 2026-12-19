"""The conflict report counts incidents, preserves evidence and names gaps."""
import copy
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from contextlib import redirect_stdout


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import merge_history  # noqa: E402
import atomic_file


def attempt(identity, outcome="conflicted", **overrides):
    return dict(schema=1, incident=identity, attempt=f"attempt-{identity}",
                started_unix_ms=1000, outcome=outcome,
                changes={"bases": ["base"], "ours": ["shared.txt", "ours.txt"],
                         "theirs": ["shared.txt", "theirs.txt"]},
                conflict_paths=["shared.txt"] if outcome == "conflicted" else [],
                **overrides)


class MergeHistoryTests(unittest.TestCase):
    def test_retries_and_reversed_handoffs_count_once_with_a_success_denominator(self):
        first = attempt("conflict")
        retry = copy.deepcopy(first)
        retry["attempt"] = "another-attempt"
        retry["changes"]["ours"], retry["changes"]["theirs"] = (
            retry["changes"]["theirs"], retry["changes"]["ours"])
        report = merge_history.summarize([first, retry, attempt("clean", "clean")], [])
        self.assertEqual(report["incidents"], 2)
        self.assertEqual(report["conflicted_incidents"], 1)
        rows = {r["path"]: r for r in report["files"]}
        self.assertEqual(rows["shared.txt"]["conflicts"], 1)
        self.assertEqual(rows["shared.txt"]["merged"], 2)
        self.assertEqual(rows["shared.txt"]["conflict_rate"], 0.5)
        self.assertEqual(rows["ours.txt"]["both_sides_changed"], 0)
        self.assertEqual(len(report["details"][0]["attempts"]), 2)

    def test_missing_paths_and_interrupted_attempts_never_become_clean_merges(self):
        missing = attempt("missing")
        missing["changes"] = None
        started = attempt("started", "started")
        started["conflict_paths"] = None
        report = merge_history.summarize([missing, started, attempt("failure", "failed")], [])
        self.assertEqual(report["incomplete_incidents"], 3)
        self.assertEqual(report["files"][0]["conflicts"], 1)
        self.assertEqual(report["files"][0]["merged"], 0)
        self.assertIsNone(report["files"][0]["conflict_rate"])

    def test_a_retry_does_not_move_an_old_incident_into_a_new_period(self):
        old = attempt("same")
        retry = copy.deepcopy(old)
        retry["started_unix_ms"] = 3000
        report = merge_history.summarize([old, retry], [], since=2000)
        self.assertEqual(report["incidents"], 0)

    def test_invalid_path_fields_are_named_without_hiding_valid_incidents(self):
        corrupt = attempt("corrupt")
        corrupt["changes"]["ours"] = [{"not": "a path"}]
        report = merge_history.summarize([corrupt, attempt("valid")], [])
        self.assertEqual(report["incidents"], 1)
        self.assertEqual(len(report["errors"]), 1)

    def test_json_report_keeps_resolution_evidence_and_corruption_is_explicit(self):
        with tempfile.TemporaryDirectory() as temporary:
            history = Path(temporary)
            (history / "attempts").mkdir()
            (history / "resolutions").mkdir()
            atomic_file.write_text(history / "attempts/one.json", json.dumps(attempt("one")))
            atomic_file.write_text(history / "attempts/interrupted.json", '{"schema":')
            resolution = dict(schema=1, incident="one", containing_commit="a" * 40,
                              outcome="resolved", observed_unix_ms=2000)
            atomic_file.write_text(history / "resolutions/resolved.json", json.dumps(resolution))
            output = io.StringIO()
            with redirect_stdout(output):
                result = merge_history.main(["--history", str(history), "--json"])
            self.assertEqual(result, 1)
            report = json.loads(output.getvalue())
            self.assertEqual(report["conflicted_incidents"], 1)
            self.assertEqual(report["details"][0]["resolutions"], [resolution])
            self.assertEqual(len(report["errors"]), 1)

    def test_an_absent_record_is_reported_as_unavailable(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = io.StringIO()
            with redirect_stdout(output):
                result = merge_history.main(["--history", str(Path(temporary) / "absent"), "--json"])
            self.assertEqual(result, 0)
            self.assertFalse(json.loads(output.getvalue())["history_available"])

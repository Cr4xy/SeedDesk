import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import job_trace  # noqa: E402


class JobTraceTests(unittest.TestCase):
    def test_start_finish_span_and_plan_append_bounded_json_lines(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            trace_dir = Path(temporary)
            events_path = trace_dir / "events.jsonl"
            atomic_file.write_bytes(events_path, b"")
            with mock.patch.dict(os.environ, {
                job_trace.DIRECTORY_ENV: str(trace_dir),
                job_trace.PARENT_ENV: job_trace.ROOT_KEY,
            }):
                job_trace.plan(["alpha", "beta"], workers=2, prerequisites={"beta": ["alpha"]})
                with job_trace.span("alpha", kind="tests", check="harness:alpha", repetition=1):
                    pass
                with self.assertRaises(RuntimeError):
                    with job_trace.span("beta", kind="tests", check="harness:beta"):
                        raise RuntimeError("boom")
            records = [json.loads(line) for line in events_path.read_text().splitlines()]
        actions = [record["event"] for record in records]
        self.assertEqual(actions[:4], ["plan", "declare", "declare", "planned"])
        alpha_start = next(r for r in records if r["event"] == "start" and r.get("check") == "harness:alpha")
        alpha_end = next(r for r in records if r["event"] == "finish" and r["key"] == alpha_start["key"])
        self.assertEqual(alpha_start["repetition"], 1)
        self.assertTrue(alpha_end["success"])
        self.assertEqual(alpha_end["outcome"], "passed")
        beta_start = next(r for r in records if r["event"] == "start" and r.get("check") == "harness:beta")
        beta_end = next(r for r in records if r["event"] == "finish" and r["key"] == beta_start["key"])
        self.assertFalse(beta_end["success"])
        self.assertEqual(beta_end["outcome"], "failed")

    def test_root_words_bypass_max_trace_and_vm_case_outcome_truncates_reason(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            trace_dir = Path(temporary)
            events_path = trace_dir / "events.jsonl"
            atomic_file.write_bytes(events_path, b"x" * 200 + b"\n")
            with mock.patch.dict(os.environ, {job_trace.DIRECTORY_ENV: str(trace_dir)}), \
                    mock.patch.object(job_trace, "MAX_TRACE", 128):
                job_trace.emit("start", key="child", parent="gate", name="dropped")
                job_trace.jobs({"pending": 1, "running": 2, "passed": 3, "proven": 4, "failed": 0})
                job_trace.estimate(42.5)
            lines = events_path.read_text().splitlines()[1:]
            self.assertEqual([json.loads(line)["event"] for line in lines], ["jobs", "estimate"])

            atomic_file.write_bytes(events_path, b"")
            with mock.patch.dict(os.environ, {job_trace.DIRECTORY_ENV: str(trace_dir)}):
                job_trace.emit("vm_case_outcome", mode="desktop", case="x", outcome="failed",
                               reason="ä" * 5000)
            payload = events_path.read_bytes()
            self.assertLessEqual(len(payload), job_trace.MAX_EVENT)
            record = json.loads(payload)
            self.assertTrue(record["reason"].endswith("[truncated]"))

    def test_cargo_subcommand_wraps_and_propagates_exit_status(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            trace_dir = root / "trace"
            trace_dir.mkdir()
            atomic_file.write_bytes(trace_dir / "events.jsonl", b"")
            env = {
                **os.environ,
                job_trace.DIRECTORY_ENV: str(trace_dir),
                job_trace.PARENT_ENV: job_trace.ROOT_KEY,
            }
            completed = subprocess.run(
                [sys.executable, "-I", "-B", str(ROOT / "scripts/job_trace.py"), "cargo",
                 "--root", str(root), "--", sys.executable, "-c",
                 "import os; assert os.environ.get('SEEDDESK_GATE_PROGRESS_CARGO_ACTIVE') == '1'"],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            records = [json.loads(line) for line in (trace_dir / "events.jsonl").read_text().splitlines()]
            self.assertEqual([r["event"] for r in records], ["start", "finish"])
            self.assertTrue(records[0]["name"].startswith("Cargo "))
            self.assertTrue(records[1]["success"])

    def test_an_attempt_names_one_folder_below_the_progress_directory(self) -> None:
        self.assertTrue(job_trace.valid_attempt("a" * 32))
        self.assertTrue(job_trace.valid_attempt("abcdef-12_3"))
        self.assertFalse(job_trace.valid_attempt(""))
        self.assertFalse(job_trace.valid_attempt("../escape"))
        self.assertFalse(job_trace.valid_attempt("UPPER"))


if __name__ == "__main__":
    unittest.main()

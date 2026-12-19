"""
Tests scripts/not_run_check.py and enforces it via make tree-check; only mark_not_run may write
"not-run".
Guards against a catch-all in FullRepositoryGate.run that overwrote 417 job states when cancelled.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import not_run_check  # noqa: E402


class TheCheckerFindsUnrecordedNotRunDecisions(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = not_run_check
    default_path = "scripts/test_job_gate.py"
    scanned_cases = [(
        ["scripts/test_job_gate.py", "scripts/flake_hunt.py",
         "scripts/flake_gate.py", "scripts/asset_repository_build.py",
         "scripts/wait_until.py", "tests/vm/test_test_job_gate.py"],
        ["scripts/test_job_gate.py", "scripts/flake_hunt.py",
         "scripts/flake_gate.py", "scripts/asset_repository_build.py"],
    )]

    def test_the_catch_all_and_every_other_direct_write_are_refused(self):
        self.assertEqual(self.found('''
            def run(self):
                for job in self.jobs:
                    if job.state in ("waiting", "not-run"):
                        job.state = "not-run"
                        job.message = "not run because the operation was cancelled"
            def cannot_run(self, job, reason):
                job.state, job.message = "not-run", f"{job.id} cannot run: {reason}"
            def finish(self, job, result):
                job.state = ("passed" if result.passed else "failed") if result is not None else "not-run"
            def typed(self, job):
                job.state: str = "not-run"
            '''), ['job.state = "not-run"',
                   'job.state, job.message = "not-run", f"{job.id} cannot run: {reason}"',
                   'job.state = ("passed" if result.passed else "failed") if result is not None else "not-run"',
                   'job.state: str = "not-run"'])

    def test_the_recording_helper_reads_and_other_states_are_no_finding(self):
        self.assertEqual(self.found('''
            def mark_not_run(self, job, *, by, source, reason):
                job.state, job.not_run_by = "not-run", {"by": by, "source": source, "reason": reason}
            def counts(self):
                not_run = [job.id for job in self.jobs if job.state == "not-run"]
                state = job.state if job.state in ("waiting", "passed") else "not-run"
                job.state, job.message = "skipped", "skipped because a dependency failed"
            '''), [])


if __name__ == "__main__":
    unittest.main()

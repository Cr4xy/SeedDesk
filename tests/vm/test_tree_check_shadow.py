"""
Per-(rule, file) cache under tree-check-pairs/ for scripts/tree_check_shadow.py: reuses results only
when code, context, path, and content all match.
Any cache fault falls back cleanly to a full fresh scan without changing the verdict.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(ROOT / "tests/vm"))
import atomic_file  # noqa: E402
import test_tree_check_memo as memo  # noqa: E402
import tree_check_shadow  # noqa: E402

# The memo tests' module fixture: every check here runs the private checker, never the job's own checkout.
from kept_pass_fixture import private_checker, setUpModule, tearDownModule  # noqa: E402,F401


class ShadowTestCase(memo.MemoTestCase):
    def shadow_lines(self, result: subprocess.CompletedProcess) -> list[str]:
        return [
            line for line in result.stderr.splitlines()
            if line.startswith(("Tree check shadow", "Tree check pairs"))
        ]

    def records(self) -> list[dict]:
        directory = self.store / tree_check_shadow.DIRECTORY / "records"
        found = [json.loads(path.read_text()) for path in directory.glob("*.json")] if directory.is_dir() else []
        return sorted(found, key=lambda record: record["sequence"])

    def kept_results(self) -> tuple[Path, dict]:
        [path] = sorted((self.store / tree_check_shadow.DIRECTORY).glob("code-*.json"))
        return path, json.loads(path.read_text())

    def scan_again(self, **options) -> subprocess.CompletedProcess:
        """Another check of the tree with something no rule reads per file changed: it scans again (its whole-tree
        key differs) while every file's results stand. `Cargo.lock` is such a file; a Markdown document is not, as
        the dated-comment rule reads every one."""
        self.repository.write("Cargo.lock", f"lock v1, check {len(self.records())}\n")
        return self.kept(**options)


class ShadowTests(ShadowTestCase):
    def test_a_scan_reuses_kept_results_for_unchanged_files_and_rescans_changed_ones(self) -> None:
        self.populate()
        first = self.kept()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        [record] = self.records()
        self.assertGreater(record["results"], 0)
        self.assertEqual((record["reused"], record["scanned"]), (0, record["results"]), record)
        self.assertEqual(self.shadow_lines(first), [tree_check_shadow.REUSE_WORDS.format(**record)])
        self.assertEqual(first.stdout, self.command().stdout, "the pair cache changes nothing the check says")
        second = self.scan_again()
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertEqual(self.kept_line(second), [], "the tree changed: the check ran with pair reuse")
        record = self.records()[-1]
        self.assertEqual((record["reused"], record["scanned"]), (record["results"], 0), record)
        self.repository.write("core/tool.py", memo.PASSING_TOOL)
        third = self.kept()
        record = self.records()[-1]
        self.assertEqual(third.returncode, 0, third.stdout + third.stderr)
        self.assertGreater(record["reused"], 0)
        self.assertGreater(record["scanned"], 0)
        self.assertEqual(record["reused"] + record["scanned"], record["results"], record)

    def test_cached_findings_are_preserved_and_shadow_observe_still_detects_differences(self) -> None:
        self.populate()
        self.repository.write("core/tool.py", memo.IN_PLACE)
        failed = self.kept()
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertIn(memo.REFUSED_WRITE, failed.stdout)
        again = self.scan_again()
        self.assertEqual(again.returncode, 1, again.stdout + again.stderr)
        self.assertIn(memo.REFUSED_WRITE, again.stdout)
        record = self.records()[-1]
        self.assertEqual(record["reused"], record["results"], record)
        self.repository.write("core/tool.py", memo.PASSING_TOOL)
        fixed = self.kept()
        self.assertEqual(fixed.returncode, 0, fixed.stdout + fixed.stderr)
        self.assertGreater(self.records()[-1]["scanned"], 0)
        shadow = tree_check_shadow.Shadow(self.store, code="b" * 64)
        contents = {"core/a.py": b"x = 1\n"}
        shadow.observe(contents, {"rule": {}}, {"rule": {"core/a.py": tree_check_shadow_outcome([])}})
        diff_report = shadow.observe(
            contents, {"rule": {}}, {"rule": {"core/a.py": tree_check_shadow_outcome([("finding", "rule")])}}
        )
        self.assertEqual((diff_report["compared"], diff_report["differ"], diff_report["differences"]),
                         (1, 1, [["rule", "core/a.py"]]))

    def test_a_check_by_hand_keeps_and_compares_nothing(self) -> None:
        self.populate()
        scanned = self.command(environment={**self.environment, "SEEDDESK_PROOF_STORE": os.fspath(self.store),
                                             "SEEDDESK_TREE_CHECK_CACHE": os.fspath(self.store)})
        self.assertEqual(scanned.returncode, 0, scanned.stdout + scanned.stderr)
        self.assertEqual(self.shadow_lines(scanned), [])
        self.assertFalse((self.store / tree_check_shadow.DIRECTORY).exists())

    def test_a_check_that_only_takes_keeps_and_compares_nothing(self) -> None:
        # The Flake Gate's check only takes a pass a gate kept (`check --kept STORE --take-only`): its program reads
        # what no key holds before its check, so it keeps no result either.
        self.populate()
        scanned = self.kept("--take-only")
        self.assertEqual(scanned.returncode, 0, scanned.stdout + scanned.stderr)
        self.assertEqual(self.shadow_lines(scanned), [])
        self.assertFalse((self.store / tree_check_shadow.DIRECTORY).exists())

    def test_a_check_that_takes_a_kept_pass_scans_nothing_and_compares_nothing(self) -> None:
        self.populate()
        self.kept()
        taken = self.kept()
        self.assertEqual(len(self.kept_line(taken)), 1)
        self.assertEqual(self.shadow_lines(taken), [])
        self.assertEqual(len(self.records()), 1)

    def test_a_fault_in_the_pair_cache_never_changes_the_verdict(self) -> None:
        import test_jobs
        self.populate()
        self.repository.write("core/tool.py", memo.IN_PLACE)
        for method in ("prepare", "finish"):
            for fault in (OSError("the store is full"), ValueError("a damaged document"), RecursionError("deep")):
                with self.subTest(method=method, fault=type(fault).__name__), self.in_process() as kept, \
                        mock.patch.object(tree_check_shadow.Shadow, method, side_effect=fault):
                    errors = io.StringIO()
                    with contextlib.redirect_stderr(errors):
                        status, output = self.check_in_process(kept)
                    self.assertEqual(status, 1, output)
                    self.assertIn(memo.REFUSED_WRITE, output)
                    self.assertEqual([line for line in errors.getvalue().splitlines()
                                      if line.startswith("Tree check shadow")],
                                     [tree_check_shadow.FAULT_WORDS])
        self.assertIsNotNone(test_jobs)

    def test_the_summary_sums_every_check(self) -> None:
        self.populate()
        self.kept()
        self.scan_again()
        program = private_checker() / "scripts/tree_check_shadow.py"
        summary = subprocess.run([sys.executable, "-I", "-B", os.fspath(program), "summary", os.fspath(self.store)],
                                 capture_output=True, text=True, check=False, timeout=60)
        self.assertEqual(summary.returncode, 0, summary.stderr)
        records = self.records()
        self.assertIn(f"{len(records)} checks", summary.stdout)
        self.assertIn(f"{sum(record.get('reused', 0) for record in records)} reused", summary.stdout)
        self.assertIn("0 differ", summary.stdout)


class KeyTests(ShadowTestCase):

    def shadow(self, **options) -> tree_check_shadow.Shadow:
        return tree_check_shadow.Shadow(self.store, code=options.pop("code", "a" * 64))

    def test_another_code_compares_nothing_kept_for_the_old(self) -> None:
        observed = {"/checker/scripts/rule.py": ("1" * 64, (), None), "/checker/scripts/other.py": ("2" * 64, (), None),
                    "/checker/core/lib.rs": ("3" * 64, (), None), "/checker/scripts": ("directory", ())}
        base = tree_check_shadow.code_key(observed, Path("/checker"), "3.12.3 (main)")
        variants = {
            "a script": tree_check_shadow.code_key({**observed, "/checker/scripts/rule.py": ("4" * 64, (), None)},
                                                   Path("/checker"), "3.12.3 (main)"),
            "a new script": tree_check_shadow.code_key({**observed, "/checker/scripts/new.py": ("5" * 64, (), None)},
                                                       Path("/checker"), "3.12.3 (main)"),
            "the interpreter": tree_check_shadow.code_key(observed, Path("/checker"), "3.12.4 (main)"),
        }
        self.assertEqual(len({base, *variants.values()}), len(variants) + 1, variants)
        # A file the check does not run is no code.
        self.assertEqual(tree_check_shadow.code_key({**observed, "/checker/core/lib.rs": ("6" * 64, (), None)},
                                                    Path("/checker"), "3.12.3 (main)"), base)
        contents = {"core/a.py": b"x = 1\n"}
        found = {"rule": {"core/a.py": tree_check_shadow_outcome([])}}
        self.shadow(code=base).observe(contents, {"rule": {}}, found)
        report = self.shadow(code=variants["a script"]).observe(contents, {"rule": {}}, found)
        self.assertEqual((report["compared"], report["results"]), (0, 1))

    def test_another_settled_context_compares_nothing_and_one_that_cannot_be_read_keeps_nothing(self) -> None:
        contents = {"core/a.py": b"x = 1\n", "core/b.py": b"y = 2\n"}
        found = {"rule": {path: tree_check_shadow_outcome([]) for path in contents}}
        self.shadow().observe(contents, {"rule": {"known": frozenset({"a", "b"})}}, found)
        same = self.shadow().observe(contents, {"rule": {"known": frozenset({"b", "a"})}}, found)
        self.assertEqual(same["compared"], 2, "the same settled context in another order")
        other = self.shadow().observe(contents, {"rule": {"known": frozenset({"a"})}}, found)
        self.assertEqual(other["compared"], 0)
        unread = self.shadow().observe(contents, {"rule": {"known": object()}}, found)
        self.assertEqual((unread["results"], unread["unkept"]), (0, 2))

    def test_a_result_is_held_by_what_it_said_or_raised(self) -> None:
        digests = {tree_check_shadow.result_digest(outcome) for outcome in (
            tree_check_shadow_outcome([]), tree_check_shadow_outcome([("finding", "rule")]),
            tree_check_shadow_outcome([("finding", "other rule")]), tree_check_shadow_outcome(error=ValueError("one")),
            tree_check_shadow_outcome(error=ValueError("two")), tree_check_shadow_outcome(error=SyntaxError("one")))}
        self.assertEqual(len(digests), 6)


def tree_check_shadow_outcome(result=None, error=None):
    import tree_scan
    return tree_scan.Outcome(result, error)


if __name__ == "__main__":
    unittest.main()

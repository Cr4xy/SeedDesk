"""Portable cleanup policy, producer/consumer contract and interruption races."""
import contextlib
from collections import Counter
import gzip
import hashlib
import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time
import unittest
from unittest import mock

import background_maintenance as maintenance
import diagnostic_cleanup as cleanup
import diagnostic_lifetime as lifetime
import atomic_file
import evidence_archive as archive
from repo_test_support import (
    add_worktree,
    capture_streams,
    commit_all,
    init_git_repo,
    patch_attrs,
    read_json,
    read_jsonl,
    temp_dir,
    write_file,
    write_json,
)

SCRIPT = Path(cleanup.__file__).resolve()
#: When a scheduled pass runs in these tests.
TICK = 100_000


class Clock:

    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def __getattr__(self, name):
        return getattr(time, name)


class Ahead:
    """`time` as the cleanup sees it, `days` later than now: what the age
    rules compare with, when a test cannot make a file's status change old."""

    def __init__(self, days):
        self.offset = days * 86400 * 10**9

    def time_ns(self):
        return time.time_ns() + self.offset

    def __getattr__(self, name):
        return getattr(time, name)


class RunsFixture(unittest.TestCase):
    """102 sealed successful runs, ten days old, in a fresh repository."""

    def setUp(self):
        self.base = temp_dir(self)
        self.root = self.base / "arbitrary repository"
        init_git_repo(self.root, branch=None, user_name="Fixture", user_email="fixture@example.invalid")
        for leaf in (".git/seeddesk/mutator-chats", ".git/seeddesk/mutator-gate-logs",
                     "tests/vm/artifacts", ".artifacts/vm-observations", ".artifacts/vm-margins"):
            (self.root / leaf).mkdir(parents=True, exist_ok=True)
        self.runs = []
        for index in range(102):
            name = f"desktop-00000000-0000-4000-8000-{index:012x}"
            run = self.root / ".artifacts/vm-observations" / name
            run.mkdir()
            margins = self.root / ".artifacts/vm-margins" / name
            margins.mkdir()
            documents = {
                run / "observation-provenance.json": dict(schema=1, standing="diagnostic_only", workload="desktop",
                    source_fingerprint="unchanged", finished_source_fingerprint="unchanged", planned_cases=["menu"]),
                run / "observation-summary.json": dict(schema=1, operations=[]),
                margins / "margins.json": dict(schema=1, kind="vm-margins", mode="desktop", outcome="passed",
                    standing="focused", selected_case="menu", planned_cases=["menu"]),
            }
            for path, value in documents.items():
                write_json(path, value, indent=None)
            raw = run / lifetime.RAW
            with atomic_file.replacing(raw, "wb") as output:
                output.write(b'{"status":"passed"}\n' + b'x' * 65536)
                output.truncate(1024 * 1024)
            stamp = time.time_ns() - 10 * 86400 * 10**9 + index * 10**9
            for path in [raw, *documents]:
                os.utime(path, ns=(stamp, stamp))
            with mock.patch.object(lifetime.time, "time_ns", return_value=stamp):
                lifetime.complete_trace(run, margins / "margins.json")
            os.utime(run / lifetime.COMPLETION, ns=(stamp, stamp))
            self.runs.append(run)
        self.report_count = 0

    def raw(self, index=0):
        return self.runs[index] / lifetime.RAW

    def margins(self, run):
        return self.root / ".artifacts/vm-margins" / run.name / "margins.json"

    def journal_events(self):
        return read_jsonl(self.root / ".git/seeddesk/diagnostic-cleanup/events.jsonl")

    def run_cleanup(self, apply=True, expected=0, extra=()):
        report = self.base / f"report-{self.report_count}"
        self.report_count += 1
        command = [sys.executable, "-B", str(SCRIPT), "--root", str(self.root), "--report-dir", str(report), *extra]
        if apply:
            command.append("--apply")
        result = subprocess.run(command, text=True, capture_output=True)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return report, json.loads(result.stdout)

    def invoke_module(self):
        report = self.base / f"module-report-{self.report_count}"
        self.report_count += 1
        args = ["--root", str(self.root), "--report-dir", str(report), "--apply"]
        with mock.patch.object(cleanup.os, "nice"), capture_streams() as (output, _):
            status = cleanup.main(args)
        return status, json.loads(output.getvalue()), report

    def invoke_with_append_hook(self, event_name, *, error=None, action=None, after=False, once=False):
        original = cleanup.append
        fired = False

        def hooked(output, record):
            nonlocal fired
            if after:
                original(output, record)
            if record.get("event") == event_name and (not once or not fired):
                fired = True
                if error is not None:
                    raise error
                if action is not None:
                    action()
            if not after:
                original(output, record)

        with mock.patch.object(cleanup, "append", hooked):
            return self.invoke_module()

    def run_child_script(self, program, *args):
        return subprocess.run(
            [sys.executable, "-B", "-c", program, *args],
            env={**os.environ, "PYTHONPATH": str(SCRIPT.parent)},
            text=True, capture_output=True, timeout=30,
        )

    def scheduled(self, during=None):
        """One diagnostics pass the real schedule starts, run in this process:
        when the schedule makes the next one due, and what the pass printed.
        `during(record)` sees every record the pass writes, once."""
        printed = []
        def run(collector, command):
            if collector != "diagnostics":
                return dict(status=0, output="{}\n")
            report = self.base / f"scheduled-report-{self.report_count}"
            self.report_count += 1
            original = cleanup.append
            def observed(output, record):
                original(output, record)
                if during is not None and output.audit_path == report / "events.jsonl":
                    during(record)
            with mock.patch.object(cleanup, "append", observed), mock.patch.object(cleanup.os, "nice"), \
                    capture_streams() as (output, _):
                status = cleanup.main([*command[3:], "--report-dir", str(report)])
            printed.append(json.loads(output.getvalue()))
            return dict(status=status, output=output.getvalue())
        maintenance.tick(self.root, now=TICK - maintenance.START_DELAY, run=run)
        maintenance.tick(self.root, now=TICK, run=run)
        (result,) = printed
        state = read_json(self.root / ".git/seeddesk/maintenance/diagnostics.json")
        return state["due"], result


class CleanupTests(RunsFixture):
    def test_exact_deletions_have_write_ahead_and_completion_records(self):
        report, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)
        records = read_jsonl(report / "removed-files.jsonl")
        self.assertEqual({r["path"] for r in records}, {str(self.raw(0)), str(self.raw(1))})
        events = read_jsonl(report / "events.jsonl")
        for row in records:
            self.assertFalse(Path(row["path"]).exists())
            with archive.read_evidence(Path(row['path'])) as source:
                self.assertEqual(len(source.read()), row['bytes'])
            self.assertEqual([e["event"] for e in events if e.get("path") == row["path"]], ["will_remove", "removed"])
            for key in ("file_identity", "evidence_signatures", "source_fingerprint", "bytes", "allocated_bytes", "intent_unix_ns", "removed_unix_ns", "reason"):
                self.assertIn(key, row)
        self.assertTrue(all((run / "observation-summary.json").exists() for run in self.runs))
        self.assertTrue(all(self.raw(i).exists() for i in range(2, 102)))

    def test_dry_run_changes_no_input(self):
        before = {p: p.lstat() for p in (self.root / ".artifacts").rglob("*") if p.is_file()}
        report, result = self.run_cleanup(apply=False)
        self.assertEqual(result["candidate_files"], 2)
        self.assertTrue(all(p.exists() and p.stat().st_mtime_ns == s.st_mtime_ns for p, s in before.items()))
        self.assertEqual((report / "removed-files.jsonl").read_text(), "")

    def test_failure_pin_lease_reference_and_unknown_file_are_preserved(self):
        write_file(self.runs[0] / ".keep", "")
        write_file(self.root / "tests/vm/artifacts" / ("." + self.runs[1].name + ".lease"), "")
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)

    def test_failed_outcome_is_not_a_success(self):
        for run in self.runs[:2]:
            path = self.margins(run)
            data = read_json(path); data["outcome"] = "failed"
            write_json(path, data, indent=None)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)

    def test_missing_completion_never_infers_abandonment(self):
        for run in self.runs:
            (run / lifetime.COMPLETION).unlink()
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue(all(self.raw(i).exists() for i in range(102)))

    def test_archived_chat_reference_preserves_run(self):
        store = self.root / ".git/seeddesk/mutator-chats"
        write_file(store / "chat.archived", "")
        write_json(store / "chat.jsonl", {"text": self.runs[0].name + " " + self.runs[1].name}, indent=None)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)

    def test_absolute_store_reference_abstains(self):
        write_file(self.root / ".git/seeddesk/mutator-chats/chat.jsonl", str(self.runs[0].parent))
        _, result = self.run_cleanup(expected=1)
        self.assertEqual(result["archived_files"], 0)

    def test_symlink_and_hardlink_never_deleted(self):
        self.raw().unlink()
        self.raw().symlink_to(self.raw(5))
        os.link(self.raw(1), self.base / "other-name")
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue(self.raw().is_symlink())

    def test_symlinked_parent_never_redirects_cleanup(self):
        moved = self.base / "observations"
        self.runs[0].parent.rename(moved)
        (self.root / ".artifacts/vm-observations").symlink_to(moved, target_is_directory=True)
        _, result = self.run_cleanup(expected=1)
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue((moved / self.runs[0].name / lifetime.RAW).exists())

    def test_live_writer_lock_skips_that_trace(self):
        with self.raw().open("rb") as source:
            fcntl.flock(source, fcntl.LOCK_EX)
            _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 1)
        self.assertEqual(result["skipped_files"], 1)
        self.assertTrue(self.raw().exists())

    def test_consumer_lifetime_and_durable_pin(self):
        token = lifetime.pin_trace(self.runs[0])
        with lifetime.consume_trace(self.runs[1]) as source:
            self.assertEqual(source.read(1), b"{")
            _, result = self.run_cleanup()
            self.assertEqual(result["archived_files"], 0)
        lifetime.unpin_trace(self.runs[0], token)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)

    def test_recent_trace_is_preserved(self):
        os.utime(self.raw(), None)
        _, result = self.run_cleanup()
        self.assertTrue(self.raw().exists())

    def test_missing_reference_store_abstains(self):
        (self.root / ".git/seeddesk/mutator-chats").rmdir()
        _, result = self.run_cleanup(expected=1)
        self.assertEqual(result["archived_files"], 0)

    def test_audit_write_failure_prevents_unlink(self):
        status, result, _ = self.invoke_with_append_hook(
            "will_remove", error=OSError("simulated full audit filesystem")
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue(self.raw().exists())

    def test_changed_file_after_planning_is_retained(self):
        original = cleanup.plan
        def changed(root):
            result = original(root)
            os.utime(self.raw(), None)
            return result
        with mock.patch.object(cleanup, "plan", changed):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertEqual(result["archived_files"], 1)
        self.assertTrue(self.raw().exists())

    def test_reference_resurvey_failure_stops_whole_pass(self):
        original = cleanup.referenced_runs
        calls = 0
        def uncertain(root):
            nonlocal calls
            calls += 1
            if calls == 3:
                raise lifetime.Keep("simulated concurrent chat update")
            return original(root)
        with mock.patch.object(cleanup, "referenced_runs", uncertain):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 1)
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue(self.raw(0).exists())
        self.assertTrue(self.raw(1).exists())

    def test_new_unrelated_reference_file_does_not_starve_cleanup(self):
        original = cleanup.plan
        def changed(root):
            result = original(root)
            write_file(root / ".git/seeddesk/mutator-chats/new.jsonl", "new reference")
            return result
        with mock.patch.object(cleanup, "plan", changed):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertEqual(result["archived_files"], 2)

    def test_new_reference_at_final_revalidation_protects_its_candidate(self):
        original = cleanup.referenced_runs
        calls = 0
        def publish(root):
            nonlocal calls
            calls += 1
            if calls == 3:
                # Model a document writer, which does not hold a transcript
                # publication lock. The final survey must use the new set.
                write_file(root / ".git/seeddesk/mutator-chats/new.jsonl", self.runs[0].name)
            return original(root)
        with mock.patch.object(cleanup, "referenced_runs", publish):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertTrue(self.raw(0).exists())
        self.assertEqual(result["archived_files"], 1)

    def test_publication_lock_excludes_a_real_concurrent_reference_writer(self):
        lock = self.root / '.git/seeddesk/diagnostic-references.lock'
        with cleanup.reference_lock(self.root):
            result = subprocess.run([sys.executable, '-c',
                'import fcntl,sys; f=open(sys.argv[1], "r+"); '
                'fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)', str(lock)], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b'BlockingIOError', result.stderr)
        child = subprocess.Popen([sys.executable, '-c',
            'import fcntl,sys; f=open(sys.argv[1], "r+"); fcntl.flock(f, fcntl.LOCK_EX); '
            'print("ready", flush=True); sys.stdin.read(1)', str(lock)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            self.assertEqual(child.stdout.readline(), b'ready\n')
            with self.assertRaisesRegex(lifetime.Keep, 'publication is busy'):
                with cleanup.reference_lock(self.root):
                    self.fail('collector entered while writer owned the lock')
        finally:
            child.communicate(b'x', timeout=30)

    def test_reviewed_plan_cannot_expand_deletions(self):
        preview, _ = self.run_cleanup(apply=False)
        reviewed = read_json(preview / "plan.json")
        reviewed["candidates"] = reviewed["candidates"][:1]
        path = write_json(self.base / "reviewed.json", reviewed, indent=None)
        _, result = self.run_cleanup(extra=("--reviewed-plan", str(path)))
        self.assertEqual(result["archived_files"], 1)

    def test_rare_scenario_history_survives_mode_retention(self):
        for run in self.runs[:2]:
            margin = self.margins(run)
            for path in (run / "observation-provenance.json", margin):
                stamp = path.stat().st_mtime_ns
                data = read_json(path); data["planned_cases"] = ["rare-scenario"]
                write_json(path, data, indent=None); os.utime(path, ns=(stamp, stamp))
            (run / lifetime.COMPLETION).unlink()
            with mock.patch.object(lifetime.time, "time_ns", return_value=stamp):
                lifetime.complete_trace(run, margin)
            os.utime(run / lifetime.COMPLETION, ns=(stamp, stamp))
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)

    def test_discovers_clone_from_nested_working_directory(self):
        nested = self.root / "arbitrary/subdirectory"; nested.mkdir(parents=True)
        result = subprocess.run([sys.executable, "-B", str(SCRIPT), "--report-dir", str(self.base / "discovered")], cwd=nested, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["candidate_files"], 2)

    def test_explicit_clone_elsewhere_with_spaces(self):
        moved = self.base / "another clone location"
        self.root.rename(moved); self.root = moved
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)

    def test_clean_clone_without_generated_state_is_noop(self):
        shutil.rmtree(self.root / ".artifacts"); shutil.rmtree(self.root / ".git/seeddesk")
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)
        self.assertEqual(result["candidate_files"], 0)

    def test_separate_git_directory_is_discovered(self):
        common = self.base / "separate git metadata"
        (self.root / ".git").rename(common)
        write_file(self.root / ".git", "gitdir: " + str(common) + "\n")
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)

    def test_linked_worktree_does_not_redirect_to_main_clone(self):
        write_file(self.root / "tracked.txt", "fixture")
        commit_all(self.root, "fixture")
        linked = add_worktree(self.root, self.base / "linked", detach=True)
        result = subprocess.run([sys.executable, "-B", str(SCRIPT), "--apply"], cwd=linked, text=True, capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("linked worktrees are protected", result.stderr)
        self.assertTrue(self.raw().exists())

    def test_interruption_after_intent_reconciles_present_without_claiming_removal(self):
        status, _, _ = self.invoke_with_append_hook("will_remove", error=KeyboardInterrupt(), after=True, once=True)
        self.assertEqual(status, 1)
        self.assertTrue(self.raw(1).exists())
        self.run_cleanup(apply=False)
        events = self.journal_events()
        self.assertEqual([e["reconciliation_outcome"] for e in events if e["event"] == "reconciled"], ["present_unchanged"])

    def test_crash_after_unlink_is_absent_unconfirmed_and_preserves_evidence(self):
        status, _, _ = self.invoke_with_append_hook("removed", error=KeyboardInterrupt())
        self.assertEqual(status, 1)
        self.run_cleanup(apply=False)
        events = self.journal_events()
        self.assertEqual([e["reconciliation_outcome"] for e in events if e["event"] == "reconciled"], ["absent_unconfirmed"])
        self.assertFalse(any(e["event"] == "removed" for e in events))
        self.assertTrue(all((run / "observation-provenance.json").exists() for run in self.runs))

    def test_busy_pass_never_waits_or_deletes(self):
        store = self.root / ".git/seeddesk/diagnostic-cleanup"; store.mkdir()
        with cleanup.pass_lock(store):
            _, result = self.run_cleanup(expected=1)
        self.assertIn("busy", result["stopped_conservatively"])
        # The schedule retries a busy pass within minutes, not the next day.
        self.assertEqual(result["unfinished"], "busy")
        self.assertTrue(self.raw().exists())

    def test_a_busy_publication_lock_is_retried_rather_than_waited_out_for_a_day(self):
        with cleanup.reference_lock(self.root):
            _, result = self.run_cleanup(expected=1)
        self.assertIn("busy", result["stopped_conservatively"])
        self.assertEqual(result["unfinished"], "busy")
        self.assertTrue(self.raw().exists())

    def test_bounded_removal_count(self):
        with mock.patch.object(cleanup, "MAX_REMOVALS", 1):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertEqual(result["archived_files"], 1)
        self.assertEqual(result["candidate_files"], 2)
        self.assertEqual((result["unfinished"], result["budget"]), ("budget", "removals"))

    def test_a_pass_that_removed_everything_eligible_is_finished(self):
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)
        self.assertNotIn("unfinished", result)

    def test_a_pass_its_time_ran_out_on_is_continued_within_a_minute(self):
        """Previously, a pass removed 57 of 7,588 eligible traces before its
        time ran out, and the schedule made the next one due a day later."""
        clock = Clock()
        def slow(record):
            if record["event"] == "removed":
                clock.now += cleanup.PASS_SECONDS
        with mock.patch.object(cleanup, "time", clock):
            due, result = self.scheduled(slow)
        self.assertEqual(due, TICK + maintenance.FOLLOW_UP)
        self.assertEqual((result["archived_files"], result["candidate_files"]), (1, 2))
        self.assertEqual((result["unfinished"], result["budget"]), ("budget", "time"))
        # It ended between two removals, with nothing left to reconcile.
        self.assertNotIn("stopped_conservatively", result)
        self.assertEqual(sum(self.raw(i).exists() for i in range(2)), 1)

    def signal_on_second_intent(self, signum):
        intents = 0

        def on_record(record):
            nonlocal intents
            if record["event"] == "will_remove":
                intents += 1
                if intents == 2:
                    signal.raise_signal(signum)

        return self.scheduled(on_record)

    def test_a_pass_its_alarm_ended_after_a_removal_is_continued_within_a_minute(self):
        due, result = self.signal_on_second_intent(signal.SIGALRM)
        self.assertEqual(due, TICK + maintenance.FOLLOW_UP)
        self.assertEqual(result["archived_files"], 1)
        self.assertEqual((result["unfinished"], result["budget"]), ("budget", "time"))
        self.assertIn("expired", result["stopped_conservatively"])
        # The removal it stopped in keeps its trace for the next pass to reconcile.
        self.assertEqual(sum(self.raw(i).exists() for i in range(2)), 1)

    def test_an_interrupted_pass_waits_for_its_cadence_whatever_it_removed(self):
        due, result = self.signal_on_second_intent(signal.SIGTERM)
        self.assertEqual(due, TICK + maintenance.CADENCE["diagnostics"])
        self.assertEqual(result["archived_files"], 1)
        self.assertNotIn("unfinished", result)
        self.assertIn("interrupted", result["stopped_conservatively"])
        self.assertEqual(sum(self.raw(i).exists() for i in range(2)), 1)

    def test_a_survey_that_failed_after_a_removal_waits_for_its_cadence(self):
        original = cleanup.referenced_runs
        archived = False
        def observed(record):
            nonlocal archived
            if record['event'] == 'removed':
                archived = True
        def uncertain(root):
            if archived:
                raise lifetime.Keep("simulated concurrent chat update")
            return original(root)
        with mock.patch.object(cleanup, "referenced_runs", uncertain):
            due, result = self.scheduled(observed)
        self.assertEqual(due, TICK + maintenance.CADENCE["diagnostics"])
        self.assertEqual(result["archived_files"], 1)
        self.assertNotIn("unfinished", result)
        self.assertIn("concurrent chat update", result["stopped_conservatively"])

    def test_a_pass_whose_time_ran_out_before_any_removal_waits_for_its_cadence(self):
        """Otherwise a pass that cannot get anywhere would run every minute."""
        clock = Clock()
        def slow(record):
            if record["event"] == "started":
                clock.now += cleanup.PASS_SECONDS
        with mock.patch.object(cleanup, "time", clock):
            due, result = self.scheduled(slow)
        self.assertEqual(due, TICK + maintenance.CADENCE["diagnostics"])
        self.assertEqual((result["archived_files"], result["candidate_files"]), (0, 2))
        self.assertNotIn("unfinished", result)
        self.assertTrue(all(self.raw(i).exists() for i in range(102)))

    def test_a_reference_store_that_changes_while_surveyed_stops_the_pass(self):
        """A survey walks to each reference directory once rather than once a
        file, and still never removes anything on a mixed snapshot."""
        store = self.root / ".git/seeddesk/mutator-chats"
        transcript = store / "chat.jsonl"
        def rewritten():
            with transcript.open("a") as output:
                output.write(" and more")
        def added():
            write_file(store / "new.jsonl", "a new transcript")
        def replaced():
            copy = self.base / "replacement"
            shutil.copytree(store, copy)
            store.rename(self.base / "replaced")
            copy.rename(store)
        for change, reason in ((rewritten, "reference survey changed"),
                               (added, "reference directory changed"),
                               (replaced, "reference directory changed")):
            with self.subTest(change=change.__name__):
                write_file(transcript, "a transcript")
                original = cleanup.scan
                def meanwhile(path, absolute):
                    found = original(path, absolute)
                    if path.name == transcript.name:
                        change()
                    return found
                # Without the warm-up every file is read under the publication lock.
                with patch_attrs(cleanup, warm_reference_cache=lambda root: None, scan=meanwhile):
                    status, result, _ = self.invoke_module()
                self.assertEqual(status, 1)
                self.assertEqual(result["stopped_conservatively"], reason)
                self.assertEqual(result["archived_files"], 0)
        self.assertTrue(all(self.raw(i).exists() for i in range(102)))

    def test_a_chat_directory_of_more_entries_than_the_old_bound_is_still_surveyed(self):
        """Previously, the chat directory held 31,321 entries, 4,245 of them
        transcripts and records; a bound on the whole listing refused every
        pass."""
        store = self.root / ".git/seeddesk/mutator-chats"
        marker = write_file(store / "0.lock", "")
        for number in range(1, 20_001):
            os.link(marker, store / f"{number}.lock")
        write_json(store / "chat.jsonl", {"text": self.runs[0].name}, indent=None)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 1)
        self.assertTrue(self.raw(0).exists())
        self.assertFalse(self.raw(1).exists())

    def test_an_observation_directory_of_more_runs_than_the_old_bound_is_still_planned(self):
        """A pass removes only a run's raw trace, so the directory only grows:
        a listing refused past 20,000 runs would have stopped every pass for
        good, and one four-day period alone left 10,345."""
        template = self.base / "removed-run"
        template.mkdir()
        sealed = self.runs[0]
        for leaf in ("observation-summary.json", "observation-provenance.json", lifetime.COMPLETION):
            shutil.copyfile(sealed / leaf, template / leaf)
        observations = self.root / ".artifacts/vm-observations"
        for number in range(20_001):
            run = observations / f"desktop-00000000-0000-4000-9000-{number:012x}"
            run.mkdir()
            for leaf in template.iterdir():
                os.link(leaf, run / leaf.name)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 2)
        self.assertEqual(result["kept_reasons"]["raw trace already removed"], 20_001)

    def test_a_run_with_nothing_left_to_remove_costs_its_pass_no_evidence_read(self):
        """Every pass read and hashed the evidence of every run there ever
        was, including the runs whose raw trace an earlier pass removed."""
        self.run_cleanup()
        (self.runs[2] / lifetime.COMPLETION).unlink()
        original = cleanup.evidence
        read = []
        def counted(root, directory, *rest):
            read.append(directory.name)
            return original(root, directory, *rest)
        with mock.patch.object(cleanup, "evidence", counted):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0, result)
        self.assertEqual(sorted(read), sorted(run.name for run in self.runs[3:]))
        self.assertEqual(result["kept_reasons"]["raw trace already removed"], 2)
        self.assertEqual(result["kept_reasons"]["producer completion is absent"], 1)

    def test_a_transcript_larger_than_the_old_bounds_is_surveyed_across_its_chunks(self):
        transcript = self.root / ".git/seeddesk/mutator-chats/chat.jsonl"
        name = self.runs[0].name.encode()
        with atomic_file.replacing(transcript, "wb") as output:
            # Sparse beyond the old 64 MiB bound; the run's name straddles
            # the boundary between two chunks.
            output.seek(cleanup.SCAN_CHUNK - len(name) // 2)
            output.write(name)
            output.truncate(64 * 1024 * 1024 + 1)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 1)
        self.assertTrue(self.raw(0).exists())
        self.assertFalse(self.raw(1).exists())

    def test_unchanged_references_are_read_without_the_publication_lock(self):
        """Every transcript and gate-log write waits for that lock."""
        write_file(self.root / ".git/seeddesk/mutator-chats/chat.jsonl", "a transcript")
        write_file(self.root / ".git/seeddesk/mutator-gate-logs/chat.gate-1.log", "a gate log")
        held = []
        reads = []
        original_lock, original_scan = cleanup.reference_lock, cleanup.scan

        @contextlib.contextmanager
        def lock(root):
            with original_lock(root):
                held.append(True)
                try:
                    yield
                finally:
                    held.pop()

        def scan(path, absolute):
            reads.append((path.name, bool(held)))
            return original_scan(path, absolute)

        with patch_attrs(cleanup, reference_lock=lock, scan=scan):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertEqual(result["archived_files"], 2)
        self.assertIn(("chat.jsonl", False), reads)
        self.assertIn(("chat.gate-1.log", False), reads)
        self.assertEqual([name for name, locked in reads if locked], [])

    def test_a_settled_common_journal_is_set_aside_past_its_bound(self):
        journal = self.root / ".git/seeddesk/diagnostic-cleanup/events.jsonl"
        with mock.patch.object(cleanup, "MAX_REMOVALS", 1):
            self.invoke_module()
        first = journal.read_text()
        self.assertIn('"event": "removed"', first)
        # An intent nothing settled: the next pass reconciles from this
        # journal, so it stays where it is for that pass.
        unsettled = dict(event="will_remove", removal_id="0" * 32, path=str(self.raw(5)),
                         file_identity=lifetime.signature(self.raw(5).stat()))
        with journal.open("a") as output:
            output.write(json.dumps(unsettled) + "\n")
        with patch_attrs(cleanup, JOURNAL_BYTES=1, MAX_REMOVALS=1):
            self.invoke_module()
            self.assertFalse(journal.with_name("events.jsonl.1").exists())
            self.assertIn('"reconciliation_outcome": "present_unchanged"', journal.read_text())
            settled = journal.read_text()
            self.invoke_module()
        self.assertEqual(journal.with_name("events.jsonl.1").read_text(), settled)
        events = [row["event"] for row in read_jsonl(journal)]
        self.assertEqual(events[0], "started")
        self.assertNotIn("reconciled", events)

    def test_real_process_crash_reconciles_durable_intent(self):
        program = """
import os, sys
import diagnostic_cleanup as cleanup
original = cleanup.append
def crash(output, record):
    if record.get('event') == 'removed':
        os._exit(97)
    original(output, record)
cleanup.append = crash
cleanup.main(['--root', sys.argv[1], '--apply'])
"""
        child = self.run_child_script(program, str(self.root))
        self.assertEqual(child.returncode, 97, child.stderr)
        _, result = self.run_cleanup(apply=False)
        self.assertEqual(result["archived_files"], 0)
        events = self.journal_events()
        self.assertEqual([e["reconciliation_outcome"] for e in events if e["event"] == "reconciled"], ["absent_unconfirmed"])

    def test_crashed_reader_keeps_a_durable_investigation_pin(self):
        program = """
import os, sys
from pathlib import Path
from diagnostic_lifetime import consume_trace
with consume_trace(Path(sys.argv[1])):
    os._exit(98)
"""
        child = self.run_child_script(program, str(self.runs[0]))
        self.assertEqual(child.returncode, 98, child.stderr)
        self.assertEqual(len(list(self.runs[0].glob(".reader-*"))), 1)
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 1)
        self.assertTrue(self.raw().exists())

    def test_unknown_and_build_data_are_never_touched(self):
        protected = []
        for leaf in ("target/cache", ".cache/package-store", ".artifacts/generations/accepted",
                     ".artifacts/checkpoints/proof", "tests/vm/artifacts/failed/evidence",
                     ".git/seeddesk/attachments/picture", ".artifacts/vm-observations/unknown/file"):
            path = write_file(self.root / leaf, b"preserve this exact content")
            protected.append((path, lifetime.signature(path.stat())))
        self.run_cleanup()
        for path, before in protected:
            self.assertEqual(lifetime.signature(path.stat()), before)
            self.assertEqual(path.read_bytes(), b"preserve this exact content")

    def test_final_survey_raw_replacement_is_kept(self):
        original = cleanup.stable_survey
        calls = 0
        def changing(root, expected):
            nonlocal calls
            result = original(root, expected)
            calls += 1
            if calls == 2:
                write_file(self.raw(1), b"replacement")
            return result
        with mock.patch.object(cleanup, "stable_survey", changing):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 0)
        self.assertEqual(result["archived_files"], 1)
        self.assertEqual(self.raw(1).read_bytes(), b"replacement")

    def test_producer_independently_refuses_changed_source_and_unknown_standing(self):
        for index, (field, value) in enumerate((("finished_source_fingerprint", "changed"), ("standing", "unknown"))):
            with self.subTest(field=field):
                run = self.runs[index]
                margins = self.margins(run)
                (run / lifetime.COMPLETION).unlink()
                lifetime.complete_trace(run, margins)
                self.assertTrue((run / lifetime.COMPLETION).exists())
                (run / lifetime.COMPLETION).unlink()
                path = run / "observation-provenance.json"
                provenance = read_json(path)
                provenance[field] = value
                write_json(path, provenance, indent=None)
                with self.assertRaises(lifetime.Keep):
                    lifetime.complete_trace(run, margins)
                self.assertFalse((run / lifetime.COMPLETION).exists())

    def test_owned_checkout_ignores_foreign_git_environment(self):
        with mock.patch.dict(os.environ, {"GIT_DIR": str(self.base / "not-the-selected-git"),
                                          "GIT_WORK_TREE": str(self.base)}):
            self.assertEqual(cleanup.discover_root(self.root), self.root)

    def test_three_day_minimum_includes_completion(self):
        # Finish a valid trace now, although its data and summaries are old.
        run = self.runs[0]
        (run / lifetime.COMPLETION).unlink()
        lifetime.complete_trace(run, self.margins(run))
        _, result = self.run_cleanup()
        self.assertTrue(self.raw().exists())
        self.assertEqual(result["archived_files"], 2)

    def test_report_failure_after_unlink_stops_before_next_file(self):
        status, result, _ = self.invoke_with_append_hook(
            "removed", error=OSError("full audit disk after unlink")
        )
        self.assertEqual(status, 1)
        self.assertTrue(self.raw(0).exists())
        self.assertFalse(self.raw(1).exists())
        self.assertIn("audit disk", result["stopped_conservatively"])

    def test_missing_metadata_and_unknown_files_reduce_eligible_history(self):
        (self.runs[0] / "observation-summary.json").unlink()
        write_file(self.runs[1] / "unknown", "keep")
        _, result = self.run_cleanup()
        self.assertEqual(result["archived_files"], 0)

    def test_default_report_is_in_discovered_common_git_store(self):
        result = subprocess.run([sys.executable, "-B", str(SCRIPT), "--root", str(self.root)],
                                cwd=self.base, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = Path(json.loads(result.stdout)["report"])
        self.assertEqual(report.parent, self.root / ".git/seeddesk/diagnostic-cleanup")
        self.assertTrue((report / "plan.json").is_file())

    def test_pass_deadline_during_evidence_stops_the_whole_inventory(self):
        original = cleanup.evidence
        calls = 0
        def expire(*args):
            nonlocal calls
            calls += 1
            signal.raise_signal(signal.SIGALRM)
            return original(*args)
        with mock.patch.object(cleanup, "evidence", expire):
            status, result, _ = self.invoke_module()
        self.assertEqual(status, 1)
        self.assertEqual(calls, 1)
        self.assertEqual(result["archived_files"], 0)
        # Having removed nothing, it is not continued before its cadence.
        self.assertNotIn("unfinished", result)
        self.assertTrue(all(self.raw(i).exists() for i in range(102)))

    def test_sigterm_after_intent_stops_before_unlink(self):
        status, result, _ = self.invoke_with_append_hook(
            "will_remove", action=lambda: signal.raise_signal(signal.SIGTERM), after=True, once=True
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["archived_files"], 0)
        self.assertTrue(all(self.raw(i).exists() for i in range(102)))

    def test_checkout_does_not_require_ownership_of_its_parent_directory(self):
        original = lifetime.owned_stat
        parent_inode = self.base.stat().st_ino
        def shared_parent(metadata, directory=False, single_link=True):
            if directory and metadata.st_ino == parent_inode:
                raise lifetime.Keep("shared parent belongs to a different account")
            return original(metadata, directory, single_link)
        with mock.patch.object(lifetime, "owned_stat", shared_parent):
            self.assertEqual(cleanup.discover_root(self.root), self.root)
        with mock.patch.object(lifetime.os, "geteuid", return_value=os.geteuid() + 1):
            with self.assertRaises(lifetime.Keep):
                cleanup.discover_root(self.root)


class ExpiryTests(RunsFixture):
    """Raw VM traces of runs older than 30 days that nothing cites expire,
    as SeedDesk's maintainer decided. The fixture's 102 sealed runs were
    written now and dated ten days back; the pass sees them 40 days later."""

    def setUp(self):
        super().setUp()
        self.later = Ahead(40)

    def expire(self):
        with mock.patch.object(cleanup, "time", self.later):
            return self.invoke_module()

    def kept_evidence(self, run):
        return [run / "observation-summary.json", run / "observation-provenance.json",
                run / lifetime.COMPLETION, self.margins(run)]

    def test_an_old_trace_nothing_cites_expires_and_its_other_evidence_stays(self):
        status, result, report = self.expire()
        self.assertEqual(status, 0, result)
        self.assertEqual(result["removed_files"], 100)
        self.assertEqual(result["expiry_files"], 102)
        for index in range(100):
            self.assertFalse(self.raw(index).exists(), index)
            receipt = read_json(self.runs[index] / (lifetime.RAW + ".expired.json"))
            self.assertEqual((receipt["contract"], receipt["run"], receipt["expiry_days"]),
                             ("expired_raw_trace_v1", self.runs[index].name, 30))
            for path in self.kept_evidence(self.runs[index]):
                self.assertTrue(path.exists(), path)
        records = read_jsonl(report / "removed-files.jsonl")
        self.assertEqual(len(records), 100)
        self.assertTrue(all(record["expired"] and record["reason"] == cleanup.EXPIRY_RULE for record in records))
        self.assertEqual(result["unfinished"], "budget")
        _, result, _ = self.expire()
        self.assertEqual(result["removed_files"], 2)
        self.assertFalse(any(self.raw(i).exists() for i in range(102)))
        self.assertNotIn("unfinished", result)

    def test_a_mode_no_longer_run_keeps_no_hundred_old_traces(self):
        """Counted for ever, the newest 100 runs of a mode that stopped
        running kept their traces for ever."""
        with mock.patch.object(cleanup, "MAX_REMOVALS", 200):
            _, result, _ = self.expire()
        self.assertEqual(result["removed_files"], 102)
        self.assertNotIn("retained recent mode history", result["kept_reasons"])

    def test_a_cited_pinned_read_or_written_trace_never_expires(self):
        write_json(self.root / ".git/seeddesk/mutator-chats/chat.jsonl",
                   {"text": "see " + self.runs[0].name}, indent=None)
        write_file(self.root / ".git/seeddesk/mutator-gate-logs/gate.log", self.runs[1].name)
        lifetime.pin_trace(self.runs[2])
        write_file(self.root / "tests/vm/artifacts" / ("." + self.runs[3].name + ".lease"), "")
        with mock.patch.object(cleanup, "MAX_REMOVALS", 200), lifetime.consume_trace(self.runs[4]), \
                self.raw(5).open("rb") as writer:
            fcntl.flock(writer, fcntl.LOCK_EX)
            _, result, _ = self.expire()
        for index in range(6):
            self.assertTrue(self.raw(index).exists(), index)
            self.assertFalse((self.runs[index] / (lifetime.RAW + ".expired.json")).exists(), index)
        self.assertEqual(result["removed_files"], 96)

    def test_nothing_of_a_run_younger_than_30_days_goes(self):
        # One file of the run written within the window makes the run young.
        recent = time.time_ns() + 20 * 86400 * 10**9
        os.utime(self.runs[0] / "observation-summary.json", ns=(recent, recent))
        os.utime(self.margins(self.runs[1]), ns=(recent, recent))
        with mock.patch.object(cleanup, "MAX_REMOVALS", 200):
            _, result, _ = self.expire()
        self.assertTrue(self.raw(0).exists())
        self.assertTrue(self.raw(1).exists())
        self.assertEqual(result["removed_files"], 100)
        # Seen now rather than 40 days on, no run is old enough at all.
        _, result = self.run_cleanup()
        self.assertEqual(result["removed_files"], 0)
        self.assertEqual(result["expiry_files"], 0)

    def test_an_old_run_without_a_producer_contract_expires_by_age(self):
        """Runs from before the producer contract never record completion;
        the rule SeedDesk's maintainer set decides them by age alone."""
        (self.runs[0] / lifetime.COMPLETION).unlink()
        _, result, _ = self.expire()
        self.assertFalse(self.raw(0).exists())
        self.assertTrue((self.runs[0] / "observation-summary.json").exists())

    def test_a_citation_published_before_the_removal_keeps_the_trace(self):
        original = cleanup.referenced_runs
        calls = 0
        def publish(root):
            nonlocal calls
            calls += 1
            if calls == 2:
                # The final survey under the publication lock, for run 0.
                write_file(root / ".git/seeddesk/mutator-chats/new.jsonl", self.runs[0].name)
            return original(root)
        with mock.patch.object(cleanup, "referenced_runs", publish):
            _, result, report = self.expire()
        self.assertTrue(self.raw(0).exists())
        self.assertFalse((self.runs[0] / (lifetime.RAW + ".expired.json")).exists())
        events = read_jsonl(report / "events.jsonl")
        self.assertIn("kept_after_intent", [e["event"] for e in events if e.get("path") == str(self.raw(0))])
        self.assertEqual(result["removed_files"], 99)

    def test_a_chats_conversation_and_provider_state_are_never_touched(self):
        """A chat's conversation is never deleted,
        expired or put at risk. Files there named like the evidence this
        pass removes or compresses stay byte for byte, in every pass."""
        shared = self.root / ".git/seeddesk"
        protected = []
        for leaf in ("mutator-provider-state/" + "c" * 32 + "/codex/sessions/rollout.jsonl",
                     "mutator-provider-state/" + "c" * 32 + "/codex/" + lifetime.RAW,
                     "mutator-provider-state/" + "c" * 32 + "/claude/projects/mutator-" + "d" * 32 + ".log",
                     "mutator-provider-state/" + "c" * 32 + "/claude/" + self.runs[7].name + "/" + lifetime.RAW,
                     "mutator-chats/" + "c" * 32 + ".jsonl",
                     "mutator-chats/" + "c" * 32 + ".archived"):
            path = write_file(shared / leaf, b"conversation\n" * 4096)
            old = time.time_ns() - 60 * 86400 * 10**9
            os.utime(path, ns=(old, old))
            protected.append((path, lifetime.signature(path.stat())))
        (shared / "component-logs").mkdir()
        with mock.patch.object(cleanup, "MAX_REMOVALS", 200), \
                mock.patch.object(cleanup, "boot_time_ns", create=True, return_value=time.time_ns() + 10**12):
            _, result, _ = self.expire()
        self.assertEqual(result["removed_files"], 102)
        for path, before in protected:
            self.assertEqual(lifetime.signature(path.stat()), before, path)
            self.assertEqual(path.read_bytes(), b"conversation\n" * 4096)
        self.assertEqual(sorted(p.name for p in (shared / "mutator-provider-state").rglob("*") if p.is_file()),
                         sorted(path.name for path, _ in protected if "provider-state" in str(path)))


class EvidenceArchiveTests(unittest.TestCase):
    def setUp(self):
        self.root = temp_dir(self)
        self.path = self.root / 'evidence.log'
        self.payload = bytes(range(256)) * 1024 + b'final failure\x00\xff\n'
        write_file(self.path, self.payload)

    def archive(self, validate=lambda: None):
        from lock_context import LockPurpose
        with lifetime.trace_lock(self.path, LockPurpose.DIAGNOSTIC_TRACE_RETIRE) as (fd, _, _):
            return archive.archive_locked(self.path, fd, validate)

    def test_exact_binary_round_trip_search_and_unique_allocation(self):
        before = self.path.stat().st_blocks * 512
        result = self.archive()
        self.assertTrue(result['archived'])
        self.assertFalse(self.path.exists())
        with archive.read_evidence(self.path) as source:
            self.assertEqual(source.read(), self.payload)
        actual = sum(p.stat().st_blocks * 512 for p in self.root.iterdir())
        self.assertEqual(result['saved_allocated_bytes'], before - actual)
        output = subprocess.run([sys.executable, str(Path(archive.__file__)), 'search', str(self.path),
                                 'final failure'], capture_output=True, check=True)
        self.assertIn(b'final failure\x00\xff\n', output.stdout)

    def test_busy_writer_reader_and_hard_links_keep_original(self):
        with lifetime.consume_trace(self.root) if self.path.name == lifetime.RAW else archive.read_evidence(self.path):
            with self.assertRaises(lifetime.Keep):
                self.archive()
        os.link(self.path, self.root / 'other-name')
        with self.assertRaises(lifetime.Keep):
            self.archive()
        self.assertEqual(self.path.read_bytes(), self.payload)

    def test_durable_hold_survives_restart_and_requires_matching_release(self):
        token = archive.hold_evidence(self.path)
        with self.assertRaisesRegex(lifetime.Keep, 'hold remains'):
            self.archive()
        # A new process sees the hold after its creator went away.
        self.assertTrue(self.path.with_name(self.path.name + '.hold-' + token).is_file())
        archive.hold_evidence(self.path, token)
        self.archive()
        token = archive.hold_evidence(self.path)
        archive.hold_evidence(self.path, token)
        with archive.read_evidence(self.path) as source:
            self.assertEqual(source.read(), self.payload)

    def test_interruption_after_durable_publication_recovers_without_duplicate_raw(self):
        original = archive.durable_json
        def crash(path, value):
            original(path, value)
            if path.name.endswith('.archive.json'):
                raise KeyboardInterrupt
        with mock.patch.object(archive, 'durable_json', crash), self.assertRaises(KeyboardInterrupt):
            self.archive()
        self.assertEqual(self.path.read_bytes(), self.payload)
        self.assertTrue(self.path.with_name(self.path.name + '.gz').exists())
        self.archive()
        self.assertFalse(self.path.exists())
        self.assertFalse(self.path.with_name(self.path.name + '.archive-intent.json').exists())
        with archive.read_evidence(self.path) as source:
            self.assertEqual(source.read(), self.payload)

    def test_reference_published_during_encoding_retains_original(self):
        calls = 0
        def changed():
            nonlocal calls
            calls += 1
            if calls == 2:
                raise lifetime.Keep('new durable reference')
        with self.assertRaisesRegex(lifetime.Keep, 'new durable reference'):
            self.archive(changed)
        self.assertEqual(self.path.read_bytes(), self.payload)
        # The next pass can finish the verified publication once allowed.
        self.archive()
        self.assertFalse(self.path.exists())

    def test_corrupt_archive_never_retires_original(self):
        with mock.patch.object(archive, 'compare', side_effect=lifetime.Keep('corrupt')):
            with self.assertRaises(lifetime.Keep):
                self.archive()
        write_file(self.path.with_name(self.path.name + '.gz'), b'corrupt')
        with self.assertRaises((lifetime.Keep, OSError)):
            self.archive()
        self.assertEqual(self.path.read_bytes(), self.payload)

    def test_partial_encoding_recovery_requires_owned_intent(self):
        before = lifetime.signature(self.path.stat())
        expected = dict(schema=1, contract='lossless_evidence_v1', source=self.path.name, source_identity=before)
        archive.durable_json(self.path.with_name(self.path.name + '.archive-intent.json'), expected)
        write_file(self.path.with_name(self.path.name + '.gz.pending'), b'partial')
        self.archive()
        with archive.read_evidence(self.path) as source:
            self.assertEqual(source.read(), self.payload)


class TerminalTraceTests(unittest.TestCase):
    def setUp(self):
        self.directory = temp_dir(self) / 'desktop-00000000-0000-4000-8000-000000000000'
        self.producer = lifetime.TraceProducer(self.directory)
        self.addCleanup(self.producer.close)
        with (self.directory / lifetime.RAW).open('ab') as output:
            output.write(b'failed observation\n' * 8192)

    def test_busy_producer_cannot_be_recovered(self):
        with self.assertRaisesRegex(lifetime.Keep, 'busy'):
            with lifetime.quiescent_trace(self.directory):
                self.fail('live producer acquired')
        self.assertFalse((self.directory / lifetime.COMPLETION).exists())

    def test_failure_and_cancellation_are_terminal_without_becoming_success(self):
        for outcome in ('failed', 'cancelled', 'host-unavailable'):
            with self.subTest(outcome=outcome):
                lifetime.terminal_trace(self.directory, outcome)
                self.producer.close()
                with lifetime.quiescent_trace(self.directory):
                    receipt = lifetime.read_json(self.directory / lifetime.COMPLETION)
                    self.assertEqual(receipt['outcome'], outcome)
                    self.assertFalse(receipt['recovered'])
                (self.directory / lifetime.COMPLETION).unlink()
                (self.directory / lifetime.OUTCOME).unlink()

    def test_busy_reader_delays_seal_without_losing_known_failure(self):
        with lifetime.consume_trace(self.directory):
            with self.assertRaises(lifetime.Keep):
                lifetime.terminal_trace(self.directory, 'failed')
        self.producer.close()
        with lifetime.quiescent_trace(self.directory):
            receipt = lifetime.read_json(self.directory / lifetime.COMPLETION)
        self.assertEqual(receipt['outcome'], 'failed')
        self.assertTrue(receipt['recovered'])

    def test_failed_terminal_run_archives_with_rich_artifacts_and_no_margins(self):
        root = self.directory.parent / 'repo'
        init_git_repo(root, branch=None, user_name=None, user_email=None)
        for leaf in ('.git/seeddesk/mutator-chats', '.git/seeddesk/mutator-gate-logs',
                     'tests/vm/artifacts', '.artifacts/vm-observations'):
            (root / leaf).mkdir(parents=True, exist_ok=True)
        run = root / '.artifacts/vm-observations' / self.directory.name
        producer = lifetime.TraceProducer(run)
        try:
            with (run / lifetime.RAW).open('ab') as output:
                output.write(b'actual failed run evidence\n' * 8192)
            lifetime.terminal_trace(run, 'failed')
        finally:
            producer.close()
        rich = root / 'tests/vm/artifacts' / run.name
        write_file(rich / 'journal.txt', 'failure journal')
        report = self.directory.parent / 'report'
        report.mkdir()
        store = root / '.git/seeddesk/diagnostic-cleanup'
        store.mkdir()
        result = cleanup.run_pass(root, report, store, apply=True)
        self.assertEqual(result['archived_files'], 1, result)
        self.assertEqual(result['removed_files'], 0)
        self.assertEqual((rich / 'journal.txt').read_text(), 'failure journal')
        with lifetime.consume_trace(run) as source:
            self.assertEqual(source.read(), b'actual failed run evidence\n' * 8192)

    def test_free_owned_lease_recovers_only_interrupted_and_preserves_pin(self):
        token = lifetime.pin_trace(self.directory)
        self.producer.close()
        with lifetime.quiescent_trace(self.directory):
            receipt = lifetime.read_json(self.directory / lifetime.COMPLETION)
        self.assertEqual(receipt['outcome'], 'interrupted')
        self.assertTrue(receipt['recovered'])
        self.assertTrue((self.directory / ('.pin-' + token)).exists())

    def test_legacy_unsealed_evidence_stays_unknown(self):
        self.producer.close()
        (self.directory / lifetime.PRODUCER).unlink()
        with self.assertRaisesRegex(lifetime.Keep, 'unknown'):
            with lifetime.quiescent_trace(self.directory):
                self.fail('legacy unsealed writer inferred')


class ComponentArchiveTests(unittest.TestCase):
    def setUp(self):
        self.root = temp_dir(self)
        init_git_repo(self.root, branch=None, user_name=None, user_email=None)
        self.shared = self.root / '.git/seeddesk'
        for leaf in ('component-logs', 'mutator-chats', 'mutator-gate-logs'):
            (self.shared / leaf).mkdir(parents=True, exist_ok=True)
        self.payload = b'component stderr failure\n' * 8192
        self.path = self.segment('mutator-' + 'a' * 32 + '.log', self.payload)

    def segment(self, name, payload, record=True):
        path = write_file(self.shared / 'component-logs' / name, payload)
        if record:
            archive.durable_json(path.with_name(path.name + '.writer.json'),
                dict(schema=1, contract='component_segment_v1', source=path.name,
                     inode=lifetime.signature(path.stat())[:2], component='mutator',
                     stream='b' * 32, sequence=0, previous=None))
        return path

    def legacy_segment(self, name='mutator-' + 'c' * 32 + '.log'):
        legacy = self.segment(name, self.payload, record=False)
        written = lifetime.signature(legacy.stat())
        return legacy, min(written[6], written[7]) - 10**9, max(written[6], written[7]) + 10**9

    def archive_at_boot(self, boot_ns):
        with mock.patch.object(cleanup, 'boot_time_ns', create=True, return_value=boot_ns):
            return cleanup.archive_components(self.root, True)

    def test_completed_segment_round_trip_and_legacy_unknown_ownership(self):
        legacy = self.segment('mutator-' + 'c' * 32 + '.log', self.payload, record=False)
        result = cleanup.archive_components(self.root, True)
        self.assertEqual(result['archived_files'], 1)
        self.assertGreater(result['saved_allocated_bytes'], 0)
        self.assertEqual(legacy.read_bytes(), self.payload)
        with archive.read_evidence(self.path) as source:
            self.assertEqual(source.read(), self.payload)

    def test_archived_chat_and_gate_references_keep_completed_raw(self):
        for store in ('mutator-chats', 'mutator-gate-logs'):
            with self.subTest(store=store):
                reference = write_file(self.shared / store / 'retained.log', str(self.path))
                write_file(self.shared / 'mutator-chats/chat.archived', '')
                self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
                self.assertEqual(self.path.read_bytes(), self.payload)
                reference.unlink()

    def test_busy_writer_reader_and_hold_preserve_raw(self):
        with self.path.open('rb') as writer:
            fcntl.flock(writer, fcntl.LOCK_EX)
            self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
        with archive.read_evidence(self.path):
            self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
        token = archive.hold_evidence(self.path)
        self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
        archive.hold_evidence(self.path, token)
        self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 1)

    def test_new_reference_before_raw_retirement_retains_all_evidence(self):
        original = archive.compare
        def publish(raw, compressed):
            result = original(raw, compressed)
            write_file(self.shared / 'mutator-chats/new.jsonl', str(self.path))
            return result
        with mock.patch.object(archive, 'compare', publish):
            self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
        self.assertEqual(self.path.read_bytes(), self.payload)
        (self.shared / 'mutator-chats/new.jsonl').unlink()
        self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 1)

    def test_incomplete_reference_discovery_keeps_raw(self):
        (self.shared / 'mutator-chats').rmdir()
        result = cleanup.archive_components(self.root, True)
        self.assertEqual(result['archived_files'], 0)
        self.assertEqual(self.path.read_bytes(), self.payload)

    def test_unknown_writer_inode_and_dry_run_never_archive(self):
        self.assertEqual(cleanup.archive_components(self.root, False)['archived_files'], 0)
        self.assertEqual(list(self.path.parent.glob('*.gz')), [])
        write_file(self.path, self.payload)
        self.assertEqual(cleanup.archive_components(self.root, True)['archived_files'], 0)
        self.assertEqual(self.path.read_bytes(), self.payload)

    def test_tiny_logs_whose_compression_saves_nothing_no_longer_starve_the_rest(self):
        """
        Guards against tiny incompressible logs at the start of name order starving larger logs
        behind them across passes.
        Here each compression costs 10s of a 25s pass budget (three starts per pass).
        """
        tiny = [self.segment(f'mutator-0{index:031x}.log', b'tiny\n') for index in range(5)]
        large = self.path  # 'mutator-aaaa…', behind all of them by name
        store = self.shared / 'diagnostic-cleanup'
        store.mkdir()
        clock = Clock()
        tried = Counter()
        original = archive.archive_locked
        def costly(path, fd, validate=lambda: None, publication=contextlib.nullcontext):
            tried[Path(path).name] += 1
            clock.now += 10
            return original(path, fd, validate, publication)
        passes = []
        with mock.patch.object(cleanup, 'time', clock), mock.patch.object(archive, 'archive_locked', costly):
            for _ in range(4):
                start = clock.now
                passes.append(cleanup.archive_components(self.root, True, start + 25, store))
        self.assertEqual(passes[0]['archived_files'], 1)
        self.assertFalse(large.exists())
        with archive.read_evidence(large) as source:
            self.assertEqual(source.read(), self.payload)
        self.assertEqual({name: tried[name] for name in tried if name != large.name},
                         {path.name: 1 for path in tiny})
        self.assertTrue(all(path.read_bytes() == b'tiny\n' for path in tiny))
        self.assertEqual(list(large.parent.glob('mutator-0*.gz')), [])
        self.assertEqual(passes[2].get('unfinished'), None)
        self.assertEqual(passes[3]['kept_reasons']['compression saved no space'], 5)
        self.assertEqual(sum(tried.values()), 6)
        with tiny[0].open('ab') as output:
            output.write(b'more\n')
        with mock.patch.object(archive, 'archive_locked', costly):
            cleanup.archive_components(self.root, True, None, store)
        self.assertEqual(tried[tiny[0].name], 2)

    def test_a_log_without_a_writer_record_from_an_earlier_boot_is_compressed_losslessly(self):
        """Logs from before the writer record existed are compressed without loss once their writer provably no
        longer exists. A log last written before the current boot began has
        no writer left."""
        legacy, _, after_it = self.legacy_segment()
        result = self.archive_at_boot(after_it)
        self.assertEqual(result['archived_files'], 2)
        self.assertFalse(legacy.exists())
        receipt = read_json(legacy.with_name(legacy.name + '.archive.json'))
        self.assertEqual(receipt['sha256'], hashlib.sha256(self.payload).hexdigest())
        with archive.read_evidence(legacy) as source:
            self.assertEqual(source.read(), self.payload)
        with gzip.open(legacy.with_name(legacy.name + '.gz')) as source:
            self.assertEqual(hashlib.sha256(source.read()).hexdigest(), receipt['sha256'])

    def test_a_log_without_a_writer_record_written_during_this_boot_stays_raw(self):
        legacy, before_it, _ = self.legacy_segment()
        result = self.archive_at_boot(before_it)
        self.assertEqual(result['archived_files'], 1)
        self.assertEqual(legacy.read_bytes(), self.payload)
        self.assertEqual(list(legacy.parent.glob(legacy.name + '.*')), [])

    def test_a_log_without_a_writer_record_another_process_has_open_stays_raw(self):
        legacy, _, after_it = self.legacy_segment()
        with legacy.open('ab') as held:
            holder = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()'],
                                      stdin=subprocess.PIPE, pass_fds=(held.fileno(),))
        try:
            result = self.archive_at_boot(after_it)
            self.assertEqual(result['kept_reasons']['a process has the log without a writer record open'], 1)
            self.assertEqual(legacy.read_bytes(), self.payload)
            self.assertFalse(legacy.with_name(legacy.name + '.gz').exists())
        finally:
            holder.communicate(b'', timeout=30)
        self.assertEqual(self.archive_at_boot(after_it)['archived_files'], 1)
        self.assertFalse(legacy.exists())

    def test_a_failure_before_the_raw_retires_keeps_it_and_the_next_pass_finishes(self):
        legacy, _, after_it = self.legacy_segment()
        @contextlib.contextmanager
        def failing(root):
            raise OSError('simulated failure after the compressed copy was written')
            yield
        with mock.patch.object(cleanup, 'reference_lock', failing):
            result = self.archive_at_boot(after_it)
        self.assertEqual(result['archived_files'], 0)
        self.assertEqual(legacy.read_bytes(), self.payload)
        self.assertTrue(legacy.with_name(legacy.name + '.gz').exists())
        self.assertTrue(legacy.with_name(legacy.name + '.archive.json').exists())
        result = self.archive_at_boot(after_it)
        self.assertEqual(result['archived_files'], 2)
        self.assertFalse(legacy.exists())
        self.assertFalse(legacy.with_name(legacy.name + '.archive-intent.json').exists())
        with archive.read_evidence(legacy) as source:
            self.assertEqual(source.read(), self.payload)

    def test_a_log_a_retained_chat_names_stays_raw_with_or_without_a_writer_record(self):
        legacy, _, after_it = self.legacy_segment()
        write_file(self.shared / 'mutator-chats/chat.jsonl', str(legacy) + ' ' + str(self.path))
        result = self.archive_at_boot(after_it)
        self.assertEqual(result['archived_files'], 0)
        self.assertEqual(result['kept_reasons']['component evidence is referenced or held'], 2)
        self.assertEqual(legacy.read_bytes(), self.payload)
        self.assertEqual(self.path.read_bytes(), self.payload)

    def test_component_logs_exhausting_budget_before_any_progress_waits_for_cadence(self):
        """If warming the reference cache spends the whole component-log budget
        before any log is handled, the pass must wait for its daily cadence
        rather than retrying every minute without progress."""
        clock = Clock()
        def slow_warm(_root):
            clock.now += cleanup.REMOVAL_SECONDS
        with patch_attrs(cleanup, time=clock, warm_reference_cache=slow_warm):
            comp = cleanup.archive_components(self.root, True, clock.now + 45)
        self.assertEqual(comp['archived_files'], 0)
        self.assertNotIn('unfinished', comp)
        self.assertTrue(self.path.exists())
        clock.now = 0.0
        with patch_attrs(cleanup, time=clock, warm_reference_cache=slow_warm):
            report_dir = self.root / '.artifacts/zero-progress-report'
            report_dir.mkdir(parents=True)
            store = self.shared / 'diagnostic-cleanup'
            store.mkdir(exist_ok=True)
            result = cleanup.run_pass(self.root, report_dir, store, True, None, clock.now + cleanup.REMOVAL_SECONDS)
        self.assertEqual(result['component_logs']['archived_files'], 0)
        self.assertNotIn('unfinished', result)
        due = maintenance.next_due('diagnostics', dict(output=json.dumps(result)), 1000, maintenance.CADENCE['diagnostics'])
        self.assertEqual(due, 1000 + maintenance.CADENCE['diagnostics'])

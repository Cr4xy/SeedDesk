#!/usr/bin/env python3
from __future__ import annotations

import json
import os
from pathlib import Path
import signal
import socket
import sys
import threading
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
from directory_watch import wait_until  # noqa: E402
from host_pressure import dilated  # noqa: E402
import release_checks  # noqa: E402
from release_checks import Check, ReleaseCheckError, Supervisor, load_checks, standing  # noqa: E402
from repo_test_support import capture_streams, commit_all, git, init_git_repo, temp_dir, write_file  # noqa: E402

HEAD = "a" * 40
OLD = "b" * 40


def check_document(identifier: str = "probe", steps: list[list[str]] | None = None, repeatable: bool = True) -> dict:
    return {
        "id": identifier,
        "name": {"en": "Probe", "de": "Sonde"},
        "description": {"en": "A probe.", "de": "Eine Sonde."},
        "repeatable": repeatable,
        "steps": steps or [["true"]],
    }


def record(check: str, state: str, commit: str = HEAD, at: int = 1) -> dict:
    return {"schema": 1, "run_id": f"20261214T000000Z-{check}-{at:06x}", "check": check, "state": state,
            "commit": commit, "requested_unix_ms": at, "finished_unix_ms": at, "runs": 1, "attempts": []}


class ChecksFileTests(unittest.TestCase):
    def write_config(self, document: object) -> Path:
        root = temp_dir(self)
        write_file(root / release_checks.CONFIG, json.dumps(document))
        return root

    def test_the_repository_declares_checks_that_load(self) -> None:
        checks = load_checks(ROOT)
        self.assertIn("all-tests", [check.id for check in checks])
        self.assertTrue(all(check.name.get("de") for check in checks))

    def test_a_valid_file_loads_every_field(self) -> None:
        root = self.write_config({"schema": 1, "checks": [check_document(steps=[["make", "x"], ["true"]])]})
        (check,) = load_checks(root)
        self.assertEqual(check.id, "probe")
        self.assertEqual(check.name, {"en": "Probe", "de": "Sonde"})
        self.assertTrue(check.repeatable)
        self.assertEqual(check.steps, [["make", "x"], ["true"]])

    def test_refusals_name_what_is_wrong(self) -> None:
        cases = {
            "twice": {"schema": 1, "checks": [check_document(), check_document()]},
            "lowercase": {"schema": 1, "checks": [check_document("Bad Id")]},
            "English": {"schema": 1, "checks": [{**check_document(), "name": {"de": "Nur Deutsch"}}]},
            "list of words": {"schema": 1, "checks": [check_document(steps=[["make", ""]])]},
            "unknown fields": {"schema": 1, "checks": [{**check_document(), "extra": 1}]},
            "schema 1": {"schema": 2, "checks": [check_document()]},
            "no check": {"schema": 1, "checks": []},
        }
        for words, document in cases.items():
            with self.subTest(words), self.assertRaisesRegex(ReleaseCheckError, words):
                load_checks(self.write_config(document))


class StandingTests(unittest.TestCase):
    def test_a_check_that_never_finished_is_grey(self) -> None:
        self.assertEqual(standing("probe", [], HEAD)["colour"], "grey")
        self.assertEqual(standing("probe", [record("probe", "cancelled"), record("other", "passed")],
                                  HEAD)["colour"], "grey")

    def test_a_pass_on_canonicals_newest_commit_is_green_and_on_an_older_one_yellow(self) -> None:
        self.assertEqual(standing("probe", [record("probe", "passed", HEAD)], HEAD)["colour"], "green")
        self.assertEqual(standing("probe", [record("probe", "passed", OLD)], HEAD)["colour"], "yellow")

    def test_the_last_decisive_run_decides_when_head_has_none_and_head_wins_when_present(self) -> None:
        older_fail = [record("probe", "interrupted", HEAD, 3), record("probe", "failed", OLD, 2)]
        entry = standing("probe", older_fail, HEAD)
        self.assertEqual(entry["colour"], "red")
        self.assertEqual(entry["last"]["state"], "failed")
        head_pass = [record("probe", "passed", HEAD, 4), record("probe", "failed", OLD, 2)]
        self.assertEqual(standing("probe", head_pass, HEAD)["colour"], "green")

    def test_both_pass_and_failure_on_head_turn_orange(self) -> None:
        pass_then_fail = [record("probe", "failed", HEAD, 2), record("probe", "passed", HEAD, 1)]
        entry = standing("probe", pass_then_fail, HEAD)
        self.assertEqual(entry["colour"], "orange")
        self.assertEqual(entry["head_counts"], {"passed": 1, "failed": 1})
        self.assertEqual(entry["failed_runs_on_head"], [pass_then_fail[0]["run_id"]])
        self.assertEqual(entry["last_failed_on_head"]["run_id"], pass_then_fail[0]["run_id"])

        fail_then_pass = [record("probe", "passed", HEAD, 3), record("probe", "failed", HEAD, 2)]
        entry2 = standing("probe", fail_then_pass, HEAD)
        self.assertEqual(entry2["colour"], "orange")
        self.assertEqual(entry2["head_counts"], {"passed": 1, "failed": 1})
        self.assertEqual(entry2["last_failed_on_head"]["run_id"], fail_then_pass[1]["run_id"])

    def test_a_multi_attempt_run_with_pass_and_fail_on_head_is_orange(self) -> None:
        mixed = record("probe", "failed", HEAD, 1)
        mixed["runs"] = 3
        mixed["attempts"] = [
            {"number": 1, "state": "passed", "steps": []},
            {"number": 2, "state": "failed", "steps": []},
            {"number": 3, "state": "passed", "steps": []},
        ]
        entry = standing("probe", [mixed], HEAD)
        self.assertEqual(entry["colour"], "orange")
        self.assertEqual(entry["head_counts"], {"passed": 2, "failed": 1})
        self.assertTrue(entry["recent_history"][0]["mixed"])

    def test_pruned_stats_preserve_orange_and_recent_history_spans_commits(self) -> None:
        runs = [record("probe", "failed", HEAD, 20)] + [
            record("probe", "passed", OLD if idx < 10 else HEAD, idx) for idx in range(19, 0, -1)
        ]
        entry = standing("probe", runs, HEAD, pruned_stats={HEAD: (5, 0)})
        self.assertEqual(entry["colour"], "orange")
        self.assertEqual(entry["head_counts"], {"passed": 15, "failed": 1})
        self.assertEqual(len(entry["recent_history"]), release_checks.RECENT_HISTORY_LIMIT)
        self.assertEqual(entry["recent_history"][-1]["run_id"], runs[0]["run_id"])
        self.assertFalse(entry["recent_history"][0]["on_canonical"])
        self.assertTrue(entry["recent_history"][-1]["on_canonical"])

    def test_without_canonicals_newest_commit_a_pass_is_neither_green_nor_yellow(self) -> None:
        self.assertEqual(standing("probe", [record("probe", "passed", HEAD)], None)["colour"], "passed")

    def test_a_run_under_way_is_reported_beside_the_colour(self) -> None:
        runs = [record("probe", "running", HEAD, 2), record("probe", "passed", OLD, 1)]
        entry = standing("probe", runs, HEAD)
        self.assertEqual(entry["colour"], "yellow")
        self.assertEqual(entry["active"]["state"], "running")


class SupervisorTests(unittest.TestCase):
    def setUp(self) -> None:
        self.repository = temp_dir(self) / "worktree"
        init_git_repo(self.repository)
        write_file(self.repository / "README", "probe\n")
        write_file(self.repository / ".gitignore", ".artifacts/\ntests/vm/artifacts/\nstarted\nfirst-ran\n")
        commit_all(self.repository)
        self.commit = git(self.repository, "rev-parse", "HEAD")
        self.home = temp_dir(self) / "home"
        for number in (signal.SIGTERM, signal.SIGINT, signal.SIGALRM, signal.SIGHUP, signal.SIGUSR1, signal.SIGUSR2):
            self.addCleanup(signal.signal, number, signal.getsignal(number))

    def supervise(self, steps: list[list[str]], runs: int = 1, ready_socket: str | None = None) -> dict:
        check = Check(check_document(steps=steps), "test check")
        supervisor = Supervisor(self.repository, self.home, check, runs, self.commit)
        self.assertEqual(supervisor.supervise(ready_socket, own_output=False) in (0, 1), True)
        (only,) = release_checks.read_runs(self.home)
        return only

    def test_every_run_passes_and_each_keeps_its_output(self) -> None:
        result = self.supervise([["sh", "-c", "echo first"], ["sh", "-c", "echo second"]], runs=2)
        self.assertEqual(result["state"], "passed")
        self.assertEqual([attempt["state"] for attempt in result["attempts"]], ["passed", "passed"])
        directory = self.home / "runs" / result["run_id"]
        self.assertEqual((directory / "run-2-step-2.log").read_text(), "second\n")
        self.assertEqual(result["commit"], self.commit)
        self.assertIsNotNone(result["finished_unix_ms"])

    def test_a_failed_run_fails_the_check_says_what_failed_and_the_other_runs_still_run(self) -> None:
        script = ("mkdir -p .artifacts/test-jobs && echo detail > .artifacts/test-jobs/job.log && "  # atomic-write: exempt the step's own fixture, read only once it exited
                  "echo \"job-a: FAILED: boom; log: $PWD/.artifacts/test-jobs/job.log\" && exit 3")
        result = self.supervise([["sh", "-c", script], ["sh", "-c", "touch second-step"]], runs=3)
        self.assertEqual(result["state"], "failed")
        self.assertEqual([attempt["state"] for attempt in result["attempts"]], ["failed"] * 3)
        self.assertFalse((self.repository / "second-step").exists())
        (step,) = result["attempts"][0]["steps"]
        self.assertEqual(step["exit_code"], 3)
        directory = self.home / "runs" / result["run_id"]
        kept = directory / step["artifacts"] / ".artifacts" / "test-jobs" / "job.log"
        self.assertEqual(kept.read_text(), "detail\n")
        self.assertEqual(step["failures"], [f"job-a: FAILED: boom; log: {kept}"])
        self.assertFalse((self.repository / ".artifacts").exists())

    def test_a_command_that_cannot_start_fails_its_run_and_says_why(self) -> None:
        result = self.supervise([["/nonexistent/release-check-tool"]], runs=2)
        self.assertEqual(result["state"], "failed")
        (step,) = result["attempts"][0]["steps"]
        self.assertEqual(step["exit_code"], 127)
        self.assertIn("/nonexistent/release-check-tool could not start", step["failures"][0])

    def test_a_worktree_on_another_commit_fails_before_running_anything(self) -> None:
        write_file(self.repository / "README", "moved\n")
        commit_all(self.repository)
        result = self.supervise([["sh", "-c", "touch ran"]])
        self.assertEqual(result["state"], "failed")
        self.assertIn("not on", result["detail"])
        self.assertFalse((self.repository / "ran").exists())

    def test_cancelling_stops_the_running_command_and_records_a_cancelled_run(self) -> None:
        started = self.repository / "started"

        def cancel_once_started() -> None:
            wait_until(started.exists, seconds=dilated(60), what="the step to start", watching=[self.repository])
            os.kill(os.getpid(), signal.SIGTERM)

        helper = threading.Thread(target=cancel_once_started)
        helper.start()
        self.addCleanup(helper.join)
        # The step leaves a process of its own behind, which the stop waits for too.
        step = "touch started && (sleep infinity &) && exec sleep infinity"
        result = self.supervise([["sh", "-c", step], ["sh", "-c", "touch second"]])
        self.assertEqual(result["state"], "cancelled")
        self.assertEqual(len(result["attempts"][0]["steps"]), 1)
        self.assertFalse((self.repository / "second").exists())
        with self.assertRaises(ChildProcessError):
            os.waitpid(-1, os.WNOHANG)

    def test_a_stop_after_a_failed_run_still_fails_the_check(self) -> None:
        started = self.repository / "started"

        def cancel_once_started() -> None:
            wait_until(started.exists, seconds=dilated(60), what="the second run to start",
                       watching=[self.repository])
            os.kill(os.getpid(), signal.SIGTERM)

        helper = threading.Thread(target=cancel_once_started)
        helper.start()
        self.addCleanup(helper.join)
        step = "if [ -e first-ran ]; then touch started && exec sleep infinity; fi; touch first-ran; exit 1"
        result = self.supervise([["sh", "-c", step]], runs=3)
        self.assertEqual(result["state"], "failed")
        self.assertEqual([attempt["state"] for attempt in result["attempts"]], ["failed", "cancelled"])
        self.assertIn("stopped after", result["detail"])

    def test_the_mutator_hands_the_supervisor_its_host_pid(self) -> None:
        path = temp_dir(self) / "ready"
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(os.fspath(path))
        listener.listen(1)
        acknowledged = []

        def launcher() -> None:
            peer, _ = listener.accept()
            with peer:
                peer.sendall(b"4242\n")
                acknowledged.append(peer.recv(1))

        thread = threading.Thread(target=launcher)
        thread.start()
        result = self.supervise([["true"]], ready_socket=os.fspath(path))
        thread.join()
        self.assertEqual(acknowledged, [b"R"])
        self.assertEqual(result["supervisor_pid"], 4242)

    def test_pruning_keeps_the_run_that_gives_the_check_its_colour(self) -> None:
        runs = self.home / "runs"
        passed = record("probe", "passed", at=1)
        write_file(runs / passed["run_id"] / "run.json", json.dumps(passed))
        for at in range(2, release_checks.KEPT_RUNS + 4):
            entry = record("probe", "cancelled", at=at)
            write_file(runs / entry["run_id"] / "run.json", json.dumps(entry))
        release_checks.prune(self.home, "probe")
        kept = release_checks.read_runs(self.home)
        self.assertEqual(len(kept), release_checks.KEPT_RUNS + 1)
        self.assertEqual(standing("probe", kept, HEAD)["colour"], "green")

    def test_only_the_newest_finished_runs_of_a_check_are_kept(self) -> None:
        runs = self.home / "runs"
        for at in range(release_checks.KEPT_RUNS + 3):
            entry = record("probe", "passed", at=at + 1)
            write_file(runs / entry["run_id"] / "run.json", json.dumps(entry))
        other = record("other", "passed", at=1)
        write_file(runs / other["run_id"] / "run.json", json.dumps(other))
        release_checks.prune(self.home, "probe", HEAD)
        kept = [entry for entry in release_checks.read_runs(self.home) if entry["check"] == "probe"]
        self.assertEqual(len(kept), release_checks.KEPT_RUNS)
        self.assertEqual(kept[-1]["requested_unix_ms"], 4)
        self.assertEqual(release_checks.read_pruned_stats(self.home, "probe"), {HEAD: (3, 0)})
        self.assertTrue((runs / other["run_id"]).is_dir())

    def test_all_failed_runs_on_head_stay_kept_and_only_10_keep_heavy_artifacts(self) -> None:
        runs = self.home / "runs"
        total_failed = release_checks.KEPT_FAILED_ARTIFACTS + 5
        for at in range(1, total_failed + 1):
            entry = record("probe", "failed", commit=HEAD, at=at)
            entry["attempts"] = [{"number": 1, "state": "failed", "steps": [{
                "command": ["false"], "exit_code": 1, "log": "run-1-step-1.log",
                "artifacts": "run-1-step-1-artifacts", "failures": [f"FAILED: boom {at}"]}]}]
            directory = runs / entry["run_id"]
            write_file(directory / "run.json", json.dumps(entry))
            write_file(directory / "run-1-step-1.log", f"log {at}\n")
            write_file(directory / "run-1-step-1-artifacts" / "blob.bin", "heavy")
        # Add 3 passed runs with heavy artifacts too; only the newest 1 passed keeps heavy artifacts.
        for at in range(100, 103):
            entry = record("probe", "passed", commit=HEAD, at=at)
            entry["attempts"] = [{"number": 1, "state": "passed", "steps": [{
                "command": ["true"], "exit_code": 0, "log": "run-1-step-1.log",
                "artifacts": "run-1-step-1-artifacts", "failures": []}]}]
            directory = runs / entry["run_id"]
            write_file(directory / "run.json", json.dumps(entry))
            write_file(directory / "run-1-step-1.log", f"pass {at}\n")
            write_file(directory / "run-1-step-1-artifacts" / "footprint.bin", "heavy")

        release_checks.prune(self.home, "probe", HEAD)
        kept = [entry for entry in release_checks.read_runs(self.home) if entry["check"] == "probe"]
        kept_failed = [entry for entry in kept if entry["state"] == "failed"]
        kept_passed = [entry for entry in kept if entry["state"] == "passed"]
        self.assertEqual(len(kept_failed), total_failed)
        for idx, entry in enumerate(kept_failed):
            directory = runs / entry["run_id"]
            step = entry["attempts"][0]["steps"][0]
            self.assertTrue((directory / "run-1-step-1.log").is_file())
            self.assertEqual(step["failures"], [f"FAILED: boom {entry['requested_unix_ms']}"])
            if idx < release_checks.KEPT_FAILED_ARTIFACTS:
                self.assertEqual(step["artifacts"], "run-1-step-1-artifacts")
                self.assertTrue((directory / "run-1-step-1-artifacts").is_dir())
                self.assertFalse(entry.get("artifacts_pruned", False))
            else:
                self.assertIsNone(step["artifacts"])
                self.assertFalse((directory / "run-1-step-1-artifacts").exists())
                self.assertTrue(step.get("artifacts_pruned"))
                self.assertTrue(entry.get("artifacts_pruned"))
        # Newest passed keeps artifacts; older 2 passed dropped heavy artifacts.
        self.assertEqual(len(kept_passed), 3)
        self.assertEqual(kept_passed[0]["attempts"][0]["steps"][0]["artifacts"], "run-1-step-1-artifacts")
        for older in kept_passed[1:]:
            self.assertIsNone(older["attempts"][0]["steps"][0]["artifacts"])
            self.assertTrue(older.get("artifacts_pruned"))

    def test_continuous_loop_repeats_and_soft_stops_when_disabled(self) -> None:
        release_checks.write_loop_want(self.home, "probe", True)
        counter = self.home / "count"
        step = (
            f"n=$(cat '{counter}' 2>/dev/null || echo 0); n=$((n+1)); "
            f"echo $n > '{counter}.new' && mv -- '{counter}.new' '{counter}'; "
            f"if [ $n -ge 2 ]; then python3 -c \"import pathlib, sys; "
            f"sys.path.insert(0, '{ROOT / 'scripts'}'); import release_checks; "
            f"release_checks.write_loop_want(pathlib.Path('{self.home}'), 'probe', False)\"; fi"
        )
        check = Check(check_document(steps=[["sh", "-c", step]]), "test check")
        supervisor = Supervisor(
            self.repository, self.home, check, 1, self.commit,
            continuous=True, pass_cooldown_seconds=0, head_reader=lambda _: self.commit,
            exec_on_script_change=False,
        )
        self.assertEqual(supervisor.supervise(None, own_output=False), 0)
        runs = release_checks.read_runs(self.home)
        self.assertEqual(len(runs), 2)
        self.assertTrue(all(item["state"] == "passed" and item.get("continuous") for item in runs))
        state = release_checks.read_loop_state(self.home, "probe")
        self.assertEqual(state["state"], "stopped")

    def test_continuous_loop_advances_worktree_to_new_commit_between_iterations(self) -> None:
        write_file(self.repository / release_checks.CONFIG,
                   json.dumps({"schema": 1, "checks": [check_document(steps=[["sh", "-c", "echo v1"]])]}))
        commit_all(self.repository)
        first_commit = git(self.repository, "rev-parse", "HEAD")
        write_file(self.repository / release_checks.CONFIG,
                   json.dumps({"schema": 1, "checks": [check_document(steps=[["sh", "-c", "echo v2"]])]}))
        commit_all(self.repository)
        second_commit = git(self.repository, "rev-parse", "HEAD")
        git(self.repository, "checkout", "--quiet", "--detach", first_commit)

        release_checks.write_loop_want(self.home, "probe", True)
        (check,) = load_checks(self.repository)
        supervisor = Supervisor(
            self.repository, self.home, check, 1, first_commit,
            continuous=True, pass_cooldown_seconds=0, head_reader=lambda _: second_commit,
            exec_on_script_change=False, max_iterations=2,
        )
        self.assertEqual(supervisor.supervise(None, own_output=False), 0)
        runs = release_checks.read_runs(self.home)
        self.assertEqual(len(runs), 2)
        # Newest first: iteration 2 ran on second_commit, iteration 1 ran on first_commit.
        self.assertEqual([item["commit"] for item in runs], [second_commit, first_commit])
        self.assertEqual(git(self.repository, "rev-parse", "HEAD"), second_commit)

    def test_failure_backoff_schedule_and_instant_wakeup_on_disable_or_new_commit(self) -> None:
        self.assertEqual(
            [release_checks.backoff_seconds_for(n) for n in (0, 1, 2, 3, 4, 5, 6)],
            [0, 60, 120, 300, 600, 900, 900],
        )
        # Waking from backoff via SIGUSR1 after disabling loop exits cleanly without running a second iteration.
        release_checks.write_loop_want(self.home, "probe", True)
        loops_dir = self.home / release_checks.LOOPS_DIRECTORY
        state_path = release_checks.loop_state_path(self.home, "probe")

        def disable_once_in_backoff() -> None:
            wait_until(
                lambda: (release_checks.read_loop_state(self.home, "probe") or {}).get("state") == "backoff",
                seconds=dilated(30),
                what="supervisor to enter failure backoff",
                watching=[loops_dir],
            )
            state = release_checks.read_loop_state(self.home, "probe")
            self.assertEqual(state["consecutive_failures"], 1)
            self.assertEqual(state["backoff_seconds"], 60)
            release_checks.write_loop_want(self.home, "probe", False)
            os.kill(os.getpid(), signal.SIGUSR1)

        helper = threading.Thread(target=disable_once_in_backoff)
        helper.start()
        self.addCleanup(helper.join)
        check = Check(check_document(steps=[["sh", "-c", "exit 1"]]), "test check")
        supervisor = Supervisor(
            self.repository, self.home, check, 1, self.commit,
            continuous=True, head_reader=lambda _: self.commit, exec_on_script_change=False,
        )
        self.assertEqual(supervisor.supervise(None, own_output=False), 0)
        self.assertTrue(state_path.is_file())
        self.assertEqual(len(release_checks.read_runs(self.home)), 1)
        self.assertEqual(release_checks.read_loop_state(self.home, "probe")["state"], "stopped")

        # Waking from backoff via SIGUSR2 runs the second iteration immediately.
        release_checks.write_loop_want(self.home, "probe", True)

        def nudge_once_in_backoff() -> None:
            wait_until(
                lambda: (release_checks.read_loop_state(self.home, "probe") or {}).get("state") == "backoff",
                seconds=dilated(30),
                what="supervisor to enter backoff before run_now",
                watching=[loops_dir],
            )
            os.kill(os.getpid(), signal.SIGUSR2)

        helper2 = threading.Thread(target=nudge_once_in_backoff)
        helper2.start()
        self.addCleanup(helper2.join)
        supervisor2 = Supervisor(
            self.repository, self.home, check, 1, self.commit,
            continuous=True, head_reader=lambda _: self.commit, exec_on_script_change=False,
            max_iterations=2,
        )
        self.assertEqual(supervisor2.supervise(None, own_output=False), 0)
        self.assertEqual(len(release_checks.read_runs(self.home)), 3)

        # Moving canonical HEAD during backoff wakes up immediately and resets consecutive_failures.
        write_file(self.repository / release_checks.CONFIG,
                   json.dumps({"schema": 1, "checks": [check_document(steps=[["sh", "-c", "exit 0"]])]}))
        commit_all(self.repository)
        next_commit = git(self.repository, "rev-parse", "HEAD")
        git(self.repository, "checkout", "--quiet", "--detach", self.commit)
        current_head = [self.commit]

        def move_head_once_in_backoff() -> None:
            wait_until(
                lambda: (release_checks.read_loop_state(self.home, "probe") or {}).get("state") == "backoff",
                seconds=dilated(30),
                what="supervisor to enter backoff before commit move",
                watching=[loops_dir],
            )
            current_head[0] = next_commit
            os.kill(os.getpid(), signal.SIGUSR1)

        helper3 = threading.Thread(target=move_head_once_in_backoff)
        helper3.start()
        self.addCleanup(helper3.join)
        supervisor3 = Supervisor(
            self.repository, self.home, check, 1, self.commit,
            continuous=True, head_reader=lambda _: current_head[0], exec_on_script_change=False,
            backoff_poll_seconds=0.1, max_iterations=2,
        )
        self.assertEqual(supervisor3.supervise(None, own_output=False), 0)
        latest = release_checks.read_runs(self.home)[0]
        self.assertEqual(latest["commit"], next_commit)
        self.assertEqual(latest["state"], "passed")
        self.assertEqual(release_checks.read_loop_state(self.home, "probe")["consecutive_failures"], 0)


class CommandLineTests(unittest.TestCase):
    def test_show_names_the_failure_its_output_and_its_last_lines(self) -> None:
        home = temp_dir(self)
        entry = record("all-tests", "failed")
        entry["attempts"] = [{"number": 1, "state": "failed", "steps": [{
            "command": ["make", "test-all-profile"], "exit_code": 2, "log": "run-1-step-1.log",
            "artifacts": None, "failures": ["job-a: FAILED: boom"]}]}]
        directory = home / "runs" / entry["run_id"]
        write_file(directory / "run.json", json.dumps(entry))
        write_file(directory / "run-1-step-1.log", "building\njob-a: FAILED: boom\nthe end\n")
        with capture_streams() as (stdout, _):
            self.assertEqual(release_checks.main_with(["--home", os.fspath(home), "show", entry["run_id"]]), 0)
        text = stdout.getvalue()
        self.assertIn("verdict:   failed", text)
        self.assertIn("failed:      job-a: FAILED: boom", text)
        self.assertIn(os.fspath(directory / "run-1-step-1.log"), text)
        self.assertIn("    the end", text)

    def test_status_lists_every_check_with_its_colour(self) -> None:
        home = temp_dir(self)
        entry = record("all-tests", "passed", commit=OLD)
        write_file(home / "runs" / entry["run_id"] / "run.json", json.dumps(entry))
        with capture_streams() as (stdout, _):
            self.assertEqual(release_checks.main_with(["--home", os.fspath(home), "status", "--json"]), 0)
        document = json.loads(stdout.getvalue())
        colours = {item["check"]: item["colour"] for item in document["checks"]}
        self.assertEqual(colours["all-tests"], "yellow")
        self.assertEqual(set(colours) - {"all-tests"}, {check.id for check in load_checks(ROOT)} - {"all-tests"})
        self.assertTrue(all(colour == "grey" for check, colour in colours.items() if check != "all-tests"))

    def test_outside_a_git_checkout_the_runs_are_named_with_home(self) -> None:
        with self.assertRaisesRegex(ReleaseCheckError, "--home"):
            release_checks.default_home(temp_dir(self))

    def test_failures_command_lists_all_failed_runs_with_breakdown_and_json(self) -> None:
        home = temp_dir(self)
        passed = record("all-tests", "passed", commit=HEAD, at=1)
        write_file(home / "runs" / passed["run_id"] / "run.json", json.dumps(passed))
        for at, msg in [(2, "job-a: FAILED: boom"), (3, "job-a: FAILED: boom"), (4, "job-b: FAILED: timeout")]:
            entry = record("all-tests", "failed", commit=HEAD, at=at)
            entry["artifacts_pruned"] = at == 2
            entry["attempts"] = [{"number": 1, "state": "failed", "steps": [{
                "command": ["make", "test-all-profile"], "exit_code": 2, "log": "run-1-step-1.log",
                "artifacts": None, "artifacts_pruned": at == 2, "failures": [msg]}]}]
            directory = home / "runs" / entry["run_id"]
            write_file(directory / "run.json", json.dumps(entry))
            write_file(directory / "run-1-step-1.log", f"{msg}\n")
        with capture_streams() as (stdout, _):
            self.assertEqual(
                release_checks.main_with(["--home", os.fspath(home), "failures", "all-tests", "--commit", HEAD]),
                0,
            )
        text = stdout.getvalue()
        self.assertIn("commit totals: 1 passed, 3 failed", text)
        self.assertIn("2x  job-a: FAILED: boom", text)
        self.assertIn("1x  job-b: FAILED: timeout", text)
        self.assertIn("artifacts: pruned", text)
        with capture_streams() as (stdout, _):
            self.assertEqual(
                release_checks.main_with(["--home", os.fspath(home), "failures", "all-tests", "--commit", HEAD, "--json"]),
                0,
            )
        payload = json.loads(stdout.getvalue())
        self.assertEqual(payload["commit_totals"], {"passed": 1, "failed": 3})
        self.assertEqual(len(payload["failed_runs"]), 3)
        self.assertEqual(payload["failed_runs"][0]["failures"], ["job-b: FAILED: timeout"])

    def test_history_filters_by_failed_and_commit_prefix(self) -> None:
        home = temp_dir(self)
        for commit, state, at in [(OLD, "failed", 1), (HEAD, "passed", 2), (HEAD, "failed", 3)]:
            entry = record("all-tests", state, commit=commit, at=at)
            write_file(home / "runs" / entry["run_id"] / "run.json", json.dumps(entry))
        with capture_streams() as (stdout, _):
            self.assertEqual(
                release_checks.main_with(["--home", os.fspath(home), "history", "all-tests", "--failed", "--commit", HEAD[:8], "--json"]),
                0,
            )
        items = json.loads(stdout.getvalue())
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]["requested_unix_ms"], 3)

    def test_a_run_that_is_not_kept_is_refused_plainly(self) -> None:
        with capture_streams() as (_, stderr):
            self.assertEqual(release_checks.main_with(["--home", os.fspath(temp_dir(self)), "show",
                                                       "20261214T000000Z-all-tests-000001"]), 1)
        self.assertIn("no run 20261214T000000Z-all-tests-000001 is kept", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()

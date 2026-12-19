#!/usr/bin/env python3
from __future__ import annotations

import itertools
import json
import os
from pathlib import Path
import random
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
# Discovery in tests/vm puts this directory on the path; naming the module from
# the checkout root, as the hunt's own instructions do, does not.
sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
import directory_watch  # noqa: E402
from directory_watch import wait_until  # noqa: E402
import flake_hunt  # noqa: E402
from flake_hunt import (  # noqa: E402
    Hunt,
    Lane,
    choose_lanes,
    classify,
    derive_lanes,
    failing_check_names,
    render_failure_report,
    render_summary,
)
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
from host_pressure import dilated  # noqa: E402
from pool_host_stand_in import StandInSDScheduler  # noqa: E402
from process_scope import descendant_scope, subreaper  # noqa: E402
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    RAN_ONE_TEST,
    add_worktree,
    capture_streams,
    clean_environ,
    commit_all,
    enter_clean_environ,
    enter_patches,
    git,
    init_git_repo,
    job_def,
    patch_attrs,
    read_json,
    temp_dir,
    write_file,
    write_host_repositories,
    write_job_definitions,
    write_json,
)

TICK_SECONDS = 2.0
SUPERVISOR_PATIENCE = 600 * TICK_SECONDS


def lane_state(streak=0, status="idle", family="tests", runs=0, failures=0):
    return {"streak": streak, "status": status, "family": family, "runs": runs, "failures": failures,
            "reason": "", "last_outcome": "", "last_run_at": None, "last_report": 0, "description": ""}


def hunt_state(**overrides) -> dict:
    return {
        "hunt_id": "h", "head": "abc", "phase": "hunting", "started_at": 0.0,
        "counters": {}, "reports": [], "builds": {}, "running": {}, "lanes": {},
        **overrides,
    }


def make_hunt(directory: Path, *, root: Path | None = None, lanes: tuple[Lane, ...] | list[Lane] = (),
              head: str | None = None, repositories: str | None = None, options: dict | None = None,
              clock=None, log=None, **kwargs) -> Hunt:
    root = directory.parent if root is None else root
    kwargs.setdefault("inventory", lambda _head, items=list(lanes): (items, {}))
    if head is not None:
        kwargs.setdefault("head_reader", lambda: head)
    if repositories is not None:
        kwargs.setdefault("repositories_reader", lambda: repositories)
    hunt = Hunt(directory, root=root, options={} if options is None else options,
                clock=(lambda: 1000.0) if clock is None else clock, **kwargs)
    hunt.log = (lambda _message: None) if log is None else log
    if head is not None:
        hunt.adopt_head(head, "" if repositories is None else repositories)
    return hunt


def finish_hunt_run(hunt: Hunt, identity: str, running: dict, exit_code: int, *,
                    build: bool = False, log: Path | None = None, mkdir: bool = False) -> None:
    if mkdir:
        (hunt.directory / "runs" / f"{running['run']:06d}").mkdir(parents=True, exist_ok=True)
    result = {"exit_code": exit_code, "termination": "exited", **({"log": str(log)} if log is not None else {})}
    with patch_attrs(hunt, read_result=lambda *_a, **_kw: result), \
            patch_attrs(flake_hunt, exhausted_filesystem=lambda *_a, **_kw: None):
        (hunt.finish_build if build else hunt.finish_run)(identity, running, None, final=False)


def patch_sds(**stubs):
    def wrap(value):
        if isinstance(value, BaseException):
            def raiser(*_a, _err=value, **_kw):
                raise _err
            return raiser
        return value if callable(value) else (lambda *_a, _v=value, **_kw: _v)
    return patch_attrs(flake_hunt.sds, **{name: wrap(value) for name, value in stubs.items()})


def job(identifier: str, command: str, kind: str, **fields) -> dict:
    return job_def(identifier, command, kind=kind, description=f"The {identifier} fixture. More.", **fields)


def checkout(directory: Path, jobs: list[dict], names: dict[str, list[str]]) -> Path:
    repo = FixtureRepo(directory / "checkout", user_name="Flake Hunt", gitignore="/.artifacts/\n")
    write_job_definitions(repo.root, jobs)
    mapping = {".gitignore": {"jobs": []}, **{name: {"jobs": named} for name, named in names.items()}}
    repo.write_files({**{name: f"{name}\n" for name in names}, "tjm.json": mapping})
    repo.commit("fixture")
    return repo.root


class FastHost:

    def __init__(self) -> None:
        self.now = 1000.0

    def advance(self, seconds: float = TICK_SECONDS) -> None:
        self.now += seconds


class ChoiceTests(unittest.TestCase):
    def test_lowest_streak_runs_first(self):
        lanes = {"a": lane_state(3), "b": lane_state(0), "c": lane_state(1)}
        self.assertEqual(choose_lanes(lanes, {}, 2, random.Random(1)), ["b", "c"])

    def test_ties_are_decided_at_random_and_every_tied_lane_can_win(self):
        lanes = {"a": lane_state(0), "b": lane_state(0), "c": lane_state(0)}
        winners = {choose_lanes(lanes, {}, 1, random.Random(seed))[0] for seed in range(40)}
        self.assertEqual(winners, {"a", "b", "c"})

    def test_running_and_parked_lanes_are_skipped(self):
        lanes = {"running": lane_state(0, status="running"), "parked": lane_state(0, status="parked"),
                 "idle": lane_state(9)}
        self.assertEqual(choose_lanes(lanes, {"running": {"family": "tests"}}, 8, random.Random(0)), ["idle"])

    def test_nothing_is_offered_when_no_offer_is_free(self):
        lanes = {"a": lane_state(0), "b": lane_state(0)}
        self.assertEqual(choose_lanes(lanes, {}, 0, random.Random(0)), [])

    def test_vm_jobs_win_a_tie_and_are_never_capped(self):
        """The hunt once held VM jobs to eight at a time and every job to twelve;
        how many run is now the Test Worker Pool's decision alone."""
        lanes = {f"vm-{index}": lane_state(0, family="vm") for index in range(10)}
        lanes |= {"tests-x": lane_state(0), "tests-y": lane_state(0)}
        running = {f"vm-running-{index}": {"family": "vm"} for index in range(12)}
        for seed in range(30):
            chosen = choose_lanes(lanes, running, 10, random.Random(seed))
            self.assertEqual(sorted(chosen), sorted(f"vm-{index}" for index in range(10)),
                             "at the same streak every guest goes first, however many already run")

    def test_a_tie_is_decided_once_while_the_pool_waits_for_it(self):
        root = temp_dir(self)
        hunt = make_hunt(root / "hunt", options={"cap_hours": {}}, head_reader=lambda: "commit",
                         rng=random.Random(0))
        hunt.install_lanes([Lane(f"tests-{index}", "tests", "a job", ("true",)) for index in range(6)], {})
        hunt.offered = "tests-3"
        for _ in range(20):
            self.assertEqual(hunt.next_lane().identity, "tests-3",
                             "the job the pool is waiting to start stays the offer")
        hunt.state["lanes"]["tests-3"]["streak"] = 1
        self.assertNotEqual(hunt.next_lane().identity, "tests-3", "a lower streak takes the offer over")

    def test_a_lower_streak_beats_the_vm_jobs_and_a_tie_does_not(self):
        behind = {"vm-a": lane_state(4, family="vm"), "vm-b": lane_state(4, family="vm"),
                  "tests-x": lane_state(1), "tests-y": lane_state(1)}
        for seed in range(30):
            self.assertEqual(sorted(choose_lanes(behind, {}, 2, random.Random(seed))), ["tests-x", "tests-y"],
                             "a VM job four streaks ahead never takes an offer from a job at one")
        tied = {"vm-a": lane_state(1, family="vm"), "tests-x": lane_state(1)}
        for seed in range(30):
            self.assertEqual(choose_lanes(tied, {}, 1, random.Random(seed)), ["vm-a"],
                             "at the same streak the guest goes first")


class VerdictTests(unittest.TestCase):
    def test_exit_zero_passes(self):
        self.assertEqual(classify(0, "exited", "", False, None).outcome, "passed")

    def test_ordinary_failure(self):
        verdict = classify(1, "exited", "test a ... FAILED", False, None)
        self.assertEqual(verdict.outcome, "failed")
        self.assertIn("exit status 1", verdict.reason)

    def test_a_deadline_is_a_failure_of_the_check_never_a_host_condition(self):
        verdict = classify(124, "deadline", "", False, None)
        self.assertEqual(verdict.outcome, "failed")
        self.assertIn("not robust", verdict.reason)

    def test_load_in_the_output_is_never_a_host_condition(self):
        loaded = "load average: 300.12 298.40 250.00\nhost is oversubscribed\ntest x ... FAILED\n"
        self.assertEqual(classify(1, "exited", loaded, False, None).outcome, "failed")

    def test_no_space_left_is_a_host_condition(self):
        self.assertEqual(classify(1, "exited", "OSError: No space left on device", False, None).outcome, "host")
        self.assertEqual(classify(1, "exited", "", False, "the filesystem holding x has 0 MiB free").outcome, "host")

    def test_vm_preflight_status_is_a_host_condition(self):
        verdict = classify(78, "exited", "", False, None)
        self.assertEqual(verdict.outcome, "host")
        self.assertIn("/dev/kvm", verdict.reason)

    def test_sigkill_is_a_host_condition_only_with_out_of_memory_evidence(self):
        self.assertEqual(classify(137, "exited", "", True, None).outcome, "host")
        self.assertEqual(classify(137, "exited", "", False, None).outcome, "failed")

    def test_only_a_kill_the_whole_host_running_out_made_is_out_of_memory_evidence(self):
        """A kill at a memory ceiling of a job's own cgroup, or of one of its
        tests', is that job's failure; the kernel names the cgroup whose
        ceiling it was (`oom_memcg`)."""

        def memcg(group):
            return (f"oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,"
                    f"oom_memcg={group},task_memcg={group},task=fixture,pid=4242,uid=1000")

        reaped = "oom_reaper: reaped process 4242 (fixture), now anon-rss:0kB, file-rss:0kB, shmem-rss:0kB"
        for group in ("/seeddesk-background-work.service/job-3",
                      "/system.slice/seeddesk-background-work.service/job-12/test-40"):
            with self.subTest(group=group):
                self.assertFalse(flake_hunt.host_oom(
                    f"{memcg(group)}\nMemory cgroup out of memory: Killed process 4242 (fixture)\n{reaped}\n"))
        self.assertTrue(flake_hunt.host_oom(
            "oom-kill:constraint=CONSTRAINT_NONE,nodemask=(null),cpuset=/,mems_allowed=0,global_oom,"
            "task_memcg=/seeddesk-background-work.service/job-3,task=fixture,pid=4242,uid=1000\n"
            f"Out of memory: Killed process 4242 (fixture)\n{reaped}\n"))
        self.assertTrue(flake_hunt.host_oom(memcg("/user.slice/user-1000.slice")),
                        "a ceiling that is no job's own")
        self.assertTrue(flake_hunt.host_oom(memcg("/seeddesk-background-work.service")),
                        "the background group's own ceiling is shared by every job")
        self.assertFalse(flake_hunt.host_oom(f"{reaped}\n"))

    def test_cancelled_runs_are_failures_with_their_own_words(self):
        verdict = classify(143, "cancelled", "", False, None)
        self.assertEqual(verdict.outcome, "failed")
        self.assertIn("cancelled", verdict.reason)


class NameTests(unittest.TestCase):
    def test_a_tests_job_names_the_rust_and_python_tests_it_failed(self):
        log = (
            "test lock::claims_after_contention ... ok\n"
            "test lock::claims_under_load ... FAILED\n"
            "test janitor::passes ... FAILED\n"
            "\nfailures:\n    janitor::passes\n    lock::claims_under_load\n\n"
            "test result: FAILED. 12 passed; 2 failed\n"
            "FAIL: test_holds_slot (test_gate_slots.PoolTests.test_holds_slot)\n"
            "ERROR: test_reads (test_gate_slots.PoolTests)\n"
        )
        self.assertEqual(failing_check_names("tests", log), [
            "lock::claims_under_load", "janitor::passes",
            "test_gate_slots.PoolTests.test_holds_slot", "test_gate_slots.PoolTests.test_reads"])

    def test_vm_names_come_from_the_failure_summary(self):
        summary = (
            "VM failure summary\nMode: desktop\nSelection: sshfs; executed guest-preflight -> sshfs\n"
            "Last causal boundary: +51585ms case/failed at case.desktop.sshfs.\n"
            "What the run reported:\n  RuntimeError: captured write-through state\n"
        )
        self.assertEqual(failing_check_names("vm", "", summary), ["desktop/sshfs"])
        self.assertEqual(flake_hunt.vm_reported(summary), "RuntimeError: captured write-through state")

    def test_no_names_when_nothing_matched(self):
        self.assertEqual(failing_check_names("check", "compiler error"), [])


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.root = checkout(temp_dir(self), [
            job("build-lib", "true", "build", skip_hashing=True),
            job("build-unused", "true", "build", skip_hashing=True),
            job("osv-lib", "true", "check", skip_hashing=True),
            job("fmt-lib", "true", "format"),
            job("tests-lib", "true", "tests", depends_on=["build-lib"]),
            job("vm-desktop-chain", "./scripts/run-vm-layer.sh --mode desktop --case sshfs", "vm",
                depends_on=["build-lib"]),
        ], {"lib.rs": ["build-lib", "tests-lib", "fmt-lib", "osv-lib", "vm-desktop-chain"],
            "unused.rs": ["build-unused"]})
        self.head = git(self.root, "rev-parse", "HEAD")

    def test_every_job_is_hunted_and_the_builds_run_beside_them(self):
        lanes, inputs = derive_lanes(self.root, self.head, None)
        by_identity = {lane.identity: lane for lane in lanes}
        self.assertEqual(sorted(by_identity), ["build-lib", "build-unused", "fmt-lib", "osv-lib", "tests-lib",
                                               "vm-desktop-chain"],
                         "skip_hashing checks and format jobs are hunted like any other")
        self.assertEqual(by_identity["tests-lib"].builds, ("build-lib",))
        self.assertEqual(by_identity["vm-desktop-chain"].mode, "desktop")
        # A check that answers to the outside world runs once per HEAD; every
        # other job keeps its streak.
        self.assertEqual({identity for identity, lane in by_identity.items() if lane.once}, {"osv-lib"})
        self.assertEqual(by_identity["tests-lib"].description, "The tests-lib fixture")
        self.assertEqual(inputs["build-lib"], frozenset({"lib.rs"}))

    def test_a_selection_narrows_the_jobs_and_keeps_the_builds_they_need(self):
        lanes, _inputs = derive_lanes(self.root, self.head, "^tests-")
        self.assertEqual([lane.identity for lane in lanes], ["build-lib", "tests-lib"])
        with self.assertRaisesRegex(flake_hunt.HuntError, "matched no job"):
            derive_lanes(self.root, self.head, "^nothing$")


class RenderingTests(unittest.TestCase):
    NOW = 1_000_000.0

    def health(self, running: dict, measured: dict) -> dict:
        return flake_hunt.running_health(temp_dir(self), running, measured, self.NOW)

    def running_entry(self, run: int, elapsed: float, silent: float, **extra) -> dict:
        return {"run": run, "started_at": self.NOW - elapsed, "last_output_at": self.NOW - silent, **extra}

    def kind_rows(self, text: str) -> list[str]:
        return [line for line in text.splitlines() if " jobs · streak min " in line]

    def stuck_report(self, number: int, run: int, lane: Lane, **extra) -> str:
        return render_failure_report({
            "number": number, "kind": "stuck", "commit": "abcdef1234567", "run": run, "started": self.NOW,
            "silent": 320.0, "log": f"/hunt/runs/{run:06d}/job/output.log", "host": {"load_1m": 3.0, "cpus": 32},
            "lane": lane.record(), **extra,
        })

    def test_summary_names_problem_zones_kinds_builds_and_running_jobs(self):
        now = self.NOW
        state = hunt_state(
            head="abcdef1234567", started_at=now - 3700,
            counters={"passed": 10, "failed": 2, "host": 0, "runs": 12}, reports=[1, 2], host_condition=None,
            builds={"build-runtime": {"status": "running", "runs": 1, "failures": 0, "reason": ""},
                    "build-lib": {"status": "failed", "runs": 2, "failures": 1, "reason": "report #0001"}},
            lanes={
                "vm-desktop-sshfs": lane_state(0, status="parked", family="vm", runs=3, failures=2) | {"last_report": 2},
                "tests-lib": lane_state(4, runs=4),
            },
            running={"tests-lib": {"family": "tests", "started_at": now - 90, "run": 5}},
        )
        text = render_summary(state, now, handed={1})
        self.assertIn("HEAD abcdef123", text)
        self.assertIn("Builds for abcdef123: 1 running, 1 failed", text)
        self.assertIn("Failed builds, whose jobs wait for canonical to move: build-lib", text)
        self.assertIn("up 1h01m", text)
        self.assertIn("0 inconclusive, 0 host conditions · reports not yet handed to a repair chat: 1 (#0002)", text)
        self.assertIn("failed 2 of 3 runs, parked until its repair lands (report #0002)", text)
        self.assertIn("  vm     1 jobs", text)
        self.assertIn("Running: tests-lib (1m30s)", text)

    def test_a_stopped_hunts_clock_stops_with_it(self):
        now = self.NOW
        state = hunt_state(head="abcdef1234567", phase="stopped", started_at=now - 7200,
                           stopped_at=now - 3500, written_at=now - 3500)
        self.assertIn("· ran 1h01m", render_summary(state, now))
        self.assertIn("· ran 1h01m", render_summary(state, now + 86400))
        # A hunt stopped before the stop was recorded ends at its last write.
        del state["stopped_at"]
        self.assertIn("· ran 1h01m", render_summary(state, now + 86400))

    def test_a_running_job_past_twice_its_usual_duration_or_silent_is_flagged_stuck(self):
        running = {
            "py-gate-lanes": self.running_entry(1, 500, 10.0, live_output=True, progress_unfinished=["the_walk"]),
            "vm-desktop-sshfs": self.running_entry(2, 150, 10.0, live_output=True, venue="buildhost@192.0.2.10"),
            "tests-lib": self.running_entry(3, 420, 400.0, live_output=True, venue="buildhost@192.0.2.10"),
        }
        measured = {"py-gate-lanes": {"seconds": 40.0}, "vm-desktop-sshfs": {"seconds": 250.0}}
        health = self.health(running, measured)
        self.assertEqual(health["py-gate-lanes"]["stuck"], ["has run 8m20s, over twice its usual 40s"])
        self.assertEqual(health["py-gate-lanes"]["unfinished"], ["the_walk"])
        self.assertEqual(health["vm-desktop-sshfs"]["stuck"], [])
        self.assertEqual(health["vm-desktop-sshfs"]["usual"], 250.0)
        # Remote runners with SDScheduler live_output telemetry are checked just like local runs.
        self.assertEqual(health["tests-lib"]["stuck"], ["has written nothing for 6m40s"])
        self.assertEqual(health["tests-lib"]["venue"], "buildhost@192.0.2.10")

    def test_a_short_job_is_not_stuck_for_running_one_minute_more_than_twice_its_usual(self):
        health = self.health({"fmt-lib": self.running_entry(1, 50, 5.0)}, {"fmt-lib": {"seconds": 5.0}})
        self.assertEqual(health["fmt-lib"]["stuck"], [])

    def test_a_build_is_never_measured_against_another_runs_duration(self):
        running = {
            "build-xserver": self.running_entry(1, 61.74, 5.0, family="build"),
            "tests-lib": self.running_entry(2, 61.74, 5.0, family="tests"),
            "build-runtime-desktop": self.running_entry(3, 420, 400.0, family="build"),
        }
        health = self.health(running, {name: {"seconds": 0.243} for name in running})
        self.assertEqual(health["build-xserver"]["stuck"], [])
        self.assertIsNone(health["build-xserver"]["usual"])
        self.assertEqual(health["tests-lib"]["stuck"], ["has run 1m01s, over twice its usual 0s"])
        self.assertEqual(health["build-runtime-desktop"]["stuck"], ["has written nothing for 6m40s"])

    def test_a_build_span_in_a_check_has_no_comparable_warm_duration(self):
        running = {
            "clippy-cold": self.running_entry(1, 420, 5.0, family="check", progress_kinds=["build"],
                                              progress_unfinished=["Cargo clippy"]),
            "clippy-silent": self.running_entry(2, 420, 400.0, family="check", progress_kinds=["build"],
                                                progress_unfinished=["Cargo clippy"]),
            "check-finished-build": self.running_entry(3, 420, 5.0, family="check", progress_kinds=["tests"],
                                                       progress_unfinished=["a check"]),
            "check-with-test": self.running_entry(4, 420, 5.0, family="check", progress_kinds=["build", "tests"],
                                                  progress_unfinished=["a test"]),
        }
        health = self.health(running, {name: {"seconds": 1.0} for name in running})
        self.assertIsNone(health["clippy-cold"]["usual"])
        self.assertEqual(health["clippy-cold"]["stuck"], [])
        self.assertEqual(health["clippy-cold"]["unfinished"], ["Cargo clippy"])
        self.assertEqual(health["clippy-silent"]["rules"], ["silence"])
        self.assertEqual(health["check-finished-build"]["rules"], ["duration"])
        self.assertEqual(health["check-with-test"]["rules"], ["duration"])

    def test_the_summary_names_a_stuck_job_and_how_to_inspect_it(self):
        now = self.NOW
        state = hunt_state(
            started_at=now - 60,
            running={"py-gate-lanes": {"family": "tests", "started_at": now - 500, "run": 1},
                     "vm-full-protocols": {"family": "vm", "started_at": now - 90, "run": 2}},
        )
        health = {
            "py-gate-lanes": {"usual": 40.0, "stuck": ["has run 8m20s, over twice its usual 40s"],
                              "unfinished": ["the_walk"], "pid": 11, "log": "/runs/000001/job/output.log"},
            "vm-full-protocols": {"usual": 186.0, "stuck": [], "unfinished": [], "pid": 12, "log": "x"},
        }
        text = render_summary(state, now, health=health)
        self.assertIn("Running: py-gate-lanes (8m20s, usually 40s), vm-full-protocols (1m30s, usually 3m06s)", text)
        self.assertIn("Stuck? py-gate-lanes has run 8m20s, over twice its usual 40s; unfinished: the_walk. "
                      "Inspect it while it runs: its log /runs/000001/job/output.log.", text)
        self.assertNotIn("Stuck? vm-full-protocols", text)

    def test_every_failure_the_runs_line_counts_is_named_below_it_builds_included(self):
        # Builds keep their failures across HEADs but have no streak; before
        # they were listed, a hunt whose only failures were builds said
        # "20 failed" above "none yet" and "0 failures" in every kind.
        state = hunt_state(
            head="7602c67c4aa", started_at=1.0, counters={"passed": 5, "failed": 2}, reports=[1, 2],
            lanes={"tests-lib": lane_state(3, runs=4, failures=1)},
            builds={
                "build-app-mint": {"status": "built", "runs": 4, "failures": 1, "reason": "", "last_report": 2},
                "build-lib": {"status": "built", "runs": 4, "failures": 0, "reason": ""},
            },
        )
        text = render_summary(state, 1.0, handed={1, 2})
        zones = text.split("Problem zones")[1].split("Kinds:")[0]
        self.assertIn("tests-lib       streak 3  failed 1 of 4 runs", zones)
        self.assertIn("build-app-mint  build     failed 1 of 4 runs, built at 7602c67c4 (last report #0002)", zones)
        self.assertNotIn("build-lib ", zones)
        self.assertIn("  build  2 jobs · runs once per commit · 0 never run · 1 failures · 2 built for 7602c67c4", text)

    def test_problem_zones_list_failed_jobs_lowest_streak_first_in_aligned_columns(self):
        state = hunt_state(lanes={
            "clean": lane_state(0, runs=5),
            "often-failing": lane_state(17, runs=120, failures=9),
            "a-long-job-identity": lane_state(3, runs=8, failures=1),
            "parked": lane_state(0, status="parked", runs=19, failures=2) | {"last_report": 40},
        })
        text = render_summary(state, 1.0)
        zone = text.split("lowest streak first):\n", 1)[1].split("\nKinds:", 1)[0].splitlines()[:3]
        self.assertEqual([line.split()[0] for line in zone], ["parked", "a-long-job-identity", "often-failing"],
                         "only failed jobs, the lowest streak first")
        for column in ("streak", "failed", " of ", " runs"):
            self.assertEqual(len({line.index(column) for line in zone}), 1, f"{column!r} lines up: {zone}")
        self.assertTrue(self.kind_rows(text))

    def test_kind_rows_line_up_whatever_their_numbers(self):
        lanes = {f"vm-{index}": lane_state(index, family="vm", runs=index) for index in range(12)}
        lanes |= {"t": lane_state(5, runs=100, failures=12), "f": lane_state(0, family="format")}
        kinds = self.kind_rows(render_summary(hunt_state(lanes=lanes), 1.0))
        self.assertEqual(len(kinds), 3)
        for column in ("jobs", "/ median", "/ max", "never run", "failures"):
            self.assertEqual(len({line.index(column) for line in kinds}), 1, f"{column!r} lines up: {kinds}")

    def test_checks_that_run_once_per_commit_do_not_pin_their_kinds_minimum(self):
        """Previously, the check row read "streak min 4" for an hour: the
        advisory checks run once per commit and had seen four, while every
        other check stood at 8 or more."""
        lanes = {f"clippy-{index}": lane_state(8 + index % 2, runs=9) for index in range(4)}
        lanes |= {f"osv-{index}": lane_state(4, runs=4) | {"once": True} for index in range(3)}
        # A state written before lanes recorded `once` still names them done.
        lanes |= {"host-preflight": lane_state(4, status="done", runs=4)}
        state = hunt_state(lanes=lanes)
        (row,) = self.kind_rows(render_summary(state, 1.0))
        self.assertIn("8 jobs · streak min 8 / median 8 / max 9", row)
        self.assertTrue(row.endswith("· 4 run once per commit, streak 4"), row)
        # A kind made only of such checks still reports their streaks.
        state["lanes"] = {"osv-a": lane_state(4, runs=4) | {"once": True}}
        (row,) = self.kind_rows(render_summary(state, 1.0))
        self.assertIn("1 jobs · streak min 4", row)
        self.assertNotIn("once per commit", row)

    def test_waiting_reports_are_written_as_runs(self):
        self.assertEqual(flake_hunt.report_ranges([3, 1, 2, 5, 7, 8]), "#0001–#0003, #0005, #0007–#0008")
        self.assertIn("reports not yet handed to a repair chat: 40 (#0001, #0003–#0041)",
                      render_summary(hunt_state(reports=list(range(1, 42))), 1.0, handed={2}))

    def test_an_excerpt_quotes_what_the_failing_tool_said(self):
        rust = {"kind": "failure", "log_tail": "test a ... ok\nthread 'x::y' (12) panicked at src/x.rs:4:5:\n"
                "assertion failed: left == right\nnote: run with `RUST_BACKTRACE=1`\n"}
        self.assertEqual(flake_hunt.failure_excerpt(rust),
                         ["thread 'x::y' (12) panicked at src/x.rs:4:5:", "assertion failed: left == right"])
        clippy = {"kind": "failure", "log_tail": "warning: w\nerror: needless clone\n   --> src/a.rs:1:2\n  |\n"}
        self.assertEqual(flake_hunt.failure_excerpt(clippy), ["error: needless clone", "--> src/a.rs:1:2"])
        python = {"kind": "failure", "log_tail": "Traceback (most recent call last):\n  File \"t.py\"\n"
                  "vm_acceptance.executor.IncompleteOperation: the scenario failed\nnote: n\n"}
        self.assertEqual(flake_hunt.failure_excerpt(python),
                         ["vm_acceptance.executor.IncompleteOperation: the scenario failed"])
        vm = {"kind": "failure", "log_tail": "noise", "vm_reported": "RuntimeError: guest\n  Caused by: x\n"}
        self.assertEqual(flake_hunt.failure_excerpt(vm), ["RuntimeError: guest", "Caused by: x"])
        quiet = {"kind": "failure", "log_tail": "one\nsuite failed: 1\ntwo\n"}
        self.assertEqual(flake_hunt.failure_excerpt(quiet), ["suite failed: 1"])
        self.assertEqual(flake_hunt.failure_excerpt({"kind": "host", "reason": "no space"}), ["no space"])

    def test_a_failure_report_names_the_job_the_commit_and_the_streak(self):
        record = {
            "number": 7, "kind": "failure",
            "lane": Lane("vm-desktop-sshfs", "vm", "Boots one desktop guest",
                         ("/bin/bash", "-c", "./scripts/run-vm-layer.sh --case sshfs"), mode="desktop").record(),
            "commit": "abcdef1234567", "run": 143, "started": 1_000_000.0, "duration": 492.0,
            "reason": "exit status 1", "streak_before": 4, "lane_failures": 2, "lane_runs": 6,
            "log": "/hunt/runs/000143/job/output.log", "log_tail": "last line",
            "host": {"load_1m": 41.2, "cpus": 32},
            "check_names": ["desktop/sshfs"], "vm_artifacts": ["/wt/tests/vm/artifacts/desktop-1"],
            "vm_summary": "VM failure summary\nMode: desktop\n", "vm_reported": "RuntimeError: captured",
            "runner": "builder-a",
        }
        text = render_failure_report(record)
        self.assertIn("report #0007: job vm-desktop-sshfs failed", text)
        self.assertIn("Runner:    builder-a", text)
        self.assertIn("Commit:    abcdef123 (canonical when the run started)", text)
        self.assertIn("I hit a flaky test: <name>", text)
        self.assertIn("  desktop/sshfs", text)
        self.assertIn("VM run:    /wt/tests/vm/artifacts/desktop-1", text)
        self.assertIn("load 41.2 on 32 CPUs", text)
        self.assertIn("Load, pressure and slowness are never the explanation", text)
        self.assertIn("was 4 (passing runs in a row before this one)", text)
        self.assertIn("widens that file's tjm.json entry", text)
        self.assertIn("parked until its repair lands", text)

    def test_build_and_host_reports_say_what_they_are(self):
        build = render_failure_report({
            "number": 1, "kind": "build", "commit": "abcdef1234567", "run": 3, "reason": "exit status 101",
            "lane": Lane("build-lib", "build", "Builds the library", ("/bin/bash", "-c", "cargo build")).record(),
            "log": "/hunt/runs/000003/job/output.log", "log_tail": "error[E0308]"})
        self.assertIn("build job build-lib failed for commit abcdef123", build)
        self.assertIn("wait until canonical moves; every other job keeps running", build)
        self.assertIn("error[E0308]", build)
        self.assertIn("Runner:    local", build)
        host = render_failure_report({"number": 2, "kind": "host", "reason": "no space"})
        self.assertIn("Runner:    local", host)
        self.assertIn("not a test failure and no streak changed", host)
        self.assertIn("Load, pressure, slowness and timeouts are never host conditions", host)

    def test_a_stuck_report_says_what_to_inspect_while_the_run_still_runs(self):
        text = self.stuck_report(
            4, 12, Lane("py-gate-lanes", "tests", "Runs the gate's lane tests", ("/bin/true",)),
            elapsed=500.0, usual=40.0, venue="buildhost@192.0.2.10", unfinished=["gate::lanes::the_walk"],
            stuck=["has run 8m20s, over twice its usual 40s", "has written nothing for 5m20s"], log_tail="last words",
        )
        self.assertIn("report #0004: job py-gate-lanes looks stuck while it runs", text)
        self.assertIn("running for 8m20s; it usually passes in 40s", text)
        self.assertIn("Why it looks stuck: has run 8m20s, over twice its usual 40s; has written nothing for 5m20s.",
                      text)
        self.assertIn("  gate::lanes::the_walk", text)
        self.assertIn("Runner:    buildhost@192.0.2.10", text)
        self.assertIn("The run is still going. Inspect it before anything ends it: its log and SDScheduler status.", text)
        self.assertIn("last words", text)

    def test_a_stuck_builds_report_claims_no_usual_duration(self):
        text = self.stuck_report(
            1, 2, Lane("build-runtime-desktop", "build", "Builds the desktop generation", ("/bin/true",)),
            elapsed=400.0, usual=None, pid=4242, stuck=["has written nothing for 5m20s"], unfinished=[],
            log_tail="Compiling",
        )
        self.assertIn("running for 6m40s; a build has no usual duration, so only silence flags it", text)
        self.assertNotIn("usually passes", text)
        self.assertNotIn("never measured passing", text)

    def test_the_claims_say_which_reports_a_repair_chat_took(self):
        home = temp_dir(self)
        directory = home / "hunts" / "20260101-000000-abc"
        claims = home / flake_hunt.CLAIMS_DIRECTORY
        write_json(claims / "tests-a.json", {
            "job": "tests-a", "handled": [f"{directory.name}#0003", "20250101-000000-old#0004",
                                          f"{directory.name}#x", 7]})
        write_json(claims / "tests-b.json", {"job": "tests-b", "handled": [f"{directory.name}#0010"]})
        write_file(claims / "broken.json", "not json")
        self.assertEqual(flake_hunt.handed_reports(directory, home), {3, 10},
                         "another hunt's reports and malformed keys are not this hunt's")


class StuckCheckTests(unittest.TestCase):

    def test_the_runs_one_check_flags_for_the_same_reason_share_one_group(self):
        # Met: one check flagged four builds stuck for the same
        # reason, and each report started a repair chat of its own for one cause.
        base = temp_dir(self)
        now = 1_000_000.0
        runs = (("tests-a", 420.0, 5.0), ("tests-b", 420.0, 5.0), ("tests-c", 420.0, 400.0),
                ("tests-d", 30.0, 5.0))
        hunt = make_hunt(base / "hunts" / "h", root=base, home=base, clock=lambda: now,
                         measurements=lambda: {identity: {"seconds": 10.0} for identity, _, _ in runs})
        hunt.state["head"] = "abcdef1234567"
        for run, (identity, elapsed, silent_for) in enumerate(runs, 1):
            log = write_file(hunt.directory / "runs" / f"{run:06d}" / "job" / "output.log", "working\n")
            os.utime(log, (now - silent_for, now - silent_for))
            hunt.lanes[identity] = Lane(identity, "tests", f"Runs {identity}", ("/bin/true",))
            hunt.state["running"][identity] = {"run": run, "family": "tests", "head": "abcdef1234567",
                                               "started_at": now - elapsed, "last_output_at": now - silent_for}
        hunt.report_stuck()
        reports = hunt.directory / "reports"
        records = {record["lane"]["identity"]: record
                   for record in (read_json(path) for path in sorted(reports.glob("*.json")))}
        first_text = (reports / "0001.txt").read_text()
        alone_text = (reports / "0003.txt").read_text()
        self.assertEqual(sorted(records), ["tests-a", "tests-b", "tests-c"])
        self.assertEqual(records["tests-a"]["group"], "stuck-0001")
        self.assertEqual(records["tests-b"]["group"], "stuck-0001")
        self.assertEqual(records["tests-a"]["flagged_with"], [{"job": "tests-b", "number": 2}])
        self.assertEqual(records["tests-b"]["flagged_with"], [{"job": "tests-a", "number": 1}])
        self.assertIn("Flagged in the same check for the same reason, and handed to the same repair chat, "
                      "because one cause often stops several runs at once: tests-b (report #0002).", first_text)
        self.assertEqual(records["tests-c"]["group"], "stuck-0003")
        self.assertEqual(records["tests-c"]["flagged_with"], [])
        self.assertNotIn("Flagged in the same check", alone_text)
        self.assertEqual(hunt.state["running"]["tests-b"]["stuck_report"], 2)
        self.assertNotIn("stuck_report", hunt.state["running"]["tests-d"])


class NamespaceProtocolTests(unittest.TestCase):
    def fake_peer(self, chunks: list[bytes], sendall=None) -> mock.MagicMock:
        peer = mock.MagicMock()
        peer.__enter__.return_value = peer
        peer.recv.side_effect = chunks
        peer.sendall.side_effect = sendall
        return peer

    def test_start_acknowledges_only_after_publishing_the_host_pid_and_state(self):
        directory = temp_dir(self)
        hunt = make_hunt(directory, root=directory, clock=lambda: 123.0)

        def ready(message):
            self.assertEqual(message, b"R")
            self.assertEqual((directory / flake_hunt.PID_FILE).read_text(), "424242\n")
            state = read_json(directory / flake_hunt.STATE_FILE)
            self.assertEqual(state["supervisor_pid"], 424242)
            self.assertEqual(state["supervisor_namespace_pid"], os.getpid())
            self.assertEqual(state["written_at"], 123.0)

        peer = self.fake_peer([bytes([byte]) for byte in b"424242\n"], sendall=ready)
        with patch_attrs(socket, socket=lambda *_a, **_kw: peer):
            hunt.publish_start("fixture-ready")
        peer.connect.assert_called_once_with("fixture-ready")
        peer.sendall.assert_called_once_with(b"R")
        peer.shutdown.assert_called_once_with(socket.SHUT_RDWR)

    def test_invalid_start_acknowledgement_leaves_no_pid_or_state(self):
        directory = temp_dir(self)
        hunt = make_hunt(directory, root=directory, clock=lambda: 123.0)
        peer = self.fake_peer([b"1", b"\n"])
        with patch_attrs(socket, socket=lambda *_a, **_kw: peer), self.assertRaises(flake_hunt.HuntError):
            hunt.publish_start("fixture-ready")
        self.assertFalse((directory / flake_hunt.PID_FILE).exists())
        self.assertFalse((directory / flake_hunt.STATE_FILE).exists())


class EvidenceTests(unittest.TestCase):
    """A VM report carries the run's own artifacts, never an overlapping job's."""

    EMPTY_EVIDENCE = {"vm_artifacts": [], "vm_summary": "", "vm_reported": ""}

    def setUp(self):
        self.root = temp_dir(self)
        self.lane = Lane("vm-full-chain", "vm", "a VM job", ("run.sh",), mode="full")

    def make_run(self, artifacts, name, summary, age):
        directory = artifacts / name
        write_file(directory / "failure-summary.txt", summary)
        stamp = 1000.0 - age
        os.utime(directory, (stamp, stamp))
        return directory

    def failure_record(self, log: str, names: list[str], evidence: dict) -> dict:
        return dict(kind="failure", number=1, lane=self.lane.record(), commit="a" * 40, run=1,
                    started=700.0, duration=1.0, reason="failed", streak_before=0,
                    lane_failures=1, lane_runs=1, log="own.log", log_tail=log,
                    check_names=names, **evidence)

    def test_a_path_the_log_names_outside_the_fetched_folder_is_never_read(self):
        fetched = self.root / "fetched"
        mine = self.make_run(fetched, "full-mine", "VM failure summary\nSelection: display-configuration\n"
                             "What the run reported:\n  IncompleteOperation: mine\n", age=60)
        outside = self.make_run(self.root / "tests" / "vm" / "artifacts", "full-outside",
                                "VM failure summary\nSelection: shutdown\n"
                                "What the run reported:\n  TransportRefused: foreign\n", age=5)
        hunt = make_hunt(self.root / "hunt", options={"cap_hours": {}}, head_reader=lambda: "commit")
        log = f"[full] worker exit 1\n[full] artifacts retained at {outside}\n1 VM layer failed\n"
        evidence = hunt.vm_evidence(fetched)
        self.assertEqual(evidence["vm_artifacts"], [str(mine)])
        self.assertEqual(evidence["vm_reported"], "IncompleteOperation: mine")
        empty = self.root / "empty"
        empty.mkdir()
        for fetched_dir in (None, empty):
            evidence = hunt.vm_evidence(fetched_dir)
            self.assertEqual(evidence, self.EMPTY_EVIDENCE)
            names = failing_check_names(self.lane.family, log, evidence["vm_summary"])
            self.assertEqual(names, [])
            self.assertNotIn("foreign", render_failure_report(self.failure_record(log, names, evidence)))

    def test_foreign_summaries_never_replace_the_local_failure(self):
        artifacts = self.root / "tests/vm/artifacts"
        hunt = make_hunt(self.root / "hunt")
        log = "case/failed case.full.display-configuration\nWhat the run reported:\n  IncompleteOperation: local error\n"
        for count in (1, 2):
            self.make_run(artifacts, f"full-foreign-{count}",
                          "VM failure summary\nSelection: shutdown\nWhat the run reported:\n  TransportRefused: foreign error\n", age=count)
            evidence = hunt.vm_evidence(None)
            self.assertEqual(evidence, self.EMPTY_EVIDENCE)
            names = failing_check_names(self.lane.family, log, evidence['vm_summary'])
            self.assertEqual(names, ["full/display-configuration"])
            record = self.failure_record(log, names, evidence)
            for text in (render_failure_report(record), "\n".join(flake_hunt.failure_excerpt(record))):
                self.assertNotIn("shutdown", text)
                self.assertNotIn("foreign error", text)
                self.assertIn("local error", text)


class RepositoryIdentityTests(unittest.TestCase):
    def test_each_named_repository_is_named_with_the_commit_its_checkout_stands_at(self):
        directory = temp_dir(self)
        clone = directory / "clone"
        head = init_git_repo(clone, commit_message="apps", allow_empty=True)
        host_input = write_host_repositories(directory / "host.json", [
            ("our-apps", clone, None),
            ("gone", directory / "gone", None),
        ])
        with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(host_input)}):
            identity = flake_hunt.repository_identity()
        self.assertEqual(identity, f"our-apps@{head} gone@none")
        with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(directory / "missing.json")}), \
                self.assertRaises(flake_hunt.HuntError):
            flake_hunt.repository_identity()
        with mock.patch.dict(os.environ, clean_environ(drop_names=("SEEDDESK_APP_REPOSITORIES",)), clear=True):
            self.assertEqual(flake_hunt.repository_identity(), "")


class OnceCheckCompositionTests(unittest.TestCase):
    def test_a_pass_only_discharges_the_composition_where_it_started(self):
        initial = "apps@" + "b" * 40
        for current_head, current in (("a" * 40, "apps@" + "c" * 40),
                                      ("a" * 40, ""),
                                      ("a" * 40, initial + " other@" + "d" * 40),
                                      ("e" * 40, initial), ("a" * 40, initial)):
            with self.subTest(head=current_head, repositories=current), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                lane = Lane("once-check", "check", "Checks outside inputs", ("true",), once=True)
                hunt = make_hunt(root / "hunt", lanes=[lane], head="a" * 40, repositories=initial)
                running = {"run": 1, "family": lane.family, "head": "a" * 40,
                           "repositories": initial, "started_at": 1000.0, "venue": "local"}
                hunt.adopt_head(current_head, current)
                finish_hunt_run(hunt, lane.identity, running, 0, mkdir=True)
                moved = current_head != running['head'] or current != initial
                self.assertEqual(hunt.state['lanes'][lane.identity]['status'], 'idle' if moved else 'done')
                self.assertEqual(hunt.state['lanes'][lane.identity]['streak'], 1)
                self.assertEqual(hunt.next_lane(), lane if moved else None)
                self.assertEqual(hunt.state['reports'], [])
                if moved:
                    finish_hunt_run(hunt, lane.identity,
                                    running | dict(run=2, head=current_head, repositories=current), 0, mkdir=True)
                    self.assertEqual(hunt.state['lanes'][lane.identity]['status'], 'done')
                    self.assertIsNone(hunt.next_lane())
                    finish_hunt_run(hunt, lane.identity,
                                    running | dict(run=3, head=current_head, repositories=current), 7, mkdir=True)
                    self.assertEqual(hunt.state['lanes'][lane.identity]['status'], 'parked')
                    self.assertEqual(len(hunt.state['reports']), 1)


class BuildCompositionTests(unittest.TestCase):
    """Complete held builds on an explicit composition and clock, without
    letting subprocess timing decide whether the repository change wins."""

    def setUp(self):
        base = temp_dir(self)
        self.head = "a" * 40
        self.repositories = "our-apps@" + "b" * 40
        self.build_id = "build-app-mint"
        self.reader = Lane("tests-app-mint", "tests", "Reads the app build", ("/bin/true",),
                           builds=(self.build_id,))
        build = Lane(self.build_id, "build", "Builds the app", ("/bin/true",))
        self.logged: list[str] = []
        self.hunt = make_hunt(base / "hunt", lanes=[build, self.reader], head=self.head,
                              repositories=self.repositories, log=self.logged.append)
        self.running = {"run": 1, "head": self.head, "repositories": self.repositories, "started_at": 990.0}

    def complete(self, running, exit_code):
        self.hunt.state["builds"][self.build_id]["status"] = "running"
        finish_hunt_run(self.hunt, self.build_id, running, exit_code, build=True)

    def test_a_build_finishing_after_a_repository_change_rebuilds_before_readers_and_reports_nothing(self):
        for repositories in ("our-apps@" + "c" * 40, "", self.repositories + " more-apps@" + "d" * 40):
            for exit_code in (0, 7):
                with self.subTest(repositories=repositories, exit_code=exit_code):
                    self.hunt.adopt_head(self.head, repositories)
                    self.complete(self.running, exit_code)
                    build = self.hunt.state["builds"][self.build_id]
                    self.assertEqual(build["status"], "stale")
                    self.assertEqual(build["failures"], 0)
                    self.assertEqual(self.hunt.state["counters"]["failed"], 0)
                    self.assertFalse(self.hunt.runnable(self.reader))
                    self.assertEqual(self.hunt.startable_builds(), [self.build_id])
                    self.assertEqual(self.hunt.state["reports"], [])
                    self.assertEqual(list((self.hunt.directory / "reports").iterdir()), [])
                    self.assertIn("asset repositories moved", self.logged[-1])
                    self.complete(self.running | {"run": 2, "repositories": repositories}, 0)
                    self.assertTrue(self.hunt.runnable(self.reader))

    def test_a_build_finishing_after_head_moves_is_also_stale_for_both_outcomes(self):
        self.hunt.adopt_head("e" * 40, self.repositories)
        for exit_code in (0, 7):
            with self.subTest(exit_code=exit_code):
                self.complete(self.running, exit_code)
                self.assertFalse(self.hunt.build_ready(self.build_id))
                self.assertEqual(self.hunt.startable_builds(), [self.build_id])
                self.assertEqual(self.hunt.state["reports"], [])
                self.assertEqual(self.hunt.state["counters"]["failed"], 0)

    def test_inconclusive_build_logs_are_pruned_without_releasing_readers_or_reporting_failures(self):
        for moved in ("head", "repositories"):
            with self.subTest(moved=moved):
                self.hunt.passing_runs.clear()
                self.hunt.adopt_head("e" * 40 if moved == "head" else self.head,
                                     "other-apps@" + "f" * 40 if moved == "repositories" else self.repositories)
                with patch_attrs(flake_hunt, RETAINED_PASSING_RUNS=2):
                    for number, exit_code in enumerate((0, 7, 0), start=1):
                        write_file(self.hunt.directory / "runs" / f"{number:06d}" / "output.log",
                                   "inconclusive build")
                        self.complete(self.running | {"run": number}, exit_code)
                self.assertFalse((self.hunt.directory / "runs" / "000001").exists())
                self.assertTrue((self.hunt.directory / "runs" / "000002" / "output.log").exists())
                self.assertTrue((self.hunt.directory / "runs" / "000003" / "output.log").exists())
                self.assertFalse(self.hunt.runnable(self.reader))
                self.assertEqual(self.hunt.state["builds"][self.build_id]["status"], "stale")
                self.assertEqual(self.hunt.state["builds"][self.build_id]["failures"], 0)
                self.assertEqual(self.hunt.state["counters"]["failed"], 0)
                self.assertEqual(self.hunt.state["reports"], [])

    def test_a_matching_failed_build_still_reports_and_holds_its_readers(self):
        self.complete(self.running, 7)
        self.assertEqual(self.hunt.state["builds"][self.build_id]["status"], "failed")
        self.assertFalse(self.hunt.runnable(self.reader))
        self.assertEqual(self.hunt.startable_builds(), [])
        self.assertEqual(self.hunt.state["counters"]["failed"], 1)
        report = read_json(self.hunt.directory / "reports" / "0001.json")
        self.assertEqual((report["kind"], report["commit"]), ("build", self.head))

    def test_host_condition_build_logs_are_pruned_without_build_credit(self):
        with patch_attrs(flake_hunt, RETAINED_PASSING_RUNS=2):
            for number in range(1, 4):
                write_file(self.hunt.directory / "runs" / f"{number:06d}" / "output.log", "host condition")
                self.complete(self.running | {"run": number}, flake_hunt.VM_PREFLIGHT_UNUSABLE_STATUS)
        self.assertFalse((self.hunt.directory / "runs" / "000001").exists())
        self.assertEqual(self.hunt.passing_runs, [2, 3])
        self.assertFalse(self.hunt.runnable(self.reader))
        self.assertEqual(self.hunt.state["builds"][self.build_id]["runs"], 0)
        self.assertEqual(self.hunt.state["builds"][self.build_id]["failures"], 0)
        self.assertEqual(self.hunt.state["counters"]["host"], 3)
        self.assertEqual(self.hunt.state["counters"]["failed"], 0)
        self.assertEqual(self.hunt.state["counters"]["passed"], 0)

    def test_readiness_requires_the_recorded_repository_composition(self):
        self.complete(self.running, 0)
        self.assertTrue(self.hunt.build_ready(self.build_id))
        build = self.hunt.state["builds"][self.build_id]
        build["built_repositories"] = "our-apps@" + "c" * 40
        self.assertFalse(self.hunt.build_ready(self.build_id))
        del build["built_repositories"]
        self.assertFalse(self.hunt.build_ready(self.build_id), "an unrecorded composition proves nothing")

    def test_a_host_condition_is_still_reported_when_repositories_moved(self):
        self.hunt.adopt_head(self.head, "")
        self.complete(self.running, flake_hunt.VM_PREFLIGHT_UNUSABLE_STATUS)
        self.assertEqual(self.hunt.state["counters"]["host"], 1)
        self.assertEqual(self.hunt.state["counters"]["failed"], 0)
        self.assertFalse(self.hunt.runnable(self.reader))
        report = read_json(self.hunt.directory / "reports" / "0001.json")
        self.assertEqual(report["kind"], "host")


class RunRetentionTests(unittest.TestCase):
    def finish_outcome(self, hunt: Hunt, lane: Lane, number: int, outcome: str,
                       log_text: str | None = None, *, stuck_report: int | None = None) -> None:
        log = hunt.directory / "runs" / f"{number:06d}" / "job" / "output.log"
        if log_text is not None:
            write_file(log, log_text)
        running = {
            "run": number, "started_at": 990.0,
            "head": "c" * 40 if outcome == "head" else hunt.state["head"],
            "repositories": "" if outcome == "repositories" else hunt.state["repositories"],
            **({"stuck_report": stuck_report} if stuck_report is not None else {}),
        }
        exit_code = (flake_hunt.VM_PREFLIGHT_UNUSABLE_STATUS if outcome == "host"
                     else 7 if outcome in ("head", "repositories") else 0)
        finish_hunt_run(hunt, lane.identity, running, exit_code, log=log)

    def test_stuck_report_logs_survive_every_retained_outcome_without_changing_accounting(self):
        for family in ("tests", "build"):
            for outcome in ("passed", "host", "head", "repositories"):
                with self.subTest(family=family, outcome=outcome), tempfile.TemporaryDirectory() as temporary:
                    root = Path(temporary)
                    lane = Lane(f"{family}-fixture", family, "A fixture job", ("/bin/true",))
                    hunt = make_hunt(root / "hunt", lanes=[lane], head="a" * 40,
                                     repositories="our-apps@" + "b" * 40)
                    old_log = write_file(hunt.directory / "runs" / "000001" / "job" / "output.log",
                                         "the stuck run's evidence")
                    report = hunt.queue_report({
                        "kind": "stuck", "lane": lane.record(), "commit": hunt.state["head"], "run": 1,
                        "started": 990.0, "elapsed": 10.0, "log": str(old_log), "stuck": ["fixture"],
                    })
                    # The small retention budget exercises exactly the same prune
                    # as the production 100-run budget, without a hundred fixtures.
                    with patch_attrs(flake_hunt, RETAINED_PASSING_RUNS=2), \
                            mock.patch.object(hunt, "retain_passing_run", wraps=hunt.retain_passing_run) as retain:
                        self.finish_outcome(hunt, lane, 1, outcome, stuck_report=report)
                        for number in range(2, 5):
                            self.finish_outcome(hunt, lane, number, outcome, "an ordinary retained run")
                        self.assertEqual(retain.call_args_list, [mock.call(2), mock.call(3), mock.call(4)])
                    retained_report = read_json(hunt.directory / "reports" / f"{report:04d}.json")
                    self.assertEqual(Path(retained_report["log"]).read_text(), "the stuck run's evidence")
                    self.assertFalse((hunt.directory / "runs" / "000002").exists())
                    self.assertEqual(hunt.passing_runs, [3, 4])
                    if family == "build":
                        state = hunt.state["builds"][lane.identity]
                        self.assertEqual((state["runs"], state["failures"]), (0 if outcome == "host" else 4, 0))
                        self.assertEqual(state["status"], "built" if outcome == "passed" else "stale")
                    else:
                        state = hunt.state["lanes"][lane.identity]
                        self.assertEqual((state["streak"], state["runs"], state["failures"]),
                                         (4, 4, 0) if outcome == "passed" else (0, 0, 0))
                        self.assertEqual(state["status"], "idle")
                    self.assertEqual(hunt.state["counters"], {
                        "passed": 4 if family == "tests" and outcome == "passed" else 0,
                        "runs": 4 if family == "tests" and outcome == "passed" else 0,
                        "failed": 0, "host": 4 if outcome == "host" else 0,
                        "inconclusive": 4 if family == "tests" and outcome in ("head", "repositories") else 0,
                    })

    def test_host_and_inconclusive_logs_are_pruned_without_changing_streaks(self):
        for outcome in ("host", "head", "repositories"):
            with self.subTest(outcome=outcome), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                lane = Lane("tests-fixture", "tests", "A fixture job", ("/bin/true",))
                hunt = make_hunt(root / "hunt", lanes=[lane], head="a" * 40,
                                 repositories="our-apps@" + "b" * 40)
                state = hunt.state["lanes"][lane.identity]
                state["streak"] = state["runs"] = 4
                hunt.state["counters"]["runs"] = hunt.state["counters"]["passed"] = 4
                with patch_attrs(flake_hunt, RETAINED_PASSING_RUNS=2):
                    for number in range(1, 4):
                        self.finish_outcome(hunt, lane, number, outcome, "no candidate verdict")
                self.assertFalse((hunt.directory / "runs" / "000001").exists())
                self.assertTrue((hunt.directory / "runs" / "000002" / "job" / "output.log").exists())
                self.assertTrue((hunt.directory / "runs" / "000003" / "job" / "output.log").exists())
                self.assertEqual(hunt.passing_runs, [2, 3])
                self.assertEqual((state["streak"], state["runs"], state["failures"]), (4, 4, 0))
                self.assertEqual(state["status"], "idle")
                self.assertEqual(hunt.state["counters"], {"passed": 4, "failed": 0, "runs": 4,
                                 "host": 3 if outcome == "host" else 0,
                                 "inconclusive": 0 if outcome == "host" else 3})
                reports = [read_json(path) for path in (hunt.directory / "reports").glob("*.json")]
                self.assertEqual([report["kind"] for report in reports], ["host"] if outcome == "host" else [])


class SupervisorTests(unittest.TestCase):

    def setUp(self):
        self.base = temp_dir(self)
        self.enterContext(subreaper())
        self.enterContext(descendant_scope())
        enter_clean_environ(
            self,
            drop_names=("SEEDDESK_BACKGROUND_WORK_SOCKET", "SEEDDESK_TEST_WORKER_CGROUP",
                        "SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_TEST_WORKER_SINCE",
                        "SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_GATE_SHARED_STATE",
                        "SDSCHEDULER_SOCKET", "SDSCHEDULER_STATE_DIR", "SEEDDESK_SDSCHEDULER_PLACED"),
            extra={"SDSCHEDULER_STATE_DIR": os.fspath(self.base / "sdscheduler-state"),
                   STORE_ENVIRONMENT: os.fspath(self.base / "store")},
        )
        self.marks = self.base / "marks"
        self.fail_switch = write_file(self.marks / "fail", "1")
        self.build_fails = self.marks / "build-fails"
        self.osv_fails = self.marks / "osv-fails"
        self.gate = self.marks / "gate"
        self.root = checkout(self.base, [
            job("build-lib", f'[ ! -e {self.build_fails} ] || exit 7; echo built >> {self.marks}/builds; '  # atomic-write: exempt a log appended by every build; read only once the build finished
                             f'cp lib.txt {self.marks}/built-from', "build", skip_hashing=True),
            job("tests-steady", f'test -e {self.marks}/built-from && cmp -s lib.txt {self.marks}/built-from '
                                f'&& {RAN_ONE_TEST}', "tests", depends_on=["build-lib"]),
            job("tests-flaky", f"if [ -f {self.fail_switch} ]; then echo 'test lock::under_load ... FAILED'; "
                               f"exit 1; fi; echo 'test lock::under_load ... ok'; {RAN_ONE_TEST}", "tests"),
            job("tests-slow", f"{directory_watch.await_command(shlex.quote(os.fspath(self.gate)))}; {RAN_ONE_TEST}", "tests",
                depends_on=["build-lib"]),
            job("osv-lib", f"echo ran >> {self.marks}/osv; [ ! -e {self.osv_fails} ] || "  # atomic-write: exempt a log appended by every run; osv_runs() reads it once the lane is done
                           "{ echo 'RUSTSEC-0000-0000: an advisory appeared'; exit 1; }",
                "check", skip_hashing=True),
        ], {"lib.txt": ["build-lib", "tests-steady", "osv-lib"], "flaky.txt": ["tests-flaky"],
            "slow.txt": ["tests-slow"]})
        # Detached hunt checkout follows main via follow_canonical on ticks (never while an unreaped
        # run reads files); the editor worktree supplies new commits as in production.
        git(self.root, "checkout", "-q", "--detach")
        self.editor = add_worktree(self.root, self.base / "editor", start_point="main")
        self.select = [None]
        self.offset = [0.0]
        self.ended: set[str] = set()
        self.measured: dict[str, dict] = {}
        self.host = FastHost()
        self.scheduler = StandInSDScheduler()
        self.enterContext(self.scheduler.install())
        # Stub host inputs: exhausted_filesystem (<2 GiB triggers pause + host report),
        # oom_evidence, and clock initialized to real time so run-file timestamps match before
        # advancing only on ticks.
        enter_patches(self, flake_hunt, exhausted_filesystem=lambda *_a, **_kw: None,
                      oom_evidence=lambda *_a, **_kw: False)
        started, ticks_from = time.time(), self.host.now
        self.home = self.base / "home"
        (self.home / flake_hunt.CLAIMS_DIRECTORY).mkdir(parents=True)
        self.logged: list[str] = []
        self.hunt = make_hunt(
            self.home / "hunts" / "h", root=self.root, home=self.home, options={"cap_hours": {}},
            head_reader=lambda: flake_hunt.follow_canonical(self.root, "main"),
            inventory=lambda head: derive_lanes(self.root, head, self.select[0]), rng=random.Random(7),
            clock=lambda: started + (self.host.now - ticks_from) + self.offset[0],
            measurements=lambda: dict(self.measured), log=self.logged.append,
        )
        self.addCleanup(self.hunt.shutdown)
        self.hunt.write_state()

    def tick_until(self, condition, what):
        started = self.host.now
        while not condition():
            if self.host.now - started > SUPERVISOR_PATIENCE:
                self.fail(f"gave up waiting for {what} after {SUPERVISOR_PATIENCE:g} s of the hunt's ticks: "
                          f"{json.dumps(self.hunt.state, indent=1, default=str)}\n" + "\n".join(self.logged))
            self.hunt.tick()
            if condition():
                return
            self.between_ticks(wait=True)

    def between_ticks(self, *, wait=False):
        self.host.advance()
        job_pairs = [(req["req_id"], identity) for identity, req in self.hunt.active_requests.items()
                     if not self.holds(identity)]
        if not job_pairs or not wait:
            return
        self.scheduler.wait_for_any_finish([], job_pairs=job_pairs, timeout=120.0)

    def holds(self, identity: str) -> bool:
        return identity == "tests-slow" and not self.gate.exists() and identity not in self.ended

    def end_run(self, identity: str) -> None:
        self.ended.add(identity)
        self.scheduler.kill_job(identity, signal.SIGKILL)

    def lane(self, identity):
        return self.hunt.state["lanes"][identity]

    def build(self, identity="build-lib"):
        return self.hunt.state["builds"][identity]

    def commit(self, name: str) -> str:
        before = git(self.root, "rev-parse", "HEAD")
        with (self.editor / name).open("a") as stream:
            stream.write("changed\n")
        git(self.editor, "commit", "-q", "-am", f"change {name}")
        self.assertEqual(git(self.root, "rev-parse", "HEAD"), before,
                         "a commit must not change the files under a run the hunt has not reaped")
        return git(self.editor, "rev-parse", "HEAD")

    def settle_claim(self, identity: str, state: str, landed: str | None = None) -> None:
        """Record what the Mutator records once a repair chat's work landed or its claim was let go."""
        write_json(self.home / flake_hunt.CLAIMS_DIRECTORY / f"{identity}.json", {
            "job": identity, "state": state, "landed_oid": landed,
            "settled_unix_ms": int(self.hunt.clock() * 1000) + 1})

    def request(self, action: str, identity: str) -> None:
        write_json(self.hunt.directory / flake_hunt.REQUESTS_DIRECTORY / f"{time.monotonic_ns()}.json",
                   {"action": action, "job": identity})

    def reports(self) -> list[dict]:
        return [read_json(path) for path in sorted((self.hunt.directory / "reports").glob("*.json"))]

    def report_text(self, number: int) -> str:
        return (self.hunt.directory / "reports" / f"{number:04d}.txt").read_text(encoding="utf-8")

    def start_all(self, *marks: Path) -> str:
        for mark in (self.gate, *marks):
            write_file(mark, "")
        head = git(self.root, "rev-parse", "HEAD")
        self.hunt.adopt_head(head)
        return head

    def start_slow(self, repositories: str | None = None) -> str:
        self.select[0] = "^tests-slow$"
        head = git(self.root, "rev-parse", "HEAD")
        self.hunt.adopt_head(head, repositories)
        self.tick_until(
            lambda: "tests-slow" in self.hunt.state["running"] and "tests-slow" in self.scheduler.active_pids(),
            "the slow job to start",
        )
        return head

    def tick_times(self, count: int, *, between: bool = True, offset_step: float = 0.0) -> None:
        for _ in range(count):
            if offset_step:
                self.offset[0] += offset_step
            self.hunt.tick()
            if between:
                self.between_ticks()

    def mark_built(self, build_id: str = "build-lib") -> str:
        head = git(self.root, "rev-parse", "HEAD")
        self.hunt.adopt_head(head)
        self.build(build_id).update(
            status="built", built_for=head, built_repositories=self.hunt.state.get("repositories", ""),
        )
        return head

    def test_a_build_runs_first_and_a_failure_parks_its_job_and_queues_a_report(self):
        head = self.start_all()
        self.assertEqual(self.hunt.state["phase"], "hunting")
        self.assertEqual(self.build()["status"], "stale")
        self.tick_until(lambda: self.lane("tests-flaky")["runs"] >= 1 and self.lane("tests-steady")["runs"] >= 2,
                        "both jobs to run")
        self.assertEqual(self.build()["status"], "built")
        self.assertEqual(self.build()["runs"], 1, "a build runs once for its HEAD, not once per reader")
        self.assertEqual(self.lane("tests-flaky")["status"], "parked")
        self.assertEqual((self.lane("tests-flaky")["streak"], self.lane("tests-flaky")["failures"]), (0, 1))
        self.assertGreaterEqual(self.lane("tests-steady")["streak"], 2)
        reports = self.reports()
        self.assertEqual(len(reports), 1)
        record = reports[0]
        self.assertEqual(record["check_names"], ["lock::under_load"])
        self.assertEqual(record["commit"], head)
        text = self.report_text(1)
        self.assertIn("job tests-flaky failed", text)
        self.assertIn("I hit a flaky test", text)
        runs_before = self.lane("tests-flaky")["runs"]
        self.tick_until(lambda: self.lane("tests-steady")["runs"] >= 4, "more steady runs")
        self.assertEqual(self.lane("tests-flaky")["runs"], runs_before, "a parked job waits for its repair")

    def test_the_hunts_progress_is_waited_for_however_little_real_time_the_machine_gives(self):
        """Patching `dilated=0.0` proves `tick_until` waits depend only on hunt events and stand-in
        ticks rather than real-time budgets.
        """
        with patch_attrs(sys.modules[__name__], dilated=lambda seconds: 0.0):
            self.test_a_build_runs_first_and_a_failure_parks_its_job_and_queues_a_report()

    def test_a_parked_job_waits_for_its_repair_to_land_and_rebuilds_before_its_readers_run(self):
        self.start_all()
        self.tick_until(lambda: self.lane("tests-flaky")["status"] == "parked", "the flaky job to park")
        self.fail_switch.unlink()
        unrelated = self.commit("slow.txt")
        self.tick_until(lambda: self.hunt.state["head"] == unrelated, "the unrelated commit to be seen")
        # Every HEAD gets its build once no reader of the last one runs; the
        # count below asks for this one, so it is waited for before HEAD moves.
        self.tick_until(lambda: self.build()["built_for"] == unrelated, "the build for the unrelated commit")
        self.settle_claim("tests-flaky", "investigating")
        self.tick_times(10)
        self.assertEqual(self.lane("tests-flaky")["status"], "parked", "an investigating claim holds the job")
        # A landing the hunt worktree does not stand on yet releases nothing.
        other = git(self.root, "commit-tree", "-p", unrelated, "-m", "elsewhere",
                    git(self.root, "rev-parse", "HEAD^{tree}"))
        self.settle_claim("tests-flaky", "landed", other)
        self.tick_times(10)
        self.assertEqual(self.lane("tests-flaky")["status"], "parked", "the landing is not on canonical yet")
        head = self.commit("lib.txt")
        self.settle_claim("tests-flaky", "landed", head)
        self.tick_until(lambda: self.hunt.state["head"] == head, "the repair to be seen")
        self.tick_until(lambda: self.lane("tests-flaky")["streak"] >= 1, "the repaired job to pass")
        self.tick_until(lambda: self.build()["built_for"] == head, "the build for the new HEAD")
        steady_runs = self.lane("tests-steady")["runs"]
        self.tick_until(lambda: self.lane("tests-steady")["runs"] > steady_runs, "a reader of the new build")
        # A reader that started at an earlier commit may still be running when
        # the fixture commits, and fail against the changed file; that run is
        # inconclusive and reports nothing. None may fail at the new commit.
        self.assertEqual([report["run"] for report in self.reports()
                          if report["lane"]["identity"] == "tests-steady"], [],
                         "no reader ever ran on outputs the build had not remade for its commit")
        self.assertEqual((self.marks / "builds").read_text().count("built"), 3)

    def test_a_claim_settled_before_the_failure_releases_nothing(self):
        self.settle_claim("tests-flaky", "released")
        self.offset[0] += 1.0  # The failure comes after the claim on the hunt's clock.
        self.start_all()
        self.tick_until(lambda: self.lane("tests-flaky")["status"] == "parked", "the flaky job to park")
        self.tick_times(10)
        self.assertEqual(self.lane("tests-flaky")["status"], "parked",
                         "a claim about an earlier repair says nothing about this failure")
        self.settle_claim("tests-flaky", "released")
        self.tick_until(lambda: self.lane("tests-flaky")["runs"] >= 2, "the released job to run again")

    def test_a_reset_from_the_panel_zeroes_the_streak_and_runs_a_parked_job_again(self):
        self.start_all()
        self.tick_until(lambda: self.lane("tests-flaky")["status"] == "parked"
                        and self.lane("tests-steady")["streak"] >= 2, "a streak and a parked job")
        self.request("reset", "tests-steady")
        self.request("reset", "tests-flaky")
        self.request("reset", "no-such-job")
        self.request("explode", "tests-steady")
        self.hunt.apply_requests()
        self.assertEqual(self.lane("tests-steady")["streak"], 0)
        self.assertEqual(self.lane("tests-flaky")["status"], "idle")
        self.assertEqual(list((self.hunt.directory / flake_hunt.REQUESTS_DIRECTORY).iterdir()), [],
                         "every request is consumed, the ones it could not honour included")

    def test_the_hunt_takes_no_free_space_reading_of_its_own_from_the_machine(self):
        """Below 2 GiB free under its directory/checkout, the hunt pauses with
        `flake_hunt.exhausted_filesystem`; tests must stay isolated from small host TMPDIR free
        space.
        """
        class Machine:
            def __getattr__(self, name):
                return getattr(os, name)

            @staticmethod
            def statvfs(path):
                raise AssertionError(f"the hunt read the free space of {path} from the machine")

        with patch_attrs(flake_hunt, os=Machine()):
            self.test_a_build_runs_first_and_a_failure_parks_its_job_and_queues_a_report()

    def test_the_hunts_clock_moves_with_its_ticks_not_with_real_time(self):
        """Advances real time +60s per reading (past `STUCK_SILENCE_SECONDS`) to verify stuck
        detection uses only hunt ticks rather than wall-clock silence.
        """
        real, readings = time.time, itertools.count()
        with patch_attrs(time, time=lambda: real() + 60 * next(readings)):
            self.test_a_build_runs_first_and_a_failure_parks_its_job_and_queues_a_report()

    def test_a_condition_a_held_run_cannot_bring_is_decided_on_the_hunts_ticks(self):
        """Waiting for held tests-slow between ticks would stall conditions needing a second tick
        until the 3h run cap; conditions must be decided on hunt ticks, failing immediately by name
        if unreached.
        """
        held = []

        def refusing_a_held_run(condition, *, exits=(), **keywords):
            if set(exits) & set(held):
                raise AssertionError("tick_until waited for the end of a run the test holds")
            return wait_until(condition, exits=exits, **keywords)

        self.start_slow()
        held.append(self.scheduler.active_pids()["tests-slow"])
        ticks = [0]
        tick = self.hunt.tick

        def counted():
            ticks[0] += 1
            tick()

        self.hunt.tick = counted
        with patch_attrs(sys.modules[__name__], wait_until=refusing_a_held_run):
            self.tick_until(lambda: ticks[0] >= 2, "a condition the second tick brings")
            with self.assertRaisesRegex(AssertionError, "gave up waiting for a condition no tick brings"):
                self.tick_until(lambda: False, "a condition no tick brings")
        self.assertIn("tests-slow", self.scheduler.active_pids(), "the held run still runs")

    def test_a_failure_while_canonical_moved_under_the_run_is_inconclusive_and_reports_nothing(self):
        self.start_slow()
        second = self.commit("slow.txt")
        self.tick_until(lambda: self.hunt.state["head"] == second, "the new HEAD to be seen")
        self.end_run("tests-slow")
        self.tick_until(lambda: "tests-slow" not in self.hunt.state["running"], "the killed run to be reaped")
        self.assertEqual(self.lane("tests-slow")["status"], "idle")
        self.assertEqual((self.lane("tests-slow")["failures"], self.lane("tests-slow")["runs"]), (0, 0))
        self.assertEqual(self.hunt.state["counters"]["inconclusive"], 1)
        self.assertEqual(self.reports(), [], "a report would start a model on a run the checkout changed under")

    def test_a_failure_while_an_asset_repository_moved_under_the_run_is_inconclusive_and_reports_nothing(self):
        # The hunt runs canonical's jobs composed with the asset repositories the
        # Mutator names; a clone that moved is a HEAD that moved.
        named = ["our-apps@" + "a" * 40]
        self.hunt.repositories_reader = lambda: named[0]
        self.start_slow(named[0])
        self.assertEqual(self.hunt.state["running"]["tests-slow"]["repositories"], named[0])
        named[0] = "our-apps@" + "b" * 40
        self.tick_until(lambda: self.hunt.state["repositories"] == named[0], "the moved repository to be seen")
        self.assertEqual(self.build()["status"], "stale", "a moved repository rebuilds what reads it")
        self.end_run("tests-slow")
        self.tick_until(lambda: "tests-slow" not in self.hunt.state["running"], "the killed run to be reaped")
        self.assertEqual((self.lane("tests-slow")["failures"], self.lane("tests-slow")["runs"]), (0, 0))
        self.assertEqual(self.hunt.state["counters"]["inconclusive"], 1)
        self.assertEqual(self.reports(), [])
        self.assertTrue(any("asset repositories moved" in line for line in self.logged), self.logged)

    def test_a_run_that_looks_stuck_is_reported_once_while_it_runs_and_its_end_is_recorded(self):
        self.start_slow()
        self.tick_times(5, between=False)
        self.assertEqual(self.reports(), [], "a run younger than its usual duration and talking is not stuck")
        self.measured["tests-slow"] = {"seconds": 30.0}
        self.offset[0] = 600.0
        self.tick_until(lambda: self.reports(), "the stuck report")
        self.tick_times(5, between=False, offset_step=flake_hunt.STUCK_CHECK_SECONDS)
        (record,) = self.reports()
        self.assertEqual(record["kind"], "stuck")
        self.assertEqual(record["lane"]["identity"], "tests-slow")
        self.assertEqual(record["run"], self.hunt.state["running"]["tests-slow"]["run"])
        self.assertIn("over twice its usual 30s", "; ".join(record["stuck"]))
        self.assertIn("looks stuck while it runs", self.report_text(1))
        self.assertEqual(self.lane("tests-slow")["streak"], 0)
        self.assertIn("Report #0001 hands it to a repair chat",
                      render_summary(self.hunt.state, self.hunt.clock(),
                                     health=flake_hunt.running_health(self.hunt.directory, self.hunt.state["running"],
                                                                      self.measured, self.hunt.clock())))
        write_file(self.gate, "")
        self.tick_until(lambda: self.lane("tests-slow")["streak"] == 1, "the run to finish and count")

    def test_a_stale_build_waits_for_its_running_readers_and_new_readers_wait_for_it(self):
        self.start_slow()
        second = self.commit("slow.txt")
        self.tick_until(lambda: self.hunt.state["head"] == second, "the new HEAD to be seen")
        self.tick_times(10)
        self.assertEqual(self.build()["status"], "stale", "a build never rewrites what a running job reads")
        write_file(self.gate, "")
        self.tick_until(lambda: self.build()["built_for"] == second, "the build once its reader finished")
        self.assertEqual((self.marks / "builds").read_text().count("built"), 2)

    def test_a_failed_build_is_reported_and_holds_only_its_readers_until_head_moves(self):
        self.start_all(self.build_fails)
        self.tick_until(lambda: self.build()["status"] == "failed", "the build to fail")
        self.tick_until(lambda: self.lane("tests-flaky")["runs"] >= 2 or self.lane("tests-flaky")["status"] == "parked",
                        "the job that reads no build to keep running")
        self.assertEqual(self.lane("tests-steady")["runs"], 0)
        record = next(report for report in self.reports() if report["lane"]["identity"] == "build-lib")
        self.assertEqual(record["kind"], "build")
        self.assertIn("build job build-lib failed", self.report_text(record["number"]))
        self.build_fails.unlink()
        head = self.commit("lib.txt")
        self.tick_until(lambda: self.build()["built_for"] == head, "the build at the next commit")
        self.tick_until(lambda: self.lane("tests-steady")["runs"] >= 1, "its reader")

    def osv_runs(self) -> int:
        path = self.marks / "osv"
        return path.read_text().count("ran") if path.exists() else 0

    def test_a_check_that_answers_to_the_outside_world_runs_once_per_head(self):
        self.start_all()
        self.tick_until(lambda: self.lane("osv-lib")["status"] == "done"
                        and self.lane("tests-steady")["runs"] >= 3, "the steady job to keep running")
        self.assertEqual(self.osv_runs(), 1, "repeating it only asks crates.io and OSV the same question")
        self.assertEqual(self.lane("osv-lib")["streak"], 1)
        self.assertIn("Done for", render_summary(self.hunt.state))
        head = self.commit("flaky.txt")
        self.tick_until(lambda: self.hunt.state["head"] == head and self.lane("osv-lib")["status"] == "done"
                        and self.osv_runs() == 2, "the check at the next HEAD")
        self.assertEqual(self.lane("osv-lib")["streak"], 2)

    def test_a_failed_outside_world_check_is_reported_and_waits_for_its_repair(self):
        self.start_all(self.osv_fails)
        self.tick_until(lambda: self.lane("osv-lib")["status"] == "parked", "the check to fail")
        record = next(report for report in self.reports() if report["lane"]["identity"] == "osv-lib")
        self.assertEqual(record["kind"], "failure")
        self.tick_until(lambda: self.lane("tests-steady")["runs"] >= 3, "the other jobs to keep running")
        self.assertEqual(self.osv_runs(), 1, "a failed check is not asked again until its repair lands")
        self.osv_fails.unlink()
        head = self.commit("lib.txt")
        self.settle_claim("osv-lib", "landed", head)
        self.tick_until(lambda: self.hunt.state["head"] == head and self.lane("osv-lib")["status"] == "done",
                        "the check at the next HEAD")
        self.assertEqual(self.osv_runs(), 2)

    def test_shutdown_stops_running_jobs_without_counting_them(self):
        self.start_slow()
        self.hunt.shutdown()
        self.assertEqual(self.hunt.state["phase"], "stopped")
        self.assertEqual(self.hunt.state["running"], {})
        self.assertEqual(self.lane("tests-slow")["runs"], 0)

    def test_launch_batches_multiple_runnable_lanes_into_one_wave_and_reaps_as_each_finishes(self):
        self.start_all()
        self.tick_until(lambda: self.build()["status"] == "built", "initial build")
        # Both tests-flaky (already parked) and osv-lib (done) finished in wave 2;
        # now tests-steady and tests-slow should be batched into ONE multi-job request.
        self.tick_until(lambda: self.lane("tests-steady")["runs"] >= 1 and self.lane("tests-slow")["runs"] >= 1,
                        "batched steady + slow wave")
        batched = [sub for sub in self.scheduler.submissions if len(sub["jobs"]) >= 2]
        self.assertTrue(batched, f"expected multi-job wave submission, saw {self.scheduler.submissions}")

    def test_waiting_and_sandboxed_jobs_are_not_falsely_flagged_stuck_and_ipc_logs_materialize(self):
        now = 1_000_000.0
        waiting_health = flake_hunt.running_health(
            self.hunt.directory,
            {"tests-steady": {"run": 1, "family": "tests", "started_at": now - 900.0, "scheduler_state": "waiting"}},
            {"tests-steady": {"seconds": 10.0}}, now,
        )
        self.assertEqual(waiting_health, {})

        # 2. A running local job inside a sandbox whose host log path is unreadable sets live_output=False
        #    when the daemon doesn't report log_bytes/log_mtime, and uses IPC log_tail + exact exit 78 on reap.
        self.mark_built()
        status_reply: dict = {
            "id": 9001, "state": "active",
            "jobs": [{"id": "tests-steady", "state": "running", "runner": "local",
                      "log": "/nonexistent/sandbox-hidden/run.log"}],
        }
        with patch_sds(submit={"id": 9001, "state": "active"}, status=lambda *_a, **_kw: status_reply,
                       read_log="sandbox ipc failure log\n"):
            self.hunt._submit_wave([self.hunt.lanes["tests-steady"]], kind="lanes")
            self.hunt.reap()
            self.assertEqual(self.hunt.state["running"]["tests-steady"]["scheduler_state"], "running")
            self.assertFalse(self.hunt.state["running"]["tests-steady"]["live_output"])
            # Now transition to failed with IPC log_tail and exit 78 (host condition, not a test failure).
            status_reply = {
                "id": 9001, "state": "failed",
                "jobs": [{"id": "tests-steady", "state": "failed", "runner": "buildhost",
                          "log": "/remote/hidden/run.log", "exit": 78,
                          "log_tail": "SeedDesk host unusable: /dev/kvm unavailable\n"}],
            }
            self.hunt.reap()
        self.assertEqual(self.hunt.state["counters"]["host"], 1)
        self.assertEqual(self.hunt.state["counters"]["failed"], 0)
        self.assertEqual(self.lane("tests-steady")["status"], "idle")
        host_report = self.reports()[-1]
        self.assertEqual(host_report["runner"], "buildhost")
        self.assertIn("Runner:    buildhost", self.report_text(host_report["number"]))

        fetched = self.base / "fetched-vm-artifacts" / "desktop-001"
        write_file(
            fetched / "failure-summary.txt",
            "VM failure summary\nMode: desktop\nLast causal boundary: +1200ms case/failed at case.desktop.sshfs.\n"
            "What the run reported:\n  RuntimeError: fetched remote summary\n",
        )
        ev = self.hunt.vm_evidence(fetched.parent)
        self.assertEqual(ev["vm_artifacts"], [str(fetched)])
        self.assertEqual(ev["vm_reported"], "RuntimeError: fetched remote summary")
        self.assertEqual(failing_check_names("vm", "", ev["vm_summary"]), ["desktop/sshfs"])

    def test_a_failed_runs_kept_vm_artifacts_are_fetched_within_the_bound(self):
        self.mark_built()
        sent = []

        def send(payload, **_kwargs):
            sent.append(dict(payload))
            return {"done": True, "path": payload.get("dest"), "omitted_files": 1, "omitted_bytes": 7,
                    "omitted": [{"path": "guest.qcow2", "size": 7}]}

        with patch_sds(
            submit={"id": 9002, "state": "active"},
            status={"id": 9002, "state": "failed",
                    "jobs": [{"id": "tests-steady", "state": "failed", "runner": "buildhost", "exit": 1,
                              "vm_artifacts": "/kept/a", "log_tail": "failed\n"}]},
            read_log="failed\n", send_request=send,
        ):
            self.hunt._submit_wave([self.hunt.lanes["tests-steady"]], kind="lanes")
            run = self.hunt.state["running"]["tests-steady"]["run"]
            self.hunt.reap()
        fetches = [payload for payload in sent if payload["command"] == "fetch-artifacts"]
        self.assertEqual(len(fetches), 1)
        self.assertEqual(fetches[0]["dest"],
                         os.fspath((self.hunt.directory / "runs" / f"{run:06d}" / "job" / "vm-artifacts").resolve()))
        self.assertEqual(fetches[0]["max_bytes"], flake_hunt.sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertTrue(any("Left 1 larger file(s) of them, 7 bytes, on buildhost: guest.qcow2" in line
                            for line in self.logged), self.logged)

    def test_a_refused_fetch_of_a_runs_kept_vm_artifacts_is_said(self):
        self.mark_built()

        def refuse(payload, **_kwargs):
            if payload.get("command") == "fetch-artifacts":
                raise flake_hunt.sds.SchedulerError("refused for the test")
            return {"done": True}

        with patch_sds(
            submit={"id": 9003, "state": "active"},
            status={"id": 9003, "state": "failed",
                    "jobs": [{"id": "tests-steady", "state": "failed", "runner": "buildhost", "exit": 1,
                              "vm_artifacts": "/kept/a", "log_tail": "failed\n"}]},
            read_log="failed\n", send_request=refuse,
        ):
            self.hunt._submit_wave([self.hunt.lanes["tests-steady"]], kind="lanes")
            run = self.hunt.state["running"]["tests-steady"]["run"]
            self.hunt.reap()
        expected = f"run #{run} tests-steady's VM artifacts could not be fetched: refused for the test"
        self.assertTrue(any(expected in line for line in self.logged), self.logged)

    def test_build_dag_wave_batches_dependent_builds_and_releases_blocked_downstream_without_duplicate_report(self):
        head = "c" * 40
        lanes = [
            Lane("build-base", "build", "Base build", ("true",)),
            Lane("build-runtime", "build", "Runtime build", ("true",), builds=("build-base",)),
            Lane("tests-vm", "tests", "VM test", ("true",), builds=("build-runtime",)),
        ] + [Lane(f"tests-unit-{i:02d}", "tests", f"Unit {i}", ("true",)) for i in range(20)]
        hunt = make_hunt(
            self.home / "hunts" / "dag-wave", root=self.root, home=self.home,
            options={"wave_size": 8, "max_waves": 4, "cap_hours": {}},
            lanes=lanes, head=head, repositories="", rng=random.Random(3), clock=lambda: 2000.0,
        )
        self.assertEqual(hunt.startable_builds(), ["build-base"])
        self.assertEqual(hunt.startable_build_wave(), ["build-base", "build-runtime"])

        submitted: list[list[str]] = []
        next_id = itertools.count(100)

        def fake_submit(_root, *, jobs=None, **_kwargs):
            submitted.append(list(jobs or []))
            return {"id": next(next_id), "state": "active"}

        def status_side_effect(req_id, **_kwargs):
            if req_id == 100:
                return {"id": 100, "state": "failed", "jobs": [
                    {"id": "build-base", "state": "failed", "exit": 1, "log_tail": "compile error\n"},
                    {"id": "build-runtime", "state": "blocked"},
                ]}
            # Wave 2 still has 3 waiting (> low_water=2 for wave_size=8): do NOT pipeline wave 3 yet.
            return {"id": 101, "state": "active", "jobs": [
                {"id": jid, "state": "waiting" if idx < 3 else "running", "runner": "local"}
                for idx, jid in enumerate(submitted[1])
            ]}

        with patch_sds(submit=fake_submit, status=status_side_effect, read_log="build-base failed\n"):
            hunt.launch()
            # Wave 1: all DAG builds together (not capped at wave_size); Wave 2: first 8 runnable lanes.
            self.assertEqual(len(submitted), 2)
            self.assertEqual(submitted[0], ["build-base", "build-runtime"])
            self.assertEqual(len(submitted[1]), 8)
            hunt.reap()
            self.assertEqual(hunt.state["builds"]["build-base"]["status"], "failed")
            self.assertEqual(hunt.state["builds"]["build-runtime"]["status"], "stale")
            self.assertEqual(hunt.state["builds"]["build-runtime"]["failures"], 0)
            self.assertEqual(len(hunt.state["reports"]), 1)
            # While wave 2 has 3 waiting (> low_water=2), launch() must NOT submit wave 3 yet.
            hunt.launch()
            self.assertEqual(len(submitted), 2)
            hunt.waves[101]["waiting_count"] = 2
            hunt.launch()
            self.assertEqual(len(submitted), 3)
            self.assertEqual(len(submitted[2]), 8)

    def test_running_health_honours_ipc_build_progress_kinds_for_compile_checks(self):
        now = 2_000_000.0
        base = {"run": 1, "family": "check", "started_at": now - 400.0, "scheduler_state": "running",
                "live_output": True, "progress_kinds": ["build"]}
        measured = {"clippy-seeddesk-mutator": {"seconds": 120.0}}
        # An actively compiling Cargo clippy job reporting progress_kinds=["build"] from SDScheduler
        # must NOT be flagged stuck by the 2x-usual duration rule (only silence flags build spans).
        health = flake_hunt.running_health(
            self.hunt.directory,
            {"clippy-seeddesk-mutator": base | {"last_output_at": now - 5.0, "progress_unfinished": ["cargo clippy"]}},
            measured, now,
        )
        self.assertEqual(health["clippy-seeddesk-mutator"]["stuck"], [])
        self.assertEqual(health["clippy-seeddesk-mutator"]["unfinished"], ["cargo clippy"])
        # Silence still flags even an active build span once it stops producing output for 5+ minutes.
        silent_health = flake_hunt.running_health(
            self.hunt.directory,
            {"clippy-seeddesk-mutator": base | {"last_output_at": now - 350.0}},
            measured, now,
        )
        self.assertEqual(silent_health["clippy-seeddesk-mutator"]["rules"], ["silence"])


class ExploreOnlyTests(unittest.TestCase):
    def setUp(self):
        self.home = temp_dir(self)
        (self.home / flake_hunt.CLAIMS_DIRECTORY).mkdir()
        self.head = "a" * 40
        self.lanes = [Lane("tests-failed", "tests", "Fails", ("true",)),
                      Lane("tests-steady", "tests", "Passes", ("true",)),
                      Lane("build-fixture", "build", "Builds", ("true",))]
        self.hunt = make_hunt(self.home / "hunts" / "explore", root=self.home, home=self.home,
                              options={"mode": "explore_only"}, lanes=self.lanes, head=self.head,
                              repositories="", ancestor=lambda older, newer: True)

    def complete(self, identity, number, exit_code):
        running = {"run": number, "head": self.head, "repositories": "", "started_at": 990.0}
        finish_hunt_run(self.hunt, identity, running, exit_code, mkdir=True)

    def reset_job(self, identity: str) -> None:
        write_json(self.hunt.directory / flake_hunt.REQUESTS_DIRECTORY / "reset.json",
                   {"action": "reset", "job": identity})
        self.hunt.apply_requests()

    def test_a_failed_job_stays_parked_while_other_jobs_can_repeat_and_claims_do_not_release_it(self):
        self.complete("tests-failed", 1, 1)
        self.complete("tests-steady", 2, 0)
        self.complete("tests-steady", 3, 0)
        lane = self.hunt.state["lanes"]["tests-failed"]
        self.assertEqual(lane["status"], "parked")
        self.assertEqual(self.hunt.state["lanes"]["tests-steady"]["streak"], 2)
        self.assertEqual(choose_lanes(self.hunt.state["lanes"], {}, 2, random.Random(1)), ["tests-steady"])
        for state in ("released", "landed"):
            write_json(self.home / flake_hunt.CLAIMS_DIRECTORY / "tests-failed.json", {
                "state": state, "settled_unix_ms": 1_001_000, "landed_oid": self.head})
            self.hunt.release_parked()
            self.assertEqual(lane["status"], "parked")
        self.hunt.adopt_head("b" * 40, "")
        self.assertEqual(lane["status"], "parked")
        report = flake_hunt.read_reports(self.hunt.directory)[1]
        self.assertEqual(report["mode"], "explore_only")
        self.assertIn("no repair chat is started", (self.hunt.directory / "reports/0001.txt").read_text())
        self.reset_job("tests-failed")
        self.assertEqual(lane["status"], "idle")
        self.assertEqual(len(flake_hunt.read_reports(self.hunt.directory)), 1)

    def test_failed_builds_stay_parked_across_commits_until_explicitly_reset(self):
        self.complete("build-fixture", 1, 1)
        self.hunt.adopt_head("b" * 40, "")
        build = self.hunt.state["builds"]["build-fixture"]
        self.assertEqual(build["status"], "failed")
        self.assertEqual(self.hunt.startable_builds(), [])
        self.reset_job("build-fixture")
        self.assertEqual(self.hunt.startable_builds(), ["build-fixture"])

    def test_a_new_hunt_defaults_to_automatic_repair(self):
        later = Hunt(self.home / "hunts" / "later", root=self.home, home=self.home, options={})
        self.assertFalse(later.explore_only)
        self.assertEqual(flake_hunt.parser().parse_args(["start", "--branch", "main"]).mode, "repair")
        self.assertEqual(flake_hunt.parser().parse_args(
            ["start", "--branch", "main", "--mode", "explore_only"]).mode, "explore_only")


class ReportCommandTests(unittest.TestCase):
    def setUp(self):
        self.home = temp_dir(self)
        self.directory = self.home / "hunts" / "h"
        write_json(self.directory / flake_hunt.STATE_FILE, hunt_state(
            head="fedcba9876543", started_at=time.time(),
            lanes={"tests-lib": lane_state(4, runs=30, failures=2)}, reports=[33],
        ))
        record = {
            "number": 33, "kind": "failure", "queued_at": 1_000_000.0,
            "lane": Lane("tests-lib", "tests", "Runs the library's tests", ("/bin/true",)).record(),
            "commit": "abcdef1234567", "run": 4481, "started": 1_000_000.0, "duration": 2.0,
            "reason": "exit status 101", "streak_before": 12, "lane_failures": 2, "lane_runs": 14,
            "log": "/hunt/runs/004481/job/output.log", "check_names": ["x::tests::it_holds"],
            "log_tail": "thread 'x::tests::it_holds' (7) panicked at src/x.rs:4:5:\nthe lock was still held\n",
        }
        write_json(self.directory / "reports" / "0033.json", record)
        write_file(self.directory / "reports" / "0033.txt", "Flake hunt report #0033: the whole text\n")
        (self.home / "current").symlink_to(self.directory)

    def run_cli(self, command: str, *arguments: str) -> tuple[int, str, str]:
        with capture_streams() as (stdout, stderr):
            status = flake_hunt.main_with([command, "--home", os.fspath(self.home), *arguments])
        return status, stdout.getvalue(), stderr.getvalue()

    def report(self, *arguments: str) -> tuple[int, str]:
        status, stdout, _stderr = self.run_cli("report", *arguments)
        return status, stdout

    def test_a_report_is_summarised_by_any_spelling_of_its_number(self):
        for spelling in ("33", "0033", "#0033", "#33"):
            status, text = self.report(spelling)
            self.assertEqual(status, 0)
            self.assertIn("Report #0033 · tests-lib (tests job) failed · not yet handed to a repair chat", text)
        self.assertIn("at commit abcdef123 (HEAD is now fedcba987)", text)
        self.assertIn("streak 12 before this run, which was failure 2 of 14 runs", text)
        self.assertIn("Now:      streak 4, failed 2 of 30 runs, idle", text)
        self.assertIn("Failed:   x::tests::it_holds", text)
        self.assertIn("  the lock was still held", text)
        self.assertNotIn("the whole text", text)
        write_json(self.home / flake_hunt.CLAIMS_DIRECTORY / "tests-lib.json",
                   {"job": "tests-lib", "handled": ["h#0033"]})
        self.assertIn("failed · handed to a repair chat", self.report("33")[1])

    def test_full_prints_the_whole_report(self):
        self.assertEqual(self.report("33", "--full"), (0, "Flake hunt report #0033: the whole text\n"))

    def test_saved_explore_reports_remain_readable_after_restart_and_a_later_hunt(self):
        write_json(self.directory / flake_hunt.STATE_FILE, flake_hunt.load_state(self.directory)
                   | {"phase": "stopped", "session": "earlier-session", "options": {"mode": "explore_only"}})
        write_json(self.directory / "reports/0033.json",
                   flake_hunt.read_reports(self.directory)[33] | {"mode": "explore_only"})
        log = write_file(self.directory / "runs/004481/job/output.log", "the retained failure log\n")
        later = self.home / "hunts" / "later"
        write_json(later / flake_hunt.STATE_FILE, {
            "hunt_id": "later", "options": {"mode": "repair"}, "phase": "hunting", "reports": []})
        (self.home / "current").unlink()
        (self.home / "current").symlink_to(later)
        self.assertIn("no reports yet", self.report()[1])
        status, text = self.report("33", "--hunt", "h")
        self.assertEqual(status, 0)
        self.assertIn("saved for later; Explore only", text)
        self.assertEqual(self.report("33", "--hunt", "h", "--full"),
                         (0, "Flake hunt report #0033: the whole text\n"))
        self.assertEqual(log.read_text(), "the retained failure log\n")
        status, hunts_out, _ = self.run_cli("hunts")
        self.assertEqual(status, 0)
        self.assertIn("h · Explore only · stopped · 1 reports", hunts_out)
        self.assertIn("later · Automatic repair", hunts_out)

    def test_retained_hunt_selection_refuses_paths_and_symlinks(self):
        (self.home / "hunts/link").symlink_to(self.directory)
        for identity in ("../h", "/tmp/h", "link", "absent"):
            with self.assertRaises(flake_hunt.HuntError):
                flake_hunt.selected_hunt(self.home, identity)

    def test_without_a_number_every_report_gets_one_line_and_the_quoting_hint(self):
        status, text = self.report()
        self.assertEqual(status, 0)
        self.assertIn("#0033", text)
        self.assertIn("x::tests::it_holds", text)
        self.assertIn("an unquoted # starts a shell comment", text)

    def test_an_unknown_or_malformed_number_says_which_reports_exist(self):
        status_missing, _, err_missing = self.run_cli("report", "34")
        status_bad, _, err_bad = self.run_cli("report", "thirty")
        self.assertEqual(status_missing, 1)
        self.assertEqual(status_bad, 1)
        self.assertIn("no report #0034; it has #0033", err_missing)
        self.assertIn("write it as 33, 0033 or '#0033'", err_bad)


class CommandLineTests(unittest.TestCase):

    def setUp(self):
        self.base = temp_dir(self)
        self.root = checkout(self.base, [job("check-fixture", "true", "check")], {"a.txt": ["check-fixture"]})

    def test_start_refuses_the_canonical_checkout(self):
        with patch_attrs(flake_hunt, ROOT=self.root), capture_streams() as (_said, complained):
            status = flake_hunt.command_start(mock.Mock(home=os.fspath(self.base / "home"), branch="main",
                                                        session="", select=None))
        self.assertEqual(status, 1)
        self.assertIn("never in the canonical checkout", complained.getvalue())
        self.assertFalse((self.base / "home").exists(), "a refused start leaves nothing behind")

    def test_a_hunt_typed_in_a_terminal_starts_in_a_hunt_worktree(self):
        worktree = add_worktree(self.root, self.base / "hunt-worktree", detach=True, start_point="main")
        home = self.base / "home"
        actual, supervisors = subprocess.Popen, []

        def started(command, *arguments, **options):
            if "supervise" in command:
                supervisors.append(command)
                return mock.Mock()
            return actual(command, *arguments, **options)

        with patch_attrs(flake_hunt, ROOT=worktree), \
                patch_attrs(flake_hunt.subprocess, Popen=started), \
                capture_streams() as (said, complained):
            status = flake_hunt.command_start(mock.Mock(home=os.fspath(home), branch="main", session="", select=None,
                                                        mode="explore_only"))
        self.assertEqual((status, complained.getvalue()), (0, ""))
        self.assertTrue(supervisors)
        self.assertIn("Flake hunt started", said.getvalue())

    def test_the_hunt_worktree_follows_the_canonical_branch(self):
        worktree = add_worktree(self.root, self.base / "hunt-worktree", detach=True, start_point="main")
        self.assertTrue(flake_hunt.is_hunt_worktree(worktree))
        self.assertFalse(flake_hunt.is_hunt_worktree(self.root))
        write_file(self.root / "a.txt", "moved on\n")
        head = commit_all(self.root, "move canonical")
        self.assertEqual(flake_hunt.follow_canonical(worktree, "main"), head)
        self.assertEqual((worktree / "a.txt").read_text(), "moved on\n")
        self.assertEqual(flake_hunt.hunt_home(worktree),
                         (self.root / ".git").resolve() / flake_hunt.HOME_RELATIVE)

    def test_widened_budgets_names_a_deadline_the_range_made_larger(self):
        widen_path = write_file(
            self.root / "test_widen.py",
            "import unittest\n\nclass T(unittest.TestCase):\n    def test_wait(self):\n"
            "        deadline = 10.0\n        self.assertTrue(deadline)\n",
        )
        base = commit_all(self.root, "a test")
        write_file(widen_path, widen_path.read_text().replace("10.0", "90.0"))
        commit_all(self.root, "widen")
        with capture_streams() as (output, _):
            status = flake_hunt.command_widened_budgets(mock.Mock(root=os.fspath(self.root), base=base, head="HEAD"))
        self.assertEqual(status, 0)
        lines = json.loads(output.getvalue())
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("test_widen.py", lines[0])
        self.assertIn("widened from 10", lines[0])
        with capture_streams() as (output, _):
            flake_hunt.command_widened_budgets(mock.Mock(root=os.fspath(self.root), base=base, head=base))
        self.assertEqual(json.loads(output.getvalue()), [])


class FlakeHuntRegressionTests(unittest.TestCase):
    def test_sds_cgroup_oom_unknown_request_blocked_lane_and_stop_retry(self) -> None:
        # 1. SDScheduler job unit memory-ceiling OOM is NOT a host-wide OOM.
        sds_oom = (
            "oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,"
            "oom_memcg=/user.slice/user-1000.slice/user@1000.service/sdsjobs12345.slice/"
            "sds-run-1-2-3-4-1.service,task_memcg=/user.slice/user-1000.slice/user@1000.service/"
            "sdsjobs12345.slice/sds-run-1-2-3-4-1.service,task=rustc,pid=99,uid=1000\n"
        )
        self.assertFalse(flake_hunt.host_oom(sds_oom))

        base = temp_dir(self)
        head = "a" * 40
        lanes = [
            Lane("build-lib", "build", "Builds", ("true",)),
            Lane("tests-a", "tests", "Tests A", ("true",), builds=("build-lib",)),
        ]
        hunt = make_hunt(base / "hunts" / "sds-cgroup", root=base, home=base, options={"cap_hours": {}},
                         lanes=lanes, head=head, repositories="", clock=lambda: 5000.0)
        hunt.state["builds"]["build-lib"].update(status="built", built_for=head)

        def submit_lane(req_id: int) -> None:
            with patch_sds(submit={"id": req_id, "state": "active"}):
                hunt._submit_wave([lanes[1]], kind="lanes")

        # 2. Unknown request error in reap() releases lanes back to idle instead of wedging forever.
        submit_lane(501)
        with patch_sds(status=flake_hunt.sds.SchedulerUnavailable("restarting")):
            hunt.reap()
        self.assertIn(501, hunt.waves, "transient unavailability keeps wave")
        with patch_sds(status=flake_hunt.sds.SchedulerError("There is no request 501")):
            hunt.reap()
        self.assertNotIn(501, hunt.waves)
        self.assertEqual(hunt.state["lanes"]["tests-a"]["status"], "idle")
        self.assertNotIn("tests-a", hunt.state["running"])

        submit_lane(502)
        with patch_sds(
            status={"id": 502, "state": "failed",
                    "jobs": [{"id": "build-lib", "state": "failed", "exit": 1}, {"id": "tests-a", "state": "blocked"}]},
            read_log="build-lib failed\n",
        ):
            hunt.reap()
        self.assertEqual(hunt.state["lanes"]["tests-a"]["status"], "idle")
        self.assertEqual(hunt.state["lanes"]["tests-a"]["failures"], 0)
        self.assertEqual(hunt.state["reports"], [])

        # 4. Transient stop_jobs error during adopt_head() leaves stop_requested=False so next tick retries.
        submit_lane(503)
        with patch_sds(stop_jobs=flake_hunt.sds.SchedulerUnavailable("busy")):
            hunt.adopt_head("b" * 40, "")
        self.assertFalse(hunt.waves[503]["stop_requested"])
        retry_stop = mock.Mock(return_value={"stopped": []})
        with patch_sds(
            stop_jobs=retry_stop,
            status={"id": 503, "state": "active",
                    "jobs": [{"id": "tests-a", "state": "waiting", "runner": "local"}]},
        ):
            hunt.reap()
        retry_stop.assert_called_once()
        self.assertTrue(hunt.waves[503]["stop_requested"])

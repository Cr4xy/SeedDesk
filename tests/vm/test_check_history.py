"""Observation (scripts/check_observation.py -> checks.json), Rust history append
(crates/seeddesk-workflow/src/check_history.rs), and reader (scripts/check_history.py) contract:
holds observation/reading to raw facts and keeps gate/route decisions independent of history.
"""
import datetime
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
from repo_test_support import (  # noqa: E402
    capture_streams, clean_environ, git, init_git_repo,
    read_json, read_jsonl, temp_dir, write_file, write_files, write_json, write_jsonl,
)
import check_history  # noqa: E402
import check_observation  # noqa: E402
import job_trace as progress  # noqa: E402
import gate_test_progress  # noqa: E402
from gate_plan import Reason  # noqa: E402

import check_identity  # noqa: E402
from vm_acceptance.scenario_graph import vm_case_identity  # noqa: E402


# Prefix of enclosing gate env vars (trace, failure record, legacy launcher vars) that every fixture
# must drop so test runs do not write into the real enclosing gate.
GATE_STATE = "SEEDDESK_GATE_"


class Trace:

    def __init__(self):
        self.collector = check_observation.Collector()
        self.at = 0.0
        self.event("start", key="gate", name="gate", kind="setup")

    def event(self, action, **fields):
        self.at += 1.0
        self.collector.observe(dict(event=action, at=self.at, **fields))

    def node(self, parent, name, **fields):
        key = progress.key(parent, name)
        self.event("start", key=key, parent=parent, name=name, kind=fields.pop("kind", "tests"), **fields)
        return key

    def end(self, *keys, success=True, outcome=None):
        extra = {} if outcome is None else {"outcome": outcome}
        for key in keys:
            self.event("finish", key=key, success=success, **extra)

    def leaf(self, parent, name, *, success=True, outcome=None, **fields):
        self.end(self.node(parent, name, **fields), success=success, outcome=outcome)

    def document(self, **overrides):
        arguments = dict(attempt="attempt", scope="full", exit_status=0, signal=None, truncated=False,
                         host={"oom_kills": 0, "free_bytes": 1}, durations=True)
        arguments.update(overrides)
        return self.collector.document(**arguments)


def rust_suite(trace, parent, package="seeddesk"):
    cargo = trace.node(parent, "Cargo test 0123456789abcdef")
    return cargo, trace.node(cargo, f"Rust tests {package.replace('-', '_')}")


def run_cli(case: unittest.TestCase, args: list[str], *, as_json: bool = False):
    with capture_streams() as (stdout, _):
        case.assertEqual(check_history.main(args), 0)
    text = stdout.getvalue()
    return json.loads(text) if as_json else text


def run_record(run: str, ended_unix_ms: int, source: str = "chat", **fields) -> dict:
    return {"schema": 1, "record": "run", "run": run, "source": source,
            "ended_unix_ms": ended_unix_ms, **fields}


def job_record(run: str, job: str, outcome: str = "passed", seconds: float | None = None,
               kind: str = "build", reasons=(), dropped: int = 0, **fields) -> dict:
    return {"schema": 1, "record": "job", "run": run, "job": job, "kind": kind, "outcome": outcome,
            "seconds": seconds, "reasons": list(reasons), "reasons_dropped": dropped, **fields}


def epoch_ms(*parts: int) -> int:
    return int(datetime.datetime(*parts).timestamp() * 1000)


def write_sdscheduler_history(directory: Path, measurements: dict[str, dict]) -> Path:
    history = directory / "sdscheduler" / "history" / "local"
    for job_id, row in measurements.items():
        cpus = row.get("mean_average_cpus", row.get("average_cpus"))
        seconds = row.get("seconds", row.get("max_seconds", 10.0))
        if cpus is None and "cpu_seconds" in row and seconds:
            cpus = row["cpu_seconds"] / seconds
        cpu_str = "" if cpus is None else f"{cpus}"
        write_file(history / f"{job_id}.csv",
                   f"1700000000,{cpu_str},{row.get('peak', 0)},0,{row.get('written_bytes', 0)},{seconds},0\n")
    return directory / "gate-slots.lock"


class ObservationTests(unittest.TestCase):
    def test_compiler_and_host_needs_reasons_survive_the_producer_to_observer_boundary(self):
        reasons = [Reason("compiler", change="1.90.0 to 1.91.0").document(),
                   Reason("host-needs", change="+git, -pkg-config").document()]
        trace = Trace()
        trace.event("job_planned", job="build-fixture", kind="build",
                    reasons=reasons, reasons_dropped=0)
        [job] = trace.document()["jobs"]["ran"]
        self.assertEqual(job["reasons"], reasons)
        self.assertEqual(job["reasons_dropped"], 0)

    def test_a_passing_attempt_records_what_ran_and_nothing_that_did_not(self):
        trace = Trace()
        lane = trace.node("gate", "complete non-VM work", kind="build")
        python = trace.node(lane, "Python tests")
        for name in ("test_x.Tests.test_a", "test_x.Tests.test_b"):
            trace.leaf(python, name, check=f"harness:{name}", outcome="passed")
        trace.leaf(python, "test_x.Tests.test_c", check="harness:test_x.Tests.test_c", outcome="skipped")
        trace.end(python)
        cargo, suite = rust_suite(trace, lane)
        trace.leaf(suite, "tests::t", check="root:seeddesk::tests::t", outcome="passed")
        trace.end(suite, cargo, lane)
        vm = trace.node("gate", "VM scenarios", kind="vm")
        trace.leaf(vm, "full: idle-lock", check="vm:full/idle-lock", kind="vm", outcome="passed")
        trace.end(vm, "gate")
        document = trace.document()
        self.assertEqual(document["executed"], ["harness:test_x.Tests.test_a", "harness:test_x.Tests.test_b",
                                                "root:seeddesk::tests::t", "vm:full/idle-lock"])
        self.assertEqual(document["skipped"], 1)
        self.assertEqual(document["failures"], [])
        self.assertEqual(document["failed_steps"], [])
        self.assertTrue(document["complete"])
        self.assertEqual(document["durations"]["vm:full/idle-lock"], [1.0, 1])
        self.assertIsNone(document["qualification"])
        self.assertNotIn("durations", trace.document(durations=False))

    def test_a_failing_attempt_keeps_each_failure_in_its_lane_and_the_step_it_stopped_in(self):
        trace = Trace()
        lane = trace.node("gate", "complete non-VM work", kind="build")
        cargo, suite = rust_suite(trace, lane, "seeddesk-mutator")
        trace.leaf(suite, "tests::f", check="root:seeddesk-mutator::tests::f", success=False, outcome="failed")
        trace.end(suite, cargo, success=False)
        clippy = trace.node(lane, "root Clippy", kind="build")
        trace.leaf(clippy, "Cargo clippy 0123456789abcdef", kind="build", success=False)
        trace.end(clippy, lane, "gate", success=False)
        document = trace.document(exit_status=1)
        [failure] = document["failures"]
        self.assertEqual(failure["check"], "root:seeddesk-mutator::tests::f")
        self.assertEqual(failure["outcome"], "failed")
        # Digests move with their arguments; the lane keeps the operation.
        self.assertEqual(failure["lane"], "complete non-VM work > Cargo test > Rust tests seeddesk_mutator")
        self.assertFalse(failure["qualification"])
        self.assertIsNone(failure["changed_in_range"])
        # The suite failed because its test did; only Clippy failed alone.
        self.assertEqual(document["failed_steps"], ["complete non-VM work > root Clippy > Cargo clippy"])
        self.assertEqual(document["exit_status"], 1)

    def test_a_test_in_flight_when_its_process_stopped_is_interrupted_not_failed(self):
        trace = Trace()
        cargo, suite = rust_suite(trace, "gate")
        trace.leaf(suite, "tests::closed", check="root:seeddesk::tests::closed", success=False, outcome="interrupted")
        trace.node(suite, "tests::never_ended", check="root:seeddesk::tests::never_ended")
        vm = trace.node("gate", "VM scenarios", kind="vm")
        trace.node(vm, "desktop: sshfs", check="vm:desktop/sshfs", kind="vm")
        document = trace.document(exit_status=130, signal=15)
        outcomes = {failure["check"]: failure["outcome"] for failure in document["failures"]}
        self.assertEqual(outcomes, {"root:seeddesk::tests::closed": "interrupted",
                                    "root:seeddesk::tests::never_ended": "interrupted",
                                    "vm:desktop/sshfs": "interrupted"})
        self.assertIn("vm:desktop/sshfs", document["executed"])
        self.assertEqual(document["signal"], 15)
        self.assertNotIn("vm:desktop/sshfs", document["durations"])

    def test_the_host_facts_are_measured_and_the_schedulers_own_finding_is_kept(self):
        trace = Trace()
        trace.event("host_unavailable", reason="reported-by-task")
        trace.event("host_unavailable", reason="detected-by-scheduler")
        trace.event("host_unavailable", reason="guessed")
        trace.collector.observe({"event": "start", "at": float("nan"), "key": "x"})
        host = check_observation.host_facts(temp_dir(self), check_observation.oom_kills())
        document = trace.document(host=host, truncated=True)
        self.assertEqual(document["host"]["unavailable"], "reported-by-task")
        self.assertGreater(document["host"]["free_bytes"], 0)
        self.assertFalse(document["complete"])

    def test_a_kill_at_a_jobs_or_tests_own_memory_ceiling_is_no_host_condition(self):
        """The kernel counts every kill host-wide; those the background group
        took while one of its jobs' or tests' own ceilings was reached are
        that job's or test's failure, whichever gate it belongs to."""

        def facts(before, after):
            with mock.patch.object(check_observation, "oom_kills", return_value=after):
                return check_observation.host_facts(temp_dir(self), before)["oom_kills"]

        quiet = {"oom": 2, "oom_kill": 5}
        self.assertEqual(facts((10, quiet), (12, {"oom": 3, "oom_kill": 7})), 0,
                         "two kills at a ceiling of the background group's jobs")
        self.assertEqual(facts((10, quiet), (13, {"oom": 3, "oom_kill": 7})), 1, "and one elsewhere on the host")
        self.assertEqual(facts((10, quiet), (12, {"oom": 2, "oom_kill": 7})), 2,
                         "kills in the group that no ceiling explains: the host ran out")
        self.assertEqual(facts((10, {}), (12, {})), 2, "no background group to read")
        self.assertIsNone(facts(None, (12, quiet)))
        self.assertIsNone(facts((12, quiet), (10, quiet)), "a count that went back says nothing")

        self.assertEqual((check_observation.BACKGROUND_GROUP, check_observation.BACKGROUND_GROUP_ENV),
                         ("seeddesk-background-work.service", "SEEDDESK_TEST_WORKER_CGROUP"))
        root = temp_dir(self)
        with mock.patch.dict(os.environ, {check_observation.BACKGROUND_GROUP_ENV: ""}):
            self.assertEqual(check_observation.background_events(root), {})
            write_file(root / "system.slice" / check_observation.BACKGROUND_GROUP / "memory.events",
                       "low 0\nmax 3\noom 1\noom_kill 2\n")
            self.assertEqual(check_observation.background_events(root),
                             {"low": 0, "max": 3, "oom": 1, "oom_kill": 2})
            with mock.patch.dict(os.environ, {check_observation.BACKGROUND_GROUP_ENV: os.fspath(root / "bound")}):
                self.assertEqual(check_observation.background_events(root), {},
                                 "a sandbox reads the group it was shown, and nothing else")

    def test_only_a_host_finding_tells_the_record_the_host_is_unusable(self):
        import bounded_scheduler

        def findings(status, **arguments):
            temporary = temp_dir(self)
            events = write_file(temporary / "events.jsonl", "")
            environment = clean_environ(drop_prefixes=(GATE_STATE,),
                                        extra={progress.DIRECTORY_ENV: os.fspath(temporary)})
            tasks = (
                bounded_scheduler.ScheduledTask(
                    name="first", command=(sys.executable, "-c", f"raise SystemExit({status})")),
                bounded_scheduler.ScheduledTask(name="later", command=("/bin/true",)),
            )
            with mock.patch.dict(os.environ, environment, clear=True), \
                    self.assertRaises(bounded_scheduler.ScheduledTaskFailed):
                bounded_scheduler.run_tasks(tasks, max_parallel=1, working_directory=temporary,
                                            heading="host findings", output=io.BytesIO(), **arguments)
            return [record.get("reason") for record in read_jsonl(events) if record["event"] == "host_unavailable"]

        self.assertEqual(findings(bounded_scheduler.HOST_UNAVAILABLE_STATUS), ["reported-by-task"])
        # A failure the candidate caused says nothing about the host.
        self.assertEqual(findings(3), [])

    def test_a_job_gate_records_each_job_it_had_to_run_why_and_how_it_ended(self):
        trace = Trace()
        self.assertNotIn("jobs", trace.document(), "a gate from before the job gate says nothing of jobs")
        trace.event("job_plan", proven_earlier=3)
        file = {"kind": "file", "subject": "crates/seeddesk-mutator/src/main.rs", "change": "changed",
                "group": "mutator"}
        trace.event("job_planned", job="tests-mutator", kind="tests", reasons=[file], reasons_dropped=0)
        trace.event("job_planned", job="check-a", kind="check", reasons_dropped=0,
                    reasons=[{"kind": "pulled", "subject": "tests-mutator"},
                             # Paths that leave the repository are not reasons.
                             {"kind": "file", "subject": "/etc/passwd", "change": "changed"},
                             {"kind": "file", "subject": "src/../../outside", "change": "changed"},
                             {"kind": "guessed"}])
        trace.event("job_planned", job="build-runtime", kind="build", reasons=[], reasons_dropped=2)
        trace.event("job_planned", job="Not A Job", kind="check", reasons=[])
        trace.event("job_planned", job="vm-full", kind="nonsense", reasons=[])
        trace.event("job_started", job="tests-mutator")
        trace.event("job_finished", job="tests-mutator", outcome="passed", seconds=12.3456)
        trace.event("job_started", job="check-a")
        # The build is handed over after acceptance: planned again, with the
        # reason it runs now beside the one it had.
        trace.event("job_planned", job="build-runtime", kind="build", reasons=[{"kind": "handed-over"}],
                    reasons_dropped=0)
        trace.event("job_finished", job="build-runtime", outcome="exploded")
        document = trace.document(exit_status=130, signal=15)
        jobs = document["jobs"]
        self.assertEqual(jobs["proven_earlier"], 3)
        self.assertEqual(jobs["dropped"], 0)
        ran = {entry["job"]: entry for entry in jobs["ran"]}
        self.assertEqual(list(ran), ["tests-mutator", "check-a", "build-runtime"],
                         "a job no gate could name is no job of the record")
        self.assertEqual(ran["tests-mutator"], {"job": "tests-mutator", "kind": "tests", "outcome": "passed",
                                                "seconds": 12.346, "reasons": [file], "reasons_dropped": 0,
                                                "memory_peak_bytes": None, "io": None, "vm_runs": [],
                                                "vm_runs_dropped": 0, "restored": None})
        self.assertEqual(ran["check-a"]["reasons"], [{"kind": "pulled", "subject": "tests-mutator"}])
        self.assertEqual(ran["check-a"]["reasons_dropped"], 3, "every refused reason is counted")
        self.assertEqual(ran["check-a"]["outcome"], "interrupted",
                         "a job its gate started and never saw end was stopped under it")
        self.assertEqual(ran["build-runtime"]["reasons"], [{"kind": "handed-over"}])
        self.assertEqual(ran["build-runtime"]["reasons_dropped"], 2)
        self.assertEqual(ran["build-runtime"]["outcome"], "not-run",
                         "an outcome no gate reports leaves the job as it stood")
        self.assertIsNone(ran["build-runtime"]["seconds"])

        with mock.patch.object(check_observation, "MAX_JOBS", 1):
            bounded = Trace()
            for name in ("check-a", "check-b", "check-c"):
                bounded.event("job_planned", job=name, kind="check", reasons=[])
            self.assertEqual(bounded.document()["jobs"],
                             {"proven_earlier": 0, "dropped": 2,
                              "ran": [{"job": "check-a", "kind": "check", "outcome": "not-run", "seconds": None,
                                       "reasons": [], "reasons_dropped": 0, "memory_peak_bytes": None,
                                       "io": None, "vm_runs": [], "vm_runs_dropped": 0, "restored": None}]})

    def test_a_job_records_what_it_cost_besides_time_and_nothing_it_could_not_count(self):
        trace = Trace()
        trace.event("job_planned", job="vm-full-idle-lock", kind="vm", reasons=[], reasons_dropped=0)
        trace.event("job_planned", job="check-a", kind="check", reasons=[], reasons_dropped=0)
        trace.event("job_started", job="vm-full-idle-lock")
        drive = {"drive": "virtio0", "written_bytes": 5_000_000, "write_operations": 900,
                 "flush_operations": 40, "read_bytes": 10, "read_operations": 1}
        trace.event("job_vm_run", job="vm-full-idle-lock",
                    run={"mode": "full", "cases": ["idle-lock"], "incarnation": 1,
                         "drives": [drive, {"drive": "ide2-cd0", "read_bytes": 7, "bogus": 1}]})
        trace.event("job_vm_run", job="vm-full-idle-lock",
                    run={"mode": "full", "cases": ["idle-lock"], "incarnation": 2, "drives": None,
                         "unobserved": "exited"})
        for refused in ({"mode": "full", "cases": ["../x"], "incarnation": 3, "drives": []},
                        {"mode": "full", "cases": [], "incarnation": 3, "drives": [{"drive": "/dev/sda"}]},
                        {"mode": "full", "cases": [], "incarnation": 3, "drives": None},
                        "not a run"):
            trace.event("job_vm_run", job="vm-full-idle-lock", run=refused)
        trace.event("job_measured", job="vm-full-idle-lock", memory_peak_bytes=3 << 30, vm_runs_dropped=1,
                    io={"written_bytes": 7_000_000, "write_operations": 1200, "io_some_ms": 450,
                        "dirty_bytes": 0, "negative": -1, "written_twice": True})
        trace.event("job_finished", job="vm-full-idle-lock", outcome="passed", seconds=300.0)
        trace.event("job_started", job="check-a")
        # A job whose cgroup offered nothing says nothing: absent, not zero.
        trace.event("job_measured", job="check-a", vm_runs_dropped=0)
        trace.event("job_finished", job="check-a", outcome="passed", seconds=1.0)
        ran = {entry["job"]: entry for entry in trace.document()["jobs"]["ran"]}
        vm = ran["vm-full-idle-lock"]
        self.assertEqual(vm["memory_peak_bytes"], 3 << 30)
        self.assertEqual(vm["io"], {"written_bytes": 7_000_000, "write_operations": 1200, "io_some_ms": 450,
                                    "dirty_bytes": 0})
        self.assertEqual(vm["vm_runs"], [
            {"mode": "full", "cases": ["idle-lock"], "incarnation": 1,
             "drives": [drive, {"drive": "ide2-cd0", "read_bytes": 7}]},
            {"mode": "full", "cases": ["idle-lock"], "incarnation": 2, "drives": None, "unobserved": "exited"},
        ])
        self.assertEqual(vm["vm_runs_dropped"], 5, "every refused run and every one the gate dropped is counted")
        self.assertIsNone(ran["check-a"]["io"])
        self.assertIsNone(ran["check-a"]["memory_peak_bytes"])
        self.assertIsNone(vm["restored"], "a gate that did not say whether it restored leaves it unknown")

        # Whether a run took its outputs from another checkout's build is
        # kept as the gate said it, and nothing that is no answer.
        for said, kept in ((True, True), (False, False), ("yes", None), (1, None)):
            restoring = Trace()
            restoring.event("job_planned", job="build-a", kind="build", reasons=[], reasons_dropped=0)
            restoring.event("job_started", job="build-a")
            restoring.event("job_measured", job="build-a", vm_runs_dropped=0, restored=said)
            restoring.event("job_finished", job="build-a", outcome="passed", seconds=1.0)
            [entry] = restoring.document()["jobs"]["ran"]
            self.assertIs(entry["restored"], kept, said)
        trace.event("job_measured", job="vm-full-idle-lock", vm_runs_dropped=0, restored=True)

        # Planned again, a job is measured afresh by the run that follows.
        trace.event("job_planned", job="vm-full-idle-lock", kind="vm", reasons=[{"kind": "handed-over"}],
                    reasons_dropped=0)
        again = {entry["job"]: entry for entry in trace.document()["jobs"]["ran"]}["vm-full-idle-lock"]
        self.assertEqual((again["io"], again["vm_runs"], again["vm_runs_dropped"], again["restored"]),
                         (None, [], 0, None))

        with mock.patch.object(check_observation, "MAX_VM_RUNS", 1):
            bounded = Trace()
            bounded.event("job_planned", job="vm-a", kind="vm", reasons=[])
            for incarnation in (1, 2, 3):
                bounded.event("job_vm_run", job="vm-a", run={"mode": "full", "cases": [], "incarnation": incarnation,
                                                             "drives": []})
            [entry] = bounded.document()["jobs"]["ran"]
            self.assertEqual((len(entry["vm_runs"]), entry["vm_runs_dropped"]), (1, 2))

    def test_a_job_gate_keeps_how_its_estimate_moved_and_nothing_that_is_no_estimate(self):
        self.assertNotIn("estimates", Trace().document(), "a gate that estimated nothing keeps nothing")
        trace = Trace()
        trace.event("estimate", key="gate", remaining=None)
        trace.event("estimate", key="gate", remaining=120.04)
        for refused in (-1.0, float("inf"), True, "soon", check_observation.MAX_ESTIMATE_SECONDS + 1):
            trace.event("estimate", key="gate", remaining=refused)
        trace.event("estimate", key="gate", remaining=4)
        trace.event("finish", key="gate", success=True)
        self.assertEqual(trace.document()["estimates"],
                         {"samples": [[1.0, None], [2.0, 120.0], [8.0, 4.0]], "seconds": 9.0})

    def test_a_long_gate_keeps_its_estimates_spread_evenly_and_bounded(self):
        with mock.patch.object(check_observation, "MAX_ESTIMATES", 4):
            trace = Trace()
            for remaining in range(10, 0, -1):
                trace.event("estimate", key="gate", remaining=float(remaining))
            # Estimates at 2..11 s, the first event at 1 s: the newest one at
            # or before 2, 5, 8 and 11 s is what a person was shown then.
            self.assertEqual(trace.document()["estimates"],
                             {"samples": [[1.0, 10.0], [4.0, 7.0], [7.0, 4.0], [10.0, 1.0]], "seconds": 10.0})
        with mock.patch.object(check_observation, "MAX_ESTIMATES", 2):
            trace = Trace()
            for _ in range(100):
                trace.event("estimate", key="gate", remaining=1.0)
            self.assertLessEqual(len(trace.collector.estimates), 16 * 2 + 1, "a gate of any length stays bounded")
            self.assertEqual(len(trace.document()["estimates"]["samples"]), 2)

    def test_the_lanes_stamp_the_names_the_identity_contract_enumerates(self):
        # The report reads the history against `check_identity`'s inventory
        # at HEAD, so a lane that stamped any other spelling would make its
        # checks look as if they never ran.
        source = Path(__file__).read_text(encoding="utf-8")
        enumerated = {check.identity for check in
                      check_identity.harness_checks("tests/vm/test_check_history.py", source)}
        self.assertIn(gate_test_progress.harness_identity(self.id()), enumerated)
        self.assertEqual(vm_case_identity("full", "idle-lock"),
                         check_identity.check_identity(check_identity.TIER_VM, "full/idle-lock"))

    def test_a_check_span_says_how_its_work_ended(self):
        temporary = temp_dir(self)
        events = write_file(temporary / "events.jsonl", "")
        with mock.patch.dict(os.environ, {progress.DIRECTORY_ENV: os.fspath(temporary), progress.PARENT_ENV: "gate"}):
            with progress.span("mode: passed", check="vm:mode/passed", repetition=3):
                pass
            with self.assertRaises(RuntimeError), progress.span("mode: failed", check="vm:mode/failed"):
                raise RuntimeError("the case failed")
            with self.assertRaises(KeyboardInterrupt), progress.span("mode: stopped", check="vm:mode/stopped"):
                raise KeyboardInterrupt
            with progress.span("lane"):
                pass
        records = read_jsonl(events)
        finishes = [record for record in records if record["event"] == "finish"]
        self.assertEqual([record.get("outcome") for record in finishes], ["passed", "failed", "interrupted", None])
        self.assertEqual([record["success"] for record in finishes], [True, False, False, True])
        starts = [record for record in records if record["event"] == "start"]
        self.assertEqual(starts[0]["repetition"], 3)
        self.assertNotIn("check", starts[3])


class CoordinatedAttemptTests(unittest.TestCase):
    """The real coordinator and the real libtest observer, in real processes."""

    LIBTEST = ("import json\n"
               "for name, event in [('tests::passes','started'),('tests::passes','ok'),\n"
               "                    ('tests::fails','started'),('tests::fails','failed'),\n"
               "                    ('tests::ignored','started'),('tests::ignored','ignored'),\n"
               "                    ('tests::in_flight','started')]:\n"
               "    print(json.dumps(dict(type='test', event=event, name=name)), flush=True)\n"
               "raise SystemExit(-9 & 255)\n")

    def run_rust_attempt(self, attempt, package, manifest_dir, script):
        obs_dir = temp_dir(self) / ".artifacts/gate-progress" / attempt
        trace = write_file(obs_dir / "events.jsonl", b"")
        environment = clean_environ(drop_prefixes=(GATE_STATE,), extra={
            progress.ATTEMPT_ENV: attempt, progress.DIRECTORY_ENV: str(obs_dir),
            progress.PARENT_ENV: progress.ROOT_KEY, "CARGO_PKG_NAME": package,
            "CARGO_MANIFEST_DIR": str(manifest_dir),
        })
        result = subprocess.run(
            [sys.executable, "-B", str(ROOT / "scripts/gate_test_progress.py"), "rust",
             sys.executable, "-c", script],
            env=environment, capture_output=True, text=True, timeout=60)
        collector = check_observation.Collector()
        for event in read_jsonl(trace):
            collector.observe(event)
        document = collector.document(
            attempt=attempt, scope="full", exit_status=result.returncode,
            signal=None, truncated=False, host={"oom_kills": 0, "free_bytes": 1},
            durations=result.returncode == 0)
        check_observation.write(obs_dir, document)
        return result, read_json(obs_dir / "checks.json")

    def test_a_real_attempt_leaves_checks_json_with_identities_and_outcomes(self):
        attempt = "b" * 32
        result, document = self.run_rust_attempt(attempt, "calculator", ROOT / "apps" / "calculator", self.LIBTEST)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(document["attempt"], attempt)
        self.assertEqual(document["executed"], ["app:calculator::tests::fails", "app:calculator::tests::in_flight",
                                                "app:calculator::tests::passes"])
        self.assertEqual(document["skipped"], 1)
        outcomes = {failure["check"]: failure["outcome"] for failure in document["failures"]}
        self.assertEqual(outcomes, {"app:calculator::tests::fails": "failed",
                                    "app:calculator::tests::in_flight": "interrupted"})
        self.assertEqual(document["exit_status"], result.returncode)
        # A failed attempt measures no costs.
        self.assertNotIn("durations", document)

    # A test that runs a copy of its own executable and kills it mid-line: the
    # copy's unfinished "test ... " text arrives ahead of the parent's own
    # libtest record, on the same line, as it did in a real gate.
    GLUED = ("import sys\n"
             "record = lambda event: '{ \"type\": \"test\", \"event\": \"%s\", \"name\": \"tests::glued\" }' % event\n"
             "print(record('started'), flush=True)\n"
             "sys.stdout.write('running 1 test\\ntest tests::glued ... ')\n"
             "print(record('ok'), flush=True)\n")

    def test_a_clean_full_route_attempt_measures_what_its_checks_cost(self):
        result, document = self.run_rust_attempt(
            "c" * 32, "seeddesk-mutator", ROOT / "crates" / "seeddesk-mutator", self.GLUED)
        self.assertEqual(result.returncode, 0, result.stderr)
        identity = "root:seeddesk-mutator::tests::glued"
        self.assertEqual(document["executed"], [identity])
        self.assertEqual(document["failures"], [])
        self.assertIn(identity, document["durations"])
        self.assertIn("running 1 test", result.stdout)

    def test_libtest_is_read_behind_whatever_a_test_wrote_on_its_line(self):
        import rust_test_runtime

        record = '{ "type": "test", "event": "ok", "name": "tests::t" }'
        self.assertEqual(rust_test_runtime.libtest_record(record + "\n"),
                         ("", {"type": "test", "event": "ok", "name": "tests::t"}))
        self.assertEqual(rust_test_runtime.libtest_record("test tests::t ... " + record + "\n"),
                         ("test tests::t ... ", {"type": "test", "event": "ok", "name": "tests::t"}))
        for text in ("plain output\n", 'said { "type": broken\n', 'x { "type": "note" }\n'):
            self.assertEqual(rust_test_runtime.libtest_record(text), (text, None))

    def test_the_python_lane_names_each_method_and_says_how_it_ended(self):
        import checkpoint_unittest
        import uuid
        module = f"test_fixture_{uuid.uuid4().hex}"
        temporary = temp_dir(self)
        tests = temporary / "tests"
        write_file(tests / f"{module}.py",
                   "import unittest\n"
                   "class Fixture(unittest.TestCase):\n"
                   "    def test_passes(self):\n        pass\n"
                   "    @unittest.skip('not here')\n"
                   "    def test_skips(self):\n        pass\n"
                   "    def test_fails(self):\n        self.fail('as intended')\n")
        events = write_file(temporary / "events.jsonl", "")
        environment = clean_environ(drop_prefixes=(GATE_STATE,),
                                    extra={progress.DIRECTORY_ENV: os.fspath(temporary), progress.PARENT_ENV: "python"})
        # The lane that runs this test discovered tests/vm through the
        # shared default loader, which keeps that top-level directory.
        with mock.patch.dict(os.environ, environment, clear=True), \
                mock.patch.object(checkpoint_unittest.test_capabilities, "host_capabilities", return_value={}), \
                mock.patch.object(unittest, "defaultTestLoader", unittest.TestLoader()), \
                mock.patch.object(sys, "argv", ["checkpoint_unittest.py", "--start-directory", str(tests)]), \
                capture_streams():
            try:
                status = checkpoint_unittest.main()
            finally:
                sys.modules.pop(module, None)
        records = read_jsonl(events)
        self.assertEqual(status, 1)
        starts = {record["key"]: record for record in records if record["event"] == "start"}
        ended = {starts[record["key"]]["check"]: record.get("outcome")
                 for record in records if record["event"] == "finish"}
        self.assertEqual(ended, {f"harness:{module}.Fixture.test_passes": "passed",
                                 f"harness:{module}.Fixture.test_skips": "failed",
                                 f"harness:{module}.Fixture.test_fails": "failed"})

def write_history(history: Path, runs: list[tuple[dict, list[str], list[dict]]], costs: dict | None = None):
    """Records in the layout `crates/seeddesk-workflow/src/check_history.rs` writes."""
    import hashlib
    (history / "sets").mkdir(parents=True)
    (history / "chunks").mkdir()
    lines = []
    for run, executed, failures in runs:
        chunks = {}
        for identity in sorted(executed):
            chunks.setdefault(check_history.container(identity), []).append(identity)
        manifest = ""
        for members in chunks.values():
            content = "".join(f"{identity}\n" for identity in members).encode()
            digest = hashlib.sha256(content).hexdigest()
            write_file(history / "chunks" / f"{digest}.txt", content)
            manifest += digest + "\n"
        digest = hashlib.sha256(manifest.encode()).hexdigest()
        write_file(history / "sets" / f"{digest}.txt", manifest)
        lines.append(dict({"schema": 1, "record": "run", "source": "chat", "route": "full",
                           "verdict": "failed" if failures else "passed", "observation": "complete",
                           "executed_set": digest, "host_unusable": False, "host": {"oom_kills": 0}}, **run))
        for sequence, failure in enumerate(failures):
            lines.append(dict({"schema": 1, "record": "failure", "run": run["run"], "commit": run["commit"],
                               "source": run.get("source", "chat"), "sequence": sequence, "outcome": "failed",
                               "qualification": False, "lane": "lane", "changed_in_range": False}, **failure))
    write_jsonl(history / "2026-09.jsonl", lines, trailing="{torn")
    if costs is not None:
        write_json(history / "costs.json", {"schema": 1, "run": "chat:c", "commit": "c",
                                            "ended_unix_ms": 0, "checks": costs})


class AnalysisTests(unittest.TestCase):
    CHECKS = ["root:seeddesk::a", "root:seeddesk::b", "root:seeddesk::c", "vm:full/slow",
              "harness:test_x.T.test_y", "root:seeddesk::never_ran"]

    def analyse(self, runs, costs=None, **arguments):
        history = temp_dir(self) / "check-history"
        write_history(history, runs, costs)
        return check_history.analyse(history, set(self.CHECKS), **arguments)

    def test_each_failure_is_classified_from_the_raw_facts(self):
        ran = ["root:seeddesk::a", "root:seeddesk::b", "root:seeddesk::c", "vm:full/slow",
               "harness:test_x.T.test_y"]
        result = self.analyse([
            ({"run": "chat:1", "commit": "c1", "ended_unix_ms": 1}, ran,
             [{"check": "root:seeddesk::a", "lane": "first"},
              {"check": "harness:test_x.T.test_y", "lane": "second", "changed_in_range": True},
              {"check": "root:seeddesk::b", "lane": "third", "outcome": "interrupted"}]),
            # The same commit again: `a` passes now, so its failure was a flake.
            # The chat's own new harness test did not run again.
            ({"run": "chat:2", "commit": "c1", "ended_unix_ms": 2}, ran[:-1], []),
            ({"run": "manager:3", "commit": "c2", "ended_unix_ms": 3, "source": "merge-manager"}, ran,
             [{"check": "root:seeddesk::c", "lane": "one lane"},
              {"check": "root:seeddesk::a", "lane": "one lane"},
              {"check": "root:seeddesk::b", "lane": "one lane"},
              {"check": "vm:full/slow", "qualification": True}]),
        ])
        checks = result["checks"]
        self.assertEqual(checks["root:seeddesk::a"].failures, {"flake": 1, "cascade": 1})
        self.assertEqual(checks["harness:test_x.T.test_y"].failures, {"writing": 1})
        self.assertEqual(checks["root:seeddesk::b"].failures, {"interrupted": 1, "cascade": 1})
        self.assertEqual(checks["vm:full/slow"].failures, {"qualification": 1})
        self.assertEqual(checks["root:seeddesk::a"].runs, 3)
        self.assertEqual(result["runs"], 3)

    def test_never_failed_means_ran_and_never_failed_ranked_by_cost(self):
        result = self.analyse(
            [({"run": "chat:1", "commit": "c1", "ended_unix_ms": 1},
              ["root:seeddesk::a", "root:seeddesk::b", "vm:full/slow"], [{"check": "root:seeddesk::a"}]),
             ({"run": "chat:2", "commit": "c2", "ended_unix_ms": 2},
              ["root:seeddesk::a", "root:seeddesk::b", "vm:full/slow"], [])],
            costs={"vm:full/slow": [600.0, 1], "root:seeddesk::b": [0.5, 2], "root:seeddesk::a": [900.0, 1]})
        self.assertEqual(result["never_failed"], ["root:seeddesk::b", "vm:full/slow"])
        # Only interrupted is not a failure of the check itself.
        self.assertNotIn("root:seeddesk::never_ran", result["never_failed"])
        text = check_history.report(result, limit=5)
        units = text.split("Slowest units that never failed")[1].split("Slowest single")[0]
        self.assertIn("vm:full/slow", units)
        self.assertNotIn("root:seeddesk\n", units, "a package with a failing test has failed")
        single = text.split("Slowest single checks that never failed:")[1].split("Checks with failures")[0]
        self.assertLess(single.index("vm:full/slow"), single.index("root:seeddesk::b"))
        self.assertIn("never recorded running: 3", text)

    def test_a_build_of_an_asset_repositorys_apps_is_no_gate_run(self):
        result = self.analyse([
            ({"run": "chat:1", "commit": "c1", "ended_unix_ms": 1}, ["root:seeddesk::a"], []),
            ({"run": "app-repository-build:2", "commit": "c1", "ended_unix_ms": 2,
              "source": check_history.BUILD_SOURCE}, ["root:seeddesk::b"], []),
        ])
        self.assertEqual(result["runs"], 1)
        self.assertEqual(dict(result["runs_by"]), {"chat full passed": 1})
        self.assertEqual(result["checks"]["root:seeddesk::b"].runs, 0)

    def test_a_period_starts_where_it_is_asked_to(self):
        result = self.analyse(
            [({"run": "chat:1", "commit": "c1", "ended_unix_ms": 1}, ["root:seeddesk::a"],
              [{"check": "root:seeddesk::a"}]),
             ({"run": "chat:2", "commit": "c2", "ended_unix_ms": 5}, ["root:seeddesk::a"], [])],
            since_ms=5)
        self.assertEqual(result["runs"], 1)
        self.assertEqual(result["never_failed"], ["root:seeddesk::a"])

    def test_the_checks_at_head_are_scanned_and_completed_by_what_ran_there(self):
        temporary = temp_dir(self)
        root = temporary / "checkout"
        write_files(root, {
            "Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n',
            "src/lib.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn scanned() {}\n}\n",
            "apps/tool/Cargo.toml": '[package]\nname = "tool"\nversion = "0.1.0"\nedition = "2021"\n',
            "apps/tool/src/main.rs": "fn main() {}\n#[test]\nfn works() {}\n",
            "tests/vm/test_demo.py": ("import unittest\nclass DemoTests(unittest.TestCase):\n"
                                      "    def test_it(self):\n        pass\n"),
        })
        commit = init_git_repo(root, user_name="Fixture", user_email="fixture@example.invalid",
                               commit_message="fixture")
        scanned = check_history.checks_at_head(root)
        self.assertEqual(scanned, {"root:demo::tests::scanned", "app:tool::works",
                                   "harness:test_demo.DemoTests.test_it"})
        history = temporary / "check-history"
        generated = ["root:demo::tests::generated", "root:gone::tests::x", *scanned]
        write_history(history, [({"run": "chat:1", "commit": commit, "ended_unix_ms": 1}, generated, [])])
        runs = [record for record in check_history.read_records(history) if record["record"] == "run"]
        executed, reference = check_history.executed_at_head(root, history, runs, scanned)
        # A generated test counts in a package HEAD still has; a package
        # HEAD no longer has does not.
        self.assertEqual(executed - scanned, {"root:demo::tests::generated"})
        self.assertEqual(reference, "chat:1")
        unrelated = [dict(runs[0], commit="0" * 40)]
        self.assertEqual(check_history.executed_at_head(root, history, unrelated, scanned), (set(), None))
        # A Full Repository run names its scope instead of a route; a job
        # gate ran only what was pending and is never the reference.
        without_route = {key: value for key, value in runs[0].items() if key != "route"}
        self.assertEqual(check_history.executed_at_head(root, history, [dict(without_route, scope="full")], scanned),
                         (executed, "chat:1"))
        self.assertEqual(check_history.executed_at_head(root, history, [dict(without_route, scope="jobs")], scanned),
                         (set(), None))


def _reads_the_history(path: Path) -> bool:
    """Whether a gate script's code — not its comments or documentation —
    names the history's directory or imports its reader."""

    text = path.read_text(encoding="utf-8", errors="replace")
    if path.suffix != ".py":
        return any("check-history" in line for line in text.splitlines()
                   if not line.lstrip().startswith("#"))
    import ast

    tree = ast.parse(text)
    documentation = {id(node.value) for node in ast.walk(tree)
                     if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import) and any(alias.name == "check_history" for alias in node.names):
            return True
        if isinstance(node, ast.ImportFrom) and node.module == "check_history":
            return True
        if (isinstance(node, ast.Constant) and isinstance(node.value, str)
                and id(node) not in documentation and "check-history" in node.value):
            return True
    return False


class EstimateTests(unittest.TestCase):
    """How far each passing job gate's own estimate of its remaining time put
    its end from where it ended (`check_history.py --estimates`)."""

    def test_each_point_of_a_gates_life_is_judged_by_the_estimate_it_showed_then(self):
        life, errors = check_history.estimate_errors(
            {"samples": [[0.0, None], [10.0, 50.0], [40.0, 40.0], [90.0, 5.0]], "seconds": 100.0})
        self.assertEqual(life, 100.0)
        self.assertEqual(errors, (-40.0, -40.0, -20.0, -20.0, -5.0),
                         "at 10 s it promised an end at 60 s, at 40 s one at 80 s, at 90 s one at 95 s")
        _, unknown = check_history.estimate_errors({"samples": [[0.0, None], [60.0, 10.0]], "seconds": 100.0})
        self.assertEqual(unknown, (None, None, None, -30.0, -30.0), "a moment it showed none is no error")
        late = check_history.estimate_errors({"samples": [[20.0, 100.0]], "seconds": 70.0})
        self.assertEqual(late, (50.0, (50.0,) * 5), "a gate's life starts at its first estimate")
        for nothing in (None, {}, {"samples": [], "seconds": 1.0}, {"samples": [[5.0, 1.0]], "seconds": 5.0},
                        {"samples": [[0.0, "soon"]], "seconds": 5.0}, {"samples": [[0.0, 1.0]], "seconds": True}):
            self.assertIsNone(check_history.estimate_errors(nothing), nothing)

    def records(self):
        estimates = {"samples": [[0.0, 30.0]], "seconds": 60.0}
        return [
            {"record": "run", "run": "chat:passed", "source": "chat", "verdict": "passed",
             "ended_unix_ms": 2_000, "jobs": {"ran": 12}, "estimates": estimates},
            {"record": "run", "run": "merge-manager:early", "source": "merge-manager", "verdict": "passed",
             "ended_unix_ms": 1_000, "jobs": {"ran": 3}, "estimates": {"samples": [[0.0, 90.0]], "seconds": 60.0}},
            # A failed gate stopped at its first failure; its end is no measure.
            {"record": "run", "run": "chat:failed", "verdict": "failed", "ended_unix_ms": 3_000,
             "estimates": estimates},
            {"record": "run", "run": "chat:older", "verdict": "passed", "ended_unix_ms": 4_000, "estimates": None},
            {"record": "job", "run": "chat:passed", "verdict": "passed", "estimates": estimates},
        ]

    def test_the_history_gives_every_passing_gate_that_kept_its_estimates(self):
        forecasts = check_history.forecasts_from_history(self.records())
        self.assertEqual([(forecast.run, forecast.source, forecast.jobs) for forecast in forecasts],
                         [("chat:passed", "chat", 12), ("merge-manager:early", "merge-manager", 3)])
        self.assertEqual(forecasts[0].errors, (-30.0,) * 5)
        self.assertEqual([forecast.run for forecast in check_history.forecasts_from_history(
            self.records(), since_ms=1_500)], ["chat:passed"])
        summary = check_history.estimates_summary(forecasts)
        self.assertEqual(summary[0], {"share": 0.1, "gates": 2, "median_seconds": 0.0,
                                      "median_share_of_life": 0.0, "too_early": 0.5})

    def test_the_command_reports_the_history_as_text_and_as_json(self):
        history = temp_dir(self) / "check-history"
        write_jsonl(history / "2026-10.jsonl",
                    [{"schema": check_history.SCHEMA, **record} for record in self.records()])
        document = run_cli(self, ["--estimates", "--history", str(history), "--json"], as_json=True)
        self.assertEqual([gate["run"] for gate in document["gates"]], ["chat:passed", "merge-manager:early"])
        self.assertEqual(document["gates"][1]["error_seconds"], [30.0] * 5)
        text = run_cli(self, ["--estimates", "--history", str(history)])
        self.assertIn("2 gates (chat 1, merge-manager 1).", text)
        self.assertIn("promised an earlier end", text)
        self.assertLess(text.index("chat:passed"), text.index("merge-manager:early"), "newest first")

    def test_a_retained_trace_is_judged_as_the_history_would_judge_it(self):
        def trace(directory, outcome):
            events = [{"event": "start", "key": "gate", "at": 100.0, "name": "gate", "kind": "setup"},
                      {"event": "job_planned", "at": 101.0, "job": "tests-a", "kind": "tests", "reasons": []},
                      {"event": "estimate", "at": 102.0, "key": "gate", "remaining": 18.0},
                      {"event": "job_started", "at": 103.0, "job": "tests-a"},
                      {"event": "job_finished", "at": 140.0, "job": "tests-a", "outcome": outcome,
                       "seconds": 37.0},
                      {"event": "finish", "at": 142.0, "key": "gate", "success": outcome == "passed"}]
            write_jsonl(directory / "events.jsonl", events)
            return directory

        temporary = temp_dir(self)
        passed = trace(temporary / "passed-attempt", "passed")
        failed = trace(temporary / "failed-attempt", "failed")
        [forecast] = check_history.forecasts_from_traces([passed, failed / "events.jsonl"])
        self.assertEqual((forecast.run, forecast.source, forecast.jobs), ("trace:passed-attempt", "trace", 1))
        self.assertEqual(forecast.life, 40.0)
        self.assertEqual(forecast.errors, (-22.0,) * 5, "it promised an end at 20 s of a gate that took 42 s")


class BuildTests(unittest.TestCase):
    """What `--builds` makes of the records a build of an asset repository's
    apps leaves as it goes (`crates/seeddesk-workflow/src/check_history/builds.rs`)."""

    STARTED = 1_791_114_470_000

    @staticmethod
    def record(run: str, kind: str, repository: str, **fields) -> dict:
        return {"schema": 1, "record": kind, "run": f"app-repository-build:{run}", "attempt": run,
                "source": check_history.BUILD_SOURCE, "repository": repository, "commit": "1" * 40, **fields}

    def test_each_build_says_what_runs_what_waits_what_was_reused_and_how_it_ended(self):
        t = self.STARTED
        records = [
            self.record("ended", "started", "our-apps", repository_commit="3" * 40, started_unix_ms=t,
                        reasons=[{"kind": "first-build"}]),
            self.record("ended", "job", "our-apps", job="check-app-clock", outcome="proven", seconds=None),
            self.record("ended", "job-started", "our-apps", job="build-app-clock", started_unix_ms=t + 1_000),
            self.record("ended", "job", "our-apps", job="build-app-clock", outcome="passed", seconds=240.0),
            self.record("ended", "run", "our-apps", repository_commit="3" * 40, verdict="passed",
                        handover="settled", started_unix_ms=t, ended_unix_ms=t + 300_000),
            self.record("compiling", "started", "our-apps", repository_commit="4" * 40,
                        started_unix_ms=t + 600_000, reasons=[{"kind": "seeddesk-moved", "from": "2" * 40}]),
            self.record("compiling", "job-started", "our-apps", job="build-app-clock",
                        started_unix_ms=t + 660_000),
            self.record("no-result", "started", "lost", repository_commit="7" * 40, started_unix_ms=t + 200,
                        reasons=[{"kind": "first-build"}]),
            self.record("no-result", "run", "lost", repository_commit="7" * 40, verdict="error", handover=None,
                        reason="the build ended with status 2 and no result\nThe apps of lost could not be built.",
                        started_unix_ms=t + 200, ended_unix_ms=t + 17_200),
            self.record("superseded", "started", "other", repository_commit="6" * 40,
                        started_unix_ms=t + 100, reasons=[{"kind": "first-build"}]),
            self.record("waiting", "started", "other", repository_commit="5" * 40, started_unix_ms=t + 700_000,
                        reasons=[{"kind": "repository-moved", "from": "6" * 40}, {"kind": "retry"}]),
            # A gate's run is no build.
            {"schema": 1, "record": "run", "run": "chat:x", "source": "chat", "started_unix_ms": t + 800_000},
        ]
        found = check_history.builds(records)
        self.assertEqual([build.run.split(":")[1] for build in found],
                         ["waiting", "compiling", "no-result", "superseded", "ended"])
        text = check_history.builds_report(found, limit=10, now_ms=t + 900_000)
        sections = text.split("\n\n")[1:]
        waiting, compiling, no_result, superseded, ended = sections
        self.assertIn(": error; it handed nothing over\n"
                      "  why: the build ended with status 2 and no result\n"
                      "    The apps of lost could not be built.", no_result)
        self.assertNotIn("why:", ended)
        self.assertIn("other at 555555555555 against SeedDesk 111111111111", waiting)
        self.assertIn("because the clone moved from 666666666666; its last build of these commits came to "
                      "no verdict", waiting)
        self.assertIn("waiting for the Test Worker Pool: no job of it runs, 0 ended so far", waiting)
        self.assertIn("because SeedDesk moved from 222222222222", compiling)
        self.assertIn("running: build-app-clock for 4 min", compiling)
        self.assertIn("never ended", superseded)
        self.assertIn(": passed; its result was settled", ended)
        self.assertIn("check-app-clock: proven (an earlier gate proved it)", ended)
        self.assertIn("build-app-clock: passed in 240 s", ended)
        self.assertIn("jobs: 1 passed, 1 proven", ended)
        self.assertEqual(check_history.builds_report(found, limit=1, now_ms=t).count("against SeedDesk"), 1)
        self.assertIn("None recorded yet", check_history.builds_report([], limit=5, now_ms=t))


class JobCostTests(unittest.TestCase):
    """What named jobs cost the gates of a window (`check_history.py --job-cost`)."""

    DAY = 86_400_000
    #: `2026-10-06 12:00 local`, so a whole day lies on either side.
    NOON = epoch_ms(2026, 10, 6, 12, 0)
    MEASUREMENTS = {
        "build-x": {"mean_average_cpus": 4.0, "average_cpus": 9.0, "runs": 10, "max_seconds": 300.0},
        "build-x:restore": {"mean_average_cpus": 0.5, "runs": 4, "max_seconds": 5.0},
        # Measured before the pool kept averages over its recent runs.
        "tests-x": {"average_cpus": 2.0, "seconds": 10.0},
    }

    def records(self):
        file = lambda path: {"kind": "file", "subject": path, "change": "changed"}  # noqa: E731
        pulled = {"kind": "pulled", "subject": "tests-x"}
        t = self.NOON
        return [
            run_record("chat:a", t), job_record("chat:a", "build-x", seconds=100.0, reasons=[pulled]),
            job_record("chat:a", "tests-x", seconds=10.0, kind="tests", reasons=[file("crates/a/src/lib.rs")]),
            # A record from before gates said whether a run restored: short
            # enough to have been a restoration.
            run_record("chat:b", t + 1), job_record("chat:b", "build-x", seconds=2.0, reasons=[file("scripts/cargo.sh")]),
            # The record says, and it outweighs the duration either way.
            run_record("merge-manager:c", t + 2, "merge-manager"),
            job_record("merge-manager:c", "build-x", seconds=3.0, restored=False,
                       reasons=[file("crates/a/Cargo.toml"), file("Cargo.lock")]),
            run_record("chat:d", t + 3), job_record("chat:d", "build-x", seconds=50.0, restored=True,
                                                    reasons=[{"kind": "handed-over"}]),
            run_record("chat:e", t + 4), job_record("chat:e", "build-x", outcome="not-run", reasons=[pulled]),
            job_record("chat:e", "tests-y", seconds=1.0, kind="tests", reasons=[file("crates/b/x.rs")]),
            run_record("chat:f", t + 5), job_record("chat:f", "build-x", outcome="interrupted", dropped=2),
            # A gate whose only job another requester proved ran nothing.
            run_record("chat:g", t + 6), job_record("chat:g", "tests-x", outcome="proven", kind="tests"),
            run_record("app-repository-build:h", t + 7, check_history.BUILD_SOURCE),
            job_record("app-repository-build:h", "build-x", seconds=500.0),
            run_record("chat:old", t - 2 * self.DAY), job_record("chat:old", "build-x", seconds=500.0),
            # A job record of no gate the history ended.
            job_record("chat:unended", "build-x", seconds=500.0),
        ]

    def gates(self, records=None):
        return check_history.gates_in(self.records() if records is None else records, since_ms=self.NOON - self.DAY)

    def test_a_window_is_a_date_a_moment_or_a_span_before_now(self):
        now = self.NOON
        self.assertEqual(check_history.moment("2026-10-06", now_ms=now), epoch_ms(2026, 10, 6))
        self.assertEqual(check_history.moment("2026-10-06", now_ms=now, end_of_day=True),
                         epoch_ms(2026, 10, 7), "a date ends with its day")
        self.assertEqual(check_history.moment("2026-10-06 17:43", now_ms=now), epoch_ms(2026, 10, 6, 17, 43))
        self.assertEqual(check_history.moment("2026-10-06T17:43", now_ms=now, end_of_day=True),
                         epoch_ms(2026, 10, 6, 17, 43))
        self.assertEqual(check_history.moment("2d", now_ms=now), now - 2 * self.DAY)
        self.assertEqual(check_history.moment("12h", now_ms=now), now - self.DAY // 2)
        self.assertEqual(check_history.moment("90m", now_ms=now), now - 90 * 60_000)
        for nonsense in ("yesterday", "2 weeks", "2026-13-01", ""):
            with self.assertRaises(ValueError, msg=nonsense):
                check_history.moment(nonsense, now_ms=now)
        self.assertTrue(check_history.in_window(5, 5, 6))
        self.assertFalse(check_history.in_window(6, 5, 6), "the end of a window is not in it")
        self.assertTrue(check_history.in_window(6, None, None))

    def test_the_gates_of_a_window_are_every_source_but_app_builds_unless_named(self):
        records = self.records()
        gates = self.gates(records)
        self.assertEqual([gate.run for gate in gates],
                         ["chat:a", "chat:b", "merge-manager:c", "chat:d", "chat:e", "chat:f", "chat:g"])
        self.assertEqual([gate.run for gate in gates if gate.ran_a_job],
                         ["chat:a", "chat:b", "merge-manager:c", "chat:d", "chat:e", "chat:f"])
        self.assertEqual(list(gates[0].jobs), ["build-x", "tests-x"])
        self.assertEqual([gate.run for gate in check_history.gates_in(records, sources={"merge-manager"})],
                         ["merge-manager:c"])
        self.assertEqual([gate.run for gate in check_history.gates_in(
            records, sources={check_history.BUILD_SOURCE})], ["app-repository-build:h"])
        self.assertEqual([gate.run for gate in check_history.gates_in(records, until_ms=self.NOON + 1)],
                         ["chat:old", "chat:a"])

    def test_each_job_says_how_often_it_ran_what_it_restored_and_what_its_cpu_cost(self):
        gates = self.gates()
        cost = check_history.job_cost(gates, "build-x", self.MEASUREMENTS, with_jobs=["tests-x", "tests-y"])
        self.assertEqual(cost["kind"], "build")
        self.assertEqual(cost["pending_in"], 6)
        self.assertEqual(cost["outcomes"], {"passed": 4, "failed": 0, "interrupted": 1, "host-unavailable": 0, "not-run": 1, "proven": 0, "skipped": 0})
        self.assertEqual((cost["ran_in"], cost["runs"]), (5, 5))
        # a compiled; b inferred a restoration by its duration; c and d as
        # their records said; f, interrupted and older, inferred its own.
        self.assertEqual((cost["own_runs"], cost["restored_runs"]), (3, 2))
        self.assertEqual((cost["inferred_runs"], cost["inferred_restored_runs"]), (3, 1))
        self.assertEqual(cost["seconds"], {"total": 155.0, "mean": 38.75, "own_mean": 51.5, "restored_mean": 26.0,
                                           "untimed_runs": 1})
        self.assertEqual(cost["pricing"]["own"], {"identity": "build-x", "cpus": 4.0, "from": "mean_average_cpus",
                                                  "runs": 10, "longest_seconds": 300.0})
        self.assertEqual(cost["pricing"]["restoration"]["cpus"], 0.5)
        self.assertEqual(cost["cpu_seconds"], 438.0)
        self.assertEqual((cost["own_cpu_seconds"], cost["restored_cpu_seconds"]), (412.0, 26.0))
        self.assertEqual(cost["unpriced_runs"], 0)
        self.assertEqual(cost["with"], {"tests-x": {"also_ran": 1, "ran_without": 0},
                                        "tests-y": {"also_ran": 0, "ran_without": 1}})

        tests = check_history.job_cost(gates, "tests-x", self.MEASUREMENTS)
        self.assertEqual(tests["pricing"]["own"]["from"], "average_cpus",
                         "a record from before averages over recent runs were kept stands in with its last runs'")
        self.assertEqual((tests["outcomes"]["proven"], tests["runs"], tests["cpu_seconds"]), (1, 1, 20.0))
        unmeasured = check_history.job_cost(gates, "tests-y", self.MEASUREMENTS)
        self.assertEqual((unmeasured["runs"], unmeasured["cpu_seconds"], unmeasured["unpriced_runs"]), (1, 0.0, 1))
        self.assertIsNone(unmeasured["pricing"]["own"]["cpus"])
        blind = check_history.job_cost(gates, "build-x", None)
        self.assertEqual((blind["restored_runs"], blind["inferred_runs"], blind["cpu_seconds"]), (1, 0, 0.0),
                         "without the pool's measurements only what the records say is told apart")

    def test_consumer_union_prices_overlap_once_and_keeps_consumers_that_did_not_run(self):
        gates = self.gates([*self.records(),
                            job_record("chat:a", "tests-y", seconds=1, kind="tests"),
                            job_record("merge-manager:c", "tests-x", outcome="not-run", kind="tests"),
                            job_record("chat:b", "tests-x", outcome="proven", kind="tests"),
                            job_record("chat:f", "tests-y", outcome="not-run", kind="tests")])
        cost = check_history.job_cost(gates, "build-x", self.MEASUREMENTS, with_jobs=["tests-x", "tests-y"])
        self.assertEqual(cost["with_any"], {
            "jobs": ["tests-x", "tests-y"],
            "needed": {"runs": 3, "own_runs": 3, "restored_runs": 0, "cpu_seconds": 412.0,
                       "untimed_runs": 1, "unpriced_runs": 0},
            "not_needed": {"runs": 2, "own_runs": 0, "restored_runs": 2, "cpu_seconds": 26.0,
                           "untimed_runs": 0, "unpriced_runs": 0},
        })
        blind = check_history.job_cost(gates, "build-x", None, with_jobs=["tests-x", "tests-y"])
        self.assertEqual(blind["with_any"]["needed"]["unpriced_runs"], 2)
        self.assertEqual(blind["with_any"]["not_needed"]["unpriced_runs"], 2)

    def test_host_unavailable_jobs_keep_their_measured_cost_and_skipped_jobs_do_not_run(self):
        records = self.records()
        for entry in records:
            if entry.get("record") == "job" and entry.get("job") == "build-x":
                entry["outcome"] = "host-unavailable" if entry.get("seconds") is not None else "skipped"
        cost = check_history.job_cost(self.gates(records), "build-x", self.MEASUREMENTS)
        self.assertGreater(cost["outcomes"]["host-unavailable"], 0)
        self.assertEqual(cost["runs"], cost["outcomes"]["host-unavailable"])
        self.assertGreater(cost["seconds"]["total"], 0)
        self.assertGreater(cost["cpu_seconds"], 0)

    def test_consumer_union_prices_each_run_once_and_keeps_unconsumed_cost(self):
        records = [*self.records(), job_record("chat:a", "tests-y", seconds=1.0, kind="tests")]
        cost = check_history.job_cost(self.gates(records), "build-x", self.MEASUREMENTS,
                                      with_jobs=["tests-x", "tests-y"])
        self.assertEqual(cost["ran_with_any"], {
            "jobs": ["tests-x", "tests-y"],
            "with": {"runs": 1, "cpu_seconds": 400.0},
            "without": {"runs": 4, "cpu_seconds": 38.0},
        })
        lines = "\n".join(check_history.job_lines(cost, gates=7, working=6, depth=2,
                                                 limit=10, reasons=False))
        self.assertIn("with: 1 runs, 6.7 CPU-min", lines)
        self.assertIn("without: 4 runs, 0.6 CPU-min", lines)

    def test_why_runs_ran_is_followed_back_through_the_jobs_that_pulled_them_in(self):
        gates = self.gates()
        by_run = {gate.run: gate for gate in gates}
        self.assertEqual(by_run["chat:a"].causes("build-x"), {"crates/a/src/lib.rs"})
        self.assertEqual(by_run["chat:a"].reasons("build-x"), {"pulled in by a tests job"})
        self.assertEqual(by_run["chat:e"].causes("build-x"), {"(pulled in by a job the gate did not record)"})
        self.assertEqual(by_run["chat:f"].causes("build-x"), {check_history.REASONS_NOT_KEPT})
        self.assertEqual(by_run["chat:d"].causes("build-x"), {"(handed over)"})
        self.assertEqual(check_history.path_group("crates/a/src/lib.rs", 2), "crates/a/")
        self.assertEqual(check_history.path_group("crates/a/src/lib.rs", 1), "crates/")
        self.assertEqual(check_history.path_group("Cargo.lock", 2), "Cargo.lock")
        self.assertEqual(check_history.path_group("(handed over)", 2), "(handed over)")

        cost = check_history.job_cost(gates, "build-x", self.MEASUREMENTS, paths=["crates/a"])
        causes = {row["label"]: row for row in cost["causes"]}
        self.assertEqual(causes["crates/a/"], {"label": "crates/a/", "runs": 2, "cpu_seconds": 412.0,
                                               "sole_runs": 1, "sole_cpu_seconds": 400.0})
        self.assertEqual(causes["Cargo.lock"]["sole_runs"], 0, "a run another cause made pending too is not its alone")
        reasons = {row["label"]: row for row in cost["reasons"]}
        self.assertEqual(reasons["a file naming it changed"]["runs"], 2)
        self.assertEqual(reasons["handed over"]["sole_cpu_seconds"], 25.0)
        self.assertEqual(cost["paths"], {"paths": ["crates/a"], "only": {"runs": 1, "cpu_seconds": 400.0},
                                         "some": {"runs": 1, "cpu_seconds": 12.0},
                                         "none": {"runs": 3, "cpu_seconds": 26.0}})
        self.assertFalse(check_history.below("crates/ab/x.rs", ["crates/a"]), "a path is a directory, not a prefix")

        # A pull that comes back to the job that pulled it ends there.
        loop = check_history.Gate("chat:loop", "chat", 0, {
            "a": [job_record("chat:loop", "a", reasons=[{"kind": "pulled", "subject": "b"}])],
            "b": [job_record("chat:loop", "b", reasons=[{"kind": "pulled", "subject": "a"},
                                                        {"kind": "file", "subject": "x/y.rs"}])]})
        self.assertEqual(loop.causes("a"), {"x/y.rs"})

    def test_job_patterns_name_every_job_the_window_had_pending(self):
        gates = self.gates()
        self.assertEqual(check_history.expand_jobs(["tests-*", "build-x", "tests-x"], gates),
                         ["tests-x", "tests-y", "build-x"])
        self.assertEqual(check_history.expand_jobs(["vm-*", "gone"], gates), ["gone"],
                         "a name is kept, to say it was pending nowhere; a pattern matching nothing is not")
        result = check_history.job_costs(gates, ["build-x", "vm-*"], self.MEASUREMENTS, with_patterns=["tests-*"])
        self.assertEqual(result["unmatched"], ["vm-*"])
        self.assertEqual((result["gates"], result["gates_that_ran_a_job"]), (7, 6))
        self.assertEqual(result["sources"], {"chat": 6, "merge-manager": 1})
        self.assertEqual(list(result["jobs"][0]["with"]), ["tests-x", "tests-y"])

    def test_the_restoration_identity_and_the_reason_kinds_are_the_gates_own(self):
        import checked_test_reuse

        self.assertEqual(check_history.RESTORE_SUFFIX, checked_test_reuse.RESTORE_SUFFIX)
        self.assertEqual(set(check_observation.REASON_KINDS) - {"file", "pulled"} - set(check_history.REASON_LABELS),
                         set())

    def test_the_pools_measurements_are_read_without_writing_or_locking_anything(self):
        root = temp_dir(self)
        path = write_sdscheduler_history(root, self.MEASUREMENTS)
        measured = check_history.read_pool_measurements(path)
        self.assertIsNotNone(measured)
        self.assertEqual(set(measured), set(self.MEASUREMENTS))
        self.assertAlmostEqual(measured["build-x"]["average_cpus"], 4.0)
        self.assertAlmostEqual(measured["build-x:restore"]["average_cpus"], 0.5)
        self.assertAlmostEqual(measured["tests-x"]["average_cpus"], 2.0)

        empty = root / "empty" / "absent"
        self.assertIsNone(check_history.read_pool_measurements(empty))
        self.assertFalse(empty.parent.exists(), "reading creates nothing")

        with mock.patch.dict(os.environ, {"SEEDDESK_VALIDATION_GATE_LOCK": os.fspath(path)}):
            self.assertEqual(check_history.pool_file(ROOT), path)
            self.assertEqual(check_history.pool_file(ROOT, Path("/named")), Path("/named"))
        env = clean_environ(drop_names=("SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_SHARED_STATE"))
        with mock.patch.dict(os.environ, env, clear=True):
            self.assertEqual(check_history.pool_file(ROOT), check_history.shared_state(ROOT) / "gate-slots.lock")

    def test_the_read_only_canonical_copy_names_its_repository_by_where_it_lies(self):
        temporary = temp_dir(self)
        with mock.patch.dict(os.environ, {"GIT_CEILING_DIRECTORIES": os.fspath(temporary)}):
            state = temporary / "common" / "seeddesk"
            copy = state / "canonical-source" / "commits" / ("a" * 40)
            copy.mkdir(parents=True)
            self.assertEqual(check_history.shared_state(copy), state)
            self.assertEqual(check_history.default_history(copy), state / "check-history")
            elsewhere = temporary / "commits" / ("b" * 40)
            elsewhere.mkdir(parents=True)
            with self.assertRaises(subprocess.CalledProcessError):
                check_history.shared_state(elsewhere)

    def test_the_command_reports_job_costs_as_text_and_as_json(self):
        temporary = temp_dir(self)
        history = temporary / "check-history"
        write_jsonl(history / "2026-10.jsonl", self.records())
        path = write_sdscheduler_history(temporary, self.MEASUREMENTS)
        arguments = ["--history", str(history), "--pool", str(path), "--since", "2026-10-06",
                     "--until", "2026-10-06", "--job-cost", "build-x", "tests-*", "--with", "tests-y"]
        document = run_cli(self, [*arguments, "--json"], as_json=True)
        self.assertEqual(document["gates"], 7)
        self.assertEqual([job["job"] for job in document["jobs"]], ["build-x", "tests-x", "tests-y"])
        self.assertEqual(document["jobs"][0]["cpu_seconds"], 438.0)
        self.assertEqual(document["since_ms"], epoch_ms(2026, 10, 6))
        self.assertEqual(document["until_ms"], epoch_ms(2026, 10, 7))
        self.assertEqual(document["measurements"], 3)

        text = run_cli(self, [*arguments, "--reasons", "--paths", "crates/a/"])
        self.assertIn("chat 6, merge-manager 1 — 7 gates, 6 of them ran at least one job", text)
        self.assertIn("pending in 6 gates: 4 passed, 1 interrupted, 1 not-run", text)
        self.assertIn("ran in 5 gates, 83% of those that ran a job, 5 runs: 3 its own, 2 restored", text)
        self.assertIn("4.000 CPUs (average_cpus), restoring 0.500 CPUs", text)
        self.assertIn("CPU-min: 7.3 total (6.9 its own, 0.4 restoring)", text)
        self.assertIn("with tests-y: it ran in 0 of the 5 gates, and in 1 gates without build-x", text)
        self.assertIn("only by them: 1 runs, 6.7 CPU-min", text)
        self.assertIn("crates/a/", text.split("followed back through")[1])
        self.assertIn("tests-y (tests)", text)
        self.assertIn("tests-y has no measurement", text)
        self.assertIn("Together, per gate:", text)

        with capture_streams(), self.assertRaises(SystemExit):
            check_history.main([*arguments[:4], "--since", "last week", "--job-cost", "build-x"])


class HostCostTests(unittest.TestCase):

    START = JobCostTests.NOON
    HOUR = check_history.HOUR_MS
    END = START + 3 * HOUR
    GIB = check_history.GIB
    MEASUREMENTS = {
        "build": {"mean_average_cpus": 2, "average_cpus": 99, "peak": 99 * GIB, "written_bytes": 99},
        "vm": {"average_cpus": 1, "peak": 3 * GIB, "written_bytes": 12_000_000_000},
        "build:restore": {"mean_average_cpus": 0.5, "peak": GIB, "written_bytes": 99, "max_seconds": 200},
        "check": {"cpu_seconds": 10, "seconds": 5, "peak": 0},
    }

    def records(self):
        def run(name, end, minutes, count, source="chat", **fields):
            return run_record(name, end, source, **{"started_unix_ms": end - minutes * 60_000,
                                                    "observation": "complete",
                                                    "jobs": {"ran": count, "dropped": 0}, **fields})

        return [
            run("a", self.START + 10 * 60_000, 60, 2),
            job_record("a", "build", seconds=3600, restored=False,
                       memory_peak_bytes=4 * self.GIB, io={"written_bytes": 9_000_000_000}),
            job_record("a", "vm", seconds=1800, kind="vm"),
            run("b", self.START + self.HOUR + 10 * 60_000, 30, 4, source="merge-manager"),
            job_record("b", "build", seconds=180, restored=True, io={"written_bytes": 0}),
            *[job_record("b", "unused-" + outcome, seconds=999999, outcome=outcome,
                         memory_peak_bytes=99 * self.GIB, io={"written_bytes": 999999})
              for outcome in ("proven", "not-run", "skipped")],
            run("c", self.START + self.HOUR + 20 * 60_000, 0, 0),
            run("d", self.START + self.HOUR + 40 * 60_000, 2, 1),
            job_record("d", "unknown", seconds=10, kind="tests", outcome="failed"),
            # No job observation is no evidence that it cost zero.
            run("e", self.START + 20 * 60_000, 5, 0, jobs=None, observation="missing"),
            run("before", self.START - 1, 5, 1), job_record("before", "build", seconds=100),
            run("until", self.END, 5, 1), job_record("until", "build", seconds=100),
            run("repository", self.START + 30 * 60_000, 1, 1, source=check_history.BUILD_SOURCE),
            job_record("repository", "build", seconds=999),
        ]

    def gates(self):
        return check_history.gates_in(self.records(), since_ms=self.START, until_ms=self.END)

    def test_costs_units_coverage_restorations_and_per_source_distributions(self):
        result = check_history.host_cost(self.gates(), self.MEASUREMENTS, since_ms=self.START, until_ms=self.END)
        total = result["total"]
        self.assertEqual((result["gates"], result["gates_that_ran_a_job"]), (5, 3))
        self.assertEqual(total["runs"], 4)
        self.assertAlmostEqual(total["wall_hours"], 5590 / 3600)
        self.assertAlmostEqual(total["cpu_hours"], 2.525)
        self.assertAlmostEqual(total["peak_memory_gib_hours"], 5.55)
        self.assertAlmostEqual(total["gib_per_busy_cpu"], 5.55 / 2.525)
        self.assertEqual(total["written_bytes"], 21_000_000_000)
        self.assertEqual(total["written_bytes_per_day"], 168_000_000_000)
        self.assertEqual(total["coverage"], {
            "duration": 4, "cpu": 3, "memory_recorded": 1, "memory_pool": 2, "paired": 3,
            "writes_recorded": 2, "writes_pool": 1, "restored": 1, "restored_inferred": 0,
            "duration_missing": 0, "cpu_missing": 1, "memory_missing": 1, "writes_missing": 1,
        })
        self.assertEqual(result["by_kind"]["vm"]["gib_per_busy_cpu"], 3)
        self.assertAlmostEqual(result["by_kind"]["build"]["cpu_hours"], 2.025)
        chat = result["by_source"]["chat"]
        self.assertEqual(chat["gates"], 4)
        self.assertEqual(chat["cpu_hours"]["samples"], 2)
        self.assertEqual(chat["cpu_hours"]["median"], 1.25)
        self.assertEqual(chat["cpu_hours"]["mean"], 1.25)
        self.assertEqual(chat["cpu_hours"]["p90"], 2.25)
        self.assertEqual(chat["ran_a_job"]["cpu_hours"]["mean"], 2.5)
        self.assertEqual(result["by_source"]["merge-manager"]["wall_minutes"]["median"], 30)
        self.assertEqual(result["gates_per_hour"]["median"], 2)
        self.assertEqual(result["gates_per_hour"]["peak"], 3)
        self.assertAlmostEqual(result["gates_per_hour"]["p90"], 2.8)
        self.assertEqual(result["gates_with_incomplete_jobs"], 1)
        named = check_history.job_costs(self.gates(), ["*"], self.MEASUREMENTS)
        self.assertAlmostEqual(total["cpu_hours"] * 3600, sum(job["cpu_seconds"] for job in named["jobs"]))

    def test_missing_duration_and_partial_memory_do_not_make_costs_or_ratios(self):
        cost = check_history.HostCost()
        # Older records infer a restoration, but never price it as a build.
        cost.add({"seconds": 100}, "build", self.MEASUREMENTS)
        cost.add({"seconds": None, "memory_peak_bytes": self.GIB, "io": {"written_bytes": 50}},
                 "vm", self.MEASUREMENTS)
        cost.add({"seconds": 5, "memory_peak_bytes": 0}, "check", self.MEASUREMENTS)
        document = cost.document(1)
        self.assertAlmostEqual(document["cpu_hours"], 60 / 3600)
        self.assertEqual(document["coverage"]["restored_inferred"], 1)
        self.assertEqual(document["coverage"]["duration_missing"], 1)
        self.assertEqual(document["coverage"]["memory_missing"], 2)
        # The CPU-only check is not in the denominator of the memory ratio.
        self.assertEqual(document["gib_per_busy_cpu"], 2)
        blind = check_history.host_cost(self.gates(), None, since_ms=self.START, until_ms=self.END)
        self.assertEqual(blind["total"]["coverage"]["cpu"], 0)
        self.assertEqual(blind["total"]["coverage"]["memory_recorded"], 1)
        self.assertEqual(blind["total"]["written_bytes"], 9_000_000_000)
        self.assertEqual(blind["by_source"]["chat"]["cpu_hours"]["samples"], 1, "the true empty gate costs zero")
        self.assertIn("Pool measurements could not be read", check_history.host_cost_report(
            blind, history=Path("history"), pool=Path("absent")))

    def test_dropped_or_missing_job_records_are_excluded_from_cpu_distributions(self):
        gates = self.gates()
        by_run = {gate.run: gate for gate in gates}
        by_run["a"].details["jobs"]["dropped"] = 1
        by_run["b"].details["jobs"]["ran"] = 99
        result = check_history.host_cost(gates, self.MEASUREMENTS, since_ms=self.START, until_ms=self.END)
        self.assertEqual(result["gates_with_incomplete_jobs"], 3)
        self.assertEqual(result["by_source"]["merge-manager"]["cpu_hours"]["samples"], 0)
        self.assertEqual(result["by_source"]["chat"]["cpu_hours"]["samples"], 1)
        self.assertEqual(result["total"]["cpu_hours"], 2.525, "known work is still counted in partial totals")

    def test_empty_windows_idle_hours_and_partial_edges(self):
        empty = check_history.host_cost([], {}, since_ms=self.START, until_ms=self.END)
        self.assertEqual(empty["gates_per_hour"]["samples"], 3)
        self.assertEqual(empty["gates_per_hour"]["median"], 0)
        self.assertIsNone(empty["total"]["gib_per_busy_cpu"])
        partial = check_history.host_cost(self.gates(), {}, since_ms=self.START + 1,
                                          until_ms=self.START + 2 * self.HOUR - 1)
        self.assertEqual(partial["gates_per_hour"]["samples"], 0)
        self.assertIsNone(partial["gates_per_hour"]["peak"])
        self.assertEqual(partial["gates_per_hour"]["partial_hour_gates"], 5)

    def test_both_commands_read_a_synthetic_record_without_changing_or_locking_it(self):
        temporary = temp_dir(self)
        history = temporary / "check-history"
        write_jsonl(history / "2026-10.jsonl", self.records(), trailing='{"schema":99,"record":"run"}\nnot json\n')
        path = write_sdscheduler_history(temporary, self.MEASUREMENTS)
        history_dir = path.parent / "sdscheduler" / "history" / "local"
        before = {f.name: (f.stat().st_size, f.stat().st_mtime_ns) for f in history_dir.iterdir()}
        args = ["--history", str(history), "--pool", str(path), "--host-cost", "--since", "3h"]
        with mock.patch.object(check_history.time, "time", return_value=self.END / 1000):
            document = run_cli(self, [*args, "--json"], as_json=True)
            self.assertEqual(document["total"]["cpu_hours"], 2.525)
            self.assertEqual(document["window"]["since_ms"], self.START)
            text = run_cli(self, args)
            self.assertIn("peak-GiB-h", text)
            self.assertIn("5 completed gates", text)
            self.assertIn("writes 2 recorded + 1 pool, 1 unknown", text)
            self.assertEqual(run_cli(self, [*args, "--source", "merge-manager", "--json"], as_json=True)["gates"], 1)
        after = {f.name: (f.stat().st_size, f.stat().st_mtime_ns) for f in history_dir.iterdir()}
        self.assertEqual(after, before)
        with capture_streams(), self.assertRaises(SystemExit):
            check_history.main([*args, "--since", "2026-10-10", "--until", "2026-10-01"])


class MergeRerunTests(unittest.TestCase):
    """How much of the Merge Manager's work repeated a chat's own gates
    (`check_history.py --merge-reruns`)."""

    NOON = JobCostTests.NOON

    def records(self):
        t = self.NOON
        mm = "merge-manager"
        return [
            # The chat gated its first commit, then its second; a restored
            # build there counts as nothing it ran.
            run_record("chat:one", t - 30, commit="p1"),
            job_record("chat:one", "tests-a", seconds=5.0, kind="tests", source="chat", commit="p1"),
            run_record("chat:two", t - 20, commit="p2"),
            job_record("chat:two", "vm-a", seconds=50.0, kind="vm", source="chat", commit="p2"),
            job_record("chat:two", "build-b", seconds=3.0, source="chat", commit="p2", restored=True),
            run_record("merge-manager:m", t, mm, commit="candidate", base="canonical"),
            job_record("merge-manager:m", "tests-a", seconds=6.0, kind="tests", source=mm),
            job_record("merge-manager:m", "vm-a", seconds=60.0, kind="vm", source=mm),
            job_record("merge-manager:m", "build-b", seconds=30.0, source=mm, restored=False),
            job_record("merge-manager:m", "build-c", seconds=2.0, source=mm, restored=True),
            job_record("merge-manager:m", "tests-c", outcome="not-run", kind="tests", source=mm),
            # A validation that merged two proposals is not compared, nor is
            # one Git cannot answer about.
            run_record("merge-manager:both", t + 1, mm, commit="two", base="canonical"),
            job_record("merge-manager:both", "tests-a", seconds=7.0, kind="tests", source=mm),
            run_record("merge-manager:unknown", t + 2, mm, commit="lost", base="canonical"),
            run_record("merge-manager:fresh", t + 3, mm, commit="fresh", base="canonical"),
            job_record("merge-manager:fresh", "tests-z", seconds=4.0, kind="tests", source=mm),
        ]

    @staticmethod
    def lines(run):
        return {"candidate": [["p2", "p1"]], "two": [["p1"], ["p9"]], "fresh": [["p8"]]}.get(run.get("commit"))

    def test_the_merge_managers_time_divides_by_what_the_chat_ran(self):
        result = check_history.merge_reruns(self.records(), self.lines, since_ms=self.NOON - 1000)
        self.assertEqual(result["validations"], 4)
        self.assertEqual(result["compared"], 2)
        self.assertEqual(result["without_repeats"], 1)
        self.assertEqual(result["seconds"]["repeat"], {"vm": 60.0, "tests": 6.0})
        self.assertEqual(result["seconds"]["first"], {"build": 30.0, "tests": 4.0})
        self.assertEqual(result["seconds"]["restored"], {"build": 2.0})
        self.assertEqual([item["job"] for item in result["most_repeated"]], ["vm-a", "tests-a"])
        report = check_history.merge_reruns_report(result, since_ms=None, until_ms=None)
        self.assertIn("4, of which 2 merged exactly one proposal", report)
        self.assertIn("re-ran jobs the proposal's own chat gates had run: vm 0.0 h, tests 0.0 h", report)
        self.assertIn("1 of 2 re-ran nothing those gates had run.", report)

    def test_a_window_without_validations_says_so(self):
        result = check_history.merge_reruns(self.records(), self.lines, since_ms=self.NOON + 10_000)
        self.assertEqual((result["validations"], result["compared"]), (0, 0))
        self.assertEqual(check_history.merge_reruns_report(result, since_ms=None, until_ms=None).count("\n"), 1)


class ObservationOnlyTests(unittest.TestCase):
    def test_no_gate_or_route_decision_reads_the_history(self):
        # Only check_history.py and the in-memory gate_placement_simulator.py may read history;
        # gates, route classifiers, and qualification plans must not depend on prior evidence.
        diagnostic_readers = {"check_history.py", "gate_placement_simulator.py"}
        readers = []
        for path in sorted([*ROOT.glob("scripts/*"), *ROOT.glob("tests/vm/vm_acceptance/*.py")]):
            if path.is_file() and path.name not in diagnostic_readers and _reads_the_history(path):
                readers.append(path.name)
        rust = git(ROOT, "ls-files", "-z", "--", "*.rs", strip=False).split("\0")
        for relative in filter(None, rust):
            path = ROOT / relative
            # The recorder itself, and tests, which read what they recorded.
            if (path.name in ("check_history.rs", "tests.rs") or "check_history" in path.parts
                    or "tests" in path.parts or not path.is_file()):
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            if "check_history::read_" in text or "check_history::history_path" in text:
                readers.append(os.fspath(path.relative_to(ROOT)))
        self.assertEqual(readers, [])

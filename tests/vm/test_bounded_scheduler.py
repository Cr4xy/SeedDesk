from __future__ import annotations

import io
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import textwrap
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
HELPERS = Path(__file__).resolve().parent
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import bounded_scheduler  # noqa: E402
from bounded_scheduler import (  # noqa: E402
    HOST_UNAVAILABLE_STATUS,
    MINIMUM_FREE_BYTES,
    ScheduledTask,
    ScheduledTaskFailed,
    SchedulerError,
    exhausted_filesystem,
    run_bounded_probe,
    run_tasks,
)
import atomic_file
from directory_watch import await_exit, await_path


class BoundedSchedulerTests(unittest.TestCase):
    def temp_dir(self) -> Path:
        return Path(self.enterContext(tempfile.TemporaryDirectory()))

    @staticmethod
    def _probe(source: str, *, timeout: float = 10):
        return run_bounded_probe(
            (sys.executable, "-c", source),
            cwd=ROOT,
            env=os.environ,
            timeout_seconds=timeout,
            max_output_bytes=1024,
        )

    def test_probes_bound_output_before_waiting_for_exit(self) -> None:
        with self.assertRaisesRegex(SchedulerError, "oversized"):
            self._probe("import os,signal; os.write(1,b'x'*1048576); signal.pause()")

    def test_probes_retire_descendants_that_inherit_the_output_pipe(self) -> None:
        source = "import os,signal; pid=os.fork(); signal.pause() if pid == 0 else os.write(1,b'identity\\n')"
        result = self._probe(source)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"identity\n")

    def test_probe_timeout_kills_the_process_group(self) -> None:
        with self.assertRaises(subprocess.TimeoutExpired):
            self._probe("import signal; signal.pause()", timeout=0.1)

    def write_script(self, directory: Path, name: str, source: str) -> Path:
        """Write a worker program; `HELPERS` in it names this directory, whose
        `directory_watch` lets a worker wait for a file without polling."""
        script = directory / name
        source = textwrap.dedent(source).lstrip().replace("HELPERS", repr(os.fspath(HELPERS)))
        atomic_file.write_text(script, source, encoding="utf-8")
        script.chmod(0o755)
        return script

    def write_failing_descendant_script(self, directory: Path, name: str, message: str, status: int) -> Path:
        return self.write_script(
            directory,
            name,
            f"""
            #!/usr/bin/env python3
            from pathlib import Path
            import subprocess
            import sys

            child = subprocess.Popen([
                sys.executable,
                "-c",
                "import signal; signal.signal(signal.SIGTERM, "
                "signal.SIG_IGN); signal.pause()",
            ])
            pid_file = Path(sys.argv[1])
            staged = pid_file.with_name(pid_file.name + ".partial")
            staged.write_text(str(child.pid))
            staged.replace(pid_file)
            print({message!r}, flush=True)
            Path(sys.argv[2]).touch()
            raise SystemExit({status})
            """,
        )

    def run_failed(self, tasks, directory: Path, *, heading: str, max_parallel: int = 2,
                   output: io.BytesIO | None = None, **kwargs) -> tuple[ScheduledTaskFailed, str]:
        stream = io.BytesIO() if output is None else output
        with self.assertRaises(ScheduledTaskFailed) as raised:
            run_tasks(
                tasks,
                max_parallel=max_parallel,
                working_directory=directory,
                heading=heading,
                output=stream,
                **kwargs,
            )
        return raised.exception, stream.getvalue().decode()

    @staticmethod
    def released_once_the_failure_is_dealt_with(
        output: io.BytesIO, failed: str, sibling: Path, release: Path,
    ):
        """Touches release once the scheduler logs failed's failure and re-waits on sibling; a
        broken scheduler that cancels sibling on failure signals it before re-waiting, preventing
        sibling from completing its remaining work.
        """
        wait = bounded_scheduler.await_exits

        def released(processes, timeout, **options):
            if (f"[scheduler] finished {failed}: status".encode() in output.getvalue()
                    and any(process.args[0] == os.fspath(sibling) for process in processes)):
                release.touch()
            return wait(processes, timeout, **options)

        return mock.patch.object(bounded_scheduler, "await_exits", released)

    def test_live_progress_arrives_before_completion_and_preserves_the_full_log(self) -> None:
        directory = self.temp_dir()
        observed = directory / "progress-observed"
        worker = self.write_script(
            directory,
            "waiting-worker.py",
            """
            #!/usr/bin/env python3
            from pathlib import Path
            import sys
            sys.path.insert(0, HELPERS)
            from directory_watch import await_path

            print("x" * 10000, flush=True)
            print("waiting for live progress", flush=True)
            try:
                await_path(Path(sys.argv[1]), seconds=30)
            except TimeoutError:
                raise SystemExit("live progress never arrived")
            print("output after progress", flush=True)
            """,
        )

        class ObservedOutput(io.BytesIO):
            def write(self, payload: bytes) -> int:
                if payload == (
                    b"[scheduler] worker: recent output: waiting for live progress\n"
                ):
                    atomic_file.write_text(observed, "observed", encoding="utf-8")
                return super().write(payload)

        output = ObservedOutput()
        outcomes = run_tasks(
            (ScheduledTask("worker", (os.fspath(worker), os.fspath(observed))),),
            max_parallel=1,
            working_directory=directory,
            heading="live progress test",
            output=output,
            progress_interval_seconds=0.05,
        )
        self.assertEqual(outcomes[0].returncode, 0)
        report = output.getvalue()
        self.assertLess(
            report.index(b"[scheduler] worker: recent output: waiting for live progress"),
            report.index(b"[worker] passed"),
        )
        self.assertIn(b"[scheduler] finished worker: status 0", report)
        self.assertIn(b"[worker] " + b"x" * 10000 + b"\n", report)
        self.assertIn(b"[worker] output after progress\n", report)
        for line in report.splitlines():
            if line.startswith(b"[scheduler] worker: recent output: "):
                self.assertLessEqual(len(line), 2048 + 40)

    def test_an_orphaned_zombie_does_not_strand_a_successful_lane(self):
        # Use a separate subreaper so the test never adopts another test's
        # children. Deliberately retain the orphan until run_tasks returns.
        directory = self.temp_dir()
        worker = self.write_script(directory, "zombie-worker.py", """
            #!/usr/bin/env python3
            import os
            child = os.fork()
            if child == 0:
                os._exit(0)
            # Wait for the child to exit and leave it unreaped: a zombie.
            os.waitid(os.P_PID, child, os.WEXITED | os.WNOWAIT)
            os._exit(0)
        """)
        driver = self.write_script(directory, "subreaper.py", f"""
            #!/usr/bin/env python3
            import ctypes
            import os
            from pathlib import Path
            import sys
            sys.path.insert(0, {str(ROOT / 'scripts')!r})
            from bounded_scheduler import ScheduledTask, run_tasks
            assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0
            result = run_tasks((ScheduledTask("zombie fixture", ({str(worker)!r},)),),
                max_parallel=1, working_directory=Path({str(directory)!r}), heading="zombie fixture")
            assert result[0].returncode == 0
            assert os.waitpid(-1, 0)[0] > 0
            print("orphan reaped after scheduler completion")
        """)
        result = subprocess.run([str(driver)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, timeout=30, check=False)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("orphan reaped after scheduler completion", result.stdout)

    def test_parallelism_is_bounded_and_output_order_is_declaration_order(self) -> None:
        # Workers rendezvous via watched files (not sleeps, which flaked under gate load) so peak=2
        # is forced, worker 3 waits until one exits (preventing peak=3), and worker 2 finishes
        # before worker 1 to prove declaration-order reporting.
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            counter = directory / "counter"
            maximum = directory / "maximum"
            lock = directory / "lock"
            met = directory / "first-met-second"
            departed = directory / "second-departed"
            third_arrived = directory / "third-arrived"
            worker = self.write_script(
                directory,
                "worker.py",
                """
                #!/usr/bin/env python3
                import fcntl
                from pathlib import Path
                import sys
                sys.path.insert(0, HELPERS)
                import directory_watch

                (
                    name,
                    counter_name,
                    maximum_name,
                    lock_name,
                    met_name,
                    departed_name,
                    third_name,
                ) = sys.argv[1:]
                counter = Path(counter_name)
                maximum = Path(maximum_name)
                lock = Path(lock_name)
                met = Path(met_name)
                departed = Path(departed_name)
                third_arrived = Path(third_name)
                DEADLINE_SECONDS = 30.0


                def publish(path, text):
                    staged = path.with_name(path.name + ".partial")
                    staged.write_text(text)
                    staged.replace(path)


                def adjust(step):
                    with lock.open("a+") as guard:
                        fcntl.flock(guard, fcntl.LOCK_EX)
                        active = int(counter.read_text() if counter.exists() else "0") + step
                        publish(counter, str(active))
                        peak = int(maximum.read_text() if maximum.exists() else "0")
                        publish(maximum, str(max(active, peak)))
                        return active


                def wait_until(condition, what):
                    try:
                        directory_watch.wait_until(
                            condition, seconds=DEADLINE_SECONDS, what=what,
                            watching=(counter.parent,),
                        )
                    except TimeoutError:
                        print(f"{name} gave up waiting for {what}")
                        sys.exit(1)


                adjust(1)
                try:
                    if name in ("first", "second"):
                        wait_until(lambda: adjust(0) >= 2, "a partner")
                    if name == "first":
                        publish(met, "first")
                        wait_until(departed.exists, "the second worker to finish")
                    if name == "second":
                        wait_until(met.exists, "the first worker to notice it")
                    if name == "third":
                        publish(third_arrived, "third")
                        wait_until(met.exists, "the pair to meet")
                    print(f"completed {name}")
                    if name == "second":
                        publish(departed, "second")
                finally:
                    adjust(-1)
                """,
            )
            tasks = tuple(
                ScheduledTask(
                    name=name,
                    command=(
                        os.fspath(worker),
                        name,
                        os.fspath(counter),
                        os.fspath(maximum),
                        os.fspath(lock),
                        os.fspath(met),
                        os.fspath(departed),
                        os.fspath(third_arrived),
                    ),
                )
                for name in ("first", "second", "third")
            )
            output = io.BytesIO()

            outcomes = run_tasks(
                tasks,
                max_parallel=2,
                working_directory=directory,
                heading="bounded test",
                output=output,
            )

            self.assertEqual(maximum.read_text(), "2")
            self.assertEqual(counter.read_text(), "0")
            self.assertTrue(all(outcome.returncode == 0 for outcome in outcomes))
            report = output.getvalue().decode()
            self.assertLess(
                report.index("[first] completed first"),
                report.index("[second] completed second"),
            )
            self.assertLess(
                report.index("[second] completed second"),
                report.index("[third] completed third"),
            )
            self.assertLess(
                min(
                    report.index("[scheduler] finished first: status 0"),
                    report.index("[scheduler] finished second: status 0"),
                ),
                report.index("[scheduler] started third"),
                "the third worker started while both of the pair still ran",
            )

    def test_invalid_prerequisite_graph_and_resource_budget_fail_before_launch(self) -> None:
        directory = ROOT.resolve()
        invalid_schedules = (
            (
                (
                    ScheduledTask(
                        "first",
                        ("/usr/bin/true",),
                        prerequisites=("missing",),
                    ),
                ),
                None,
                "unknown prerequisite",
            ),
            (
                (
                    ScheduledTask(
                        "first",
                        ("/usr/bin/true",),
                        prerequisites=("second",),
                    ),
                    ScheduledTask(
                        "second",
                        ("/usr/bin/true",),
                        prerequisites=("first",),
                    ),
                ),
                None,
                "prerequisite cycle",
            ),
            (
                (
                    ScheduledTask(
                        "first",
                        ("/usr/bin/true",),
                        resource_group="applications",
                    ),
                ),
                {"receipts": 1},
                "name every used group exactly",
            ),
        )
        for tasks, resource_limits, message in invalid_schedules:
            with self.subTest(message=message), self.assertRaisesRegex(
                SchedulerError, message
            ):
                run_tasks(
                    tasks,
                    max_parallel=2,
                    resource_limits=resource_limits,
                    working_directory=directory,
                    heading="invalid schedule",
                    output=io.BytesIO(),
                )

    def test_prerequisite_pipeline_releases_work_early_with_shared_resource_cap(self) -> None:
        # Forces pipeline overlaps via file waits with deadlines instead of sleeps (which miss
        # overlaps on loaded hosts when spawns exceed sleep duration); missing overlaps fail via
        # waiter timeout.
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            events = directory / "events"
            lock = directory / "lock"
            worker = self.write_script(
                directory,
                "pipeline-worker.py",
                """
                #!/usr/bin/env python3
                import fcntl
                from pathlib import Path
                import sys
                import time
                sys.path.insert(0, HELPERS)
                from directory_watch import await_path

                group, name, wait_for, events_name, lock_name = sys.argv[1:]
                root = Path(events_name).parent

                def number(path):
                    return int(path.read_text() if path.exists() else "0")

                def publish(path, text):
                    staged = path.with_name(path.name + ".partial")
                    staged.write_text(text)
                    staged.replace(path)

                with Path(lock_name).open("a+") as guard:
                    fcntl.flock(guard, fcntl.LOCK_EX)
                    for resource in ("total", group):
                        active = root / f"{resource}.active"
                        maximum = root / f"{resource}.maximum"
                        current = number(active) + 1
                        publish(active, str(current))
                        publish(maximum, str(max(current, number(maximum))))
                    with Path(events_name).open("a") as stream:
                        stream.write(f"start\\t{name}\\t{time.monotonic_ns()}\\n")
                    publish(root / f"{name}.started", "ready")
                if wait_for != "-":
                    try:
                        await_path(root / f"{wait_for}.started", seconds=30)
                    except TimeoutError:
                        raise SystemExit(f"timed out waiting for {wait_for}")
                with Path(lock_name).open("a+") as guard:
                    fcntl.flock(guard, fcntl.LOCK_EX)
                    with Path(events_name).open("a") as stream:
                        stream.write(f"finish\\t{name}\\t{time.monotonic_ns()}\\n")
                    for resource in ("total", group):
                        active = root / f"{resource}.active"
                        publish(active, str(number(active) - 1))
                print(f"completed {name}")
                """,
            )

            def task(
                name: str,
                group: str,
                prerequisites: tuple[str, ...] = (),
                wait_for: str = "-",
            ) -> ScheduledTask:
                return ScheduledTask(
                    name=name,
                    command=(
                        os.fspath(worker),
                        group,
                        name,
                        wait_for,
                        os.fspath(events),
                        os.fspath(lock),
                    ),
                    prerequisites=prerequisites,
                    resource_group=group,
                )

            tasks = (
                task("receipt one", "receipts"),
                task(
                    "receipt two",
                    "receipts",
                    ("receipt one",),
                    "application one",
                ),
                task("receipt three", "receipts", ("receipt two",)),
                task(
                    "application one",
                    "applications",
                    ("receipt one",),
                    "application two",
                ),
                task("application two", "applications", ("receipt two",)),
                task("application three", "applications", ("receipt three",)),
            )
            output = io.BytesIO()

            run_tasks(
                tasks,
                max_parallel=2,
                resource_limits={"receipts": 1, "applications": 2},
                working_directory=directory,
                heading="readiness test",
                output=output,
            )

            observed: dict[tuple[str, str], int] = {}
            for line in events.read_text().splitlines():
                action, name, timestamp = line.split("\t")
                observed[(action, name)] = int(timestamp)
            for label in ("one", "two", "three"):
                self.assertLessEqual(
                    observed[("finish", f"receipt {label}")],
                    observed[("start", f"application {label}")],
                )
            self.assertLess(
                observed[("start", "application one")],
                observed[("finish", "receipt two")],
            )
            self.assertEqual((directory / "total.maximum").read_text(), "2")
            self.assertEqual((directory / "receipts.maximum").read_text(), "1")
            self.assertEqual((directory / "applications.maximum").read_text(), "2")
            report = output.getvalue().decode()
            self.assertIn(
                "resource limits: receipts=1, applications=2",
                report,
            )
            self.assertLess(
                report.index("[receipt three] passed"),
                report.index("[application one] passed"),
            )

    def test_prerequisite_failure_leaves_independent_work_running_to_its_end(self) -> None:
        directory = self.temp_dir()
        descendant_pid = directory / "descendant.pid"
        refused = directory / "receipt-refused"
        released = directory / "application-released"
        finished = directory / "application-finished"
        never_prepared = directory / "never-prepared"
        never_started = directory / "never-started"
        first_receipt = self.write_script(
            directory,
            "first-receipt.py",
            """
            #!/usr/bin/env python3
            print("first receipt ready")
            """,
        )
        failed_receipt = self.write_failing_descendant_script(
            directory, "failed-receipt.py", "receipt refusal", 29,
        )
        sibling = self.write_script(
            directory,
            "pipeline-sibling.py",
            """
            #!/usr/bin/env python3
            from pathlib import Path
            import sys
            sys.path.insert(0, HELPERS)
            from directory_watch import await_path

            print("application running", flush=True)
            # Work done strictly after the scheduler dealt with the
            # sibling failure: an application that was cancelled by it
            # is never released, and could not reach the lines below.
            try:
                await_path(Path(sys.argv[1]), seconds=30)
            except TimeoutError:
                raise SystemExit("the scheduler never went on with this application")
            Path(sys.argv[2]).touch()
            print("application finished", flush=True)
            """,
        )
        tasks = (
            ScheduledTask(
                "receipt one",
                (os.fspath(first_receipt),),
                resource_group="receipts",
            ),
            ScheduledTask(
                "receipt two",
                (
                    os.fspath(failed_receipt),
                    os.fspath(descendant_pid),
                    os.fspath(refused),
                ),
                prerequisites=("receipt one",),
                resource_group="receipts",
            ),
            ScheduledTask(
                "receipt three",
                ("/usr/bin/touch", os.fspath(never_prepared)),
                prerequisites=("receipt two",),
                resource_group="receipts",
            ),
            ScheduledTask(
                "application one",
                (os.fspath(sibling), os.fspath(released), os.fspath(finished)),
                prerequisites=("receipt one",),
                resource_group="applications",
            ),
            ScheduledTask(
                "application two",
                ("/usr/bin/touch", os.fspath(never_started)),
                prerequisites=("receipt two",),
                resource_group="applications",
            ),
        )
        output = io.BytesIO()

        with self.released_once_the_failure_is_dealt_with(
            output, "receipt two", sibling, released,
        ):
            failed, report = self.run_failed(
                tasks,
                directory,
                heading="pipeline failure test",
                output=output,
                resource_limits={"receipts": 1, "applications": 2},
            )

        self.assertEqual([outcome.name for outcome in failed.failures], ["receipt two"])
        self.assertEqual(failed.outcome.returncode, 29)
        self.assertIsNone(failed.host_unavailable)
        self.assertEqual(
            [(outcome.name, outcome.not_run) for outcome in failed.not_run],
            [
                ("receipt three", "its prerequisite 'receipt two' did not pass"),
                ("application two", "its prerequisite 'receipt two' did not pass"),
            ],
        )
        # The failure's own escaped tree retires with it, so nothing it
        # left behind competes with the siblings still running.
        pid = int(descendant_pid.read_text())
        self.assertTrue(await_exit(pid, seconds=2), "the failure's descendant still runs")
        self.assertTrue(finished.exists())
        self.assertFalse(never_prepared.exists())
        self.assertFalse(never_started.exists())
        self.assertLess(
            report.index("[receipt one] passed"),
            report.index("[receipt two] failed with status 29"),
        )
        self.assertLess(
            report.index("[receipt two] failed with status 29"),
            report.index("[application one] passed"),
        )
        self.assertIn("[receipt two] receipt refusal", report)
        self.assertIn("[application one] application finished", report)
        self.assertIn(
            "[receipt three] not run: its prerequisite 'receipt two' did not pass",
            report,
        )
        self.assertIn(
            "[application two] not run: its prerequisite 'receipt two' did not pass",
            report,
        )
        self.assertIn("1 of 5 scheduled tasks failed: receipt two (status 29)", report)

    def test_every_independent_failure_is_reported_by_one_schedule(self) -> None:
        directory = self.temp_dir()
        late = self.write_script(
            directory,
            "late-failure.py",
            """
            #!/usr/bin/env python3
            import sys
            from pathlib import Path
            sys.path.insert(0, HELPERS)
            from directory_watch import await_path

            try:
                await_path(Path(sys.argv[1]), seconds=30)
            except TimeoutError:
                raise SystemExit("the early failure never happened")
            print("late failure", flush=True)
            raise SystemExit(41)
            """,
        )
        early = self.write_script(
            directory,
            "early-failure.py",
            """
            #!/usr/bin/env python3
            import sys
            from pathlib import Path

            print("early failure", flush=True)
            Path(sys.argv[1]).touch()
            raise SystemExit(17)
            """,
        )
        marker = directory / "early-failed"
        passed = directory / "passed"
        tasks = (
            ScheduledTask("late", (os.fspath(late), os.fspath(marker))),
            ScheduledTask("early", (os.fspath(early), os.fspath(marker))),
            ScheduledTask("third", ("/usr/bin/touch", os.fspath(passed))),
        )
        failed, report = self.run_failed(tasks, directory, heading="every failure test")

        # Declaration order, not the order the failures happened in, and
        # the first of them is still the schedule's own answer.
        self.assertEqual(
            [(outcome.name, outcome.returncode) for outcome in failed.failures],
            [("late", 41), ("early", 17)],
        )
        self.assertEqual(failed.outcome.name, "late")
        self.assertEqual(failed.not_run, ())
        self.assertTrue(passed.exists())
        self.assertIn("[late] failed with status 41", report)
        self.assertIn("[early] failed with status 17", report)
        self.assertIn("[third] passed", report)
        self.assertIn(
            "2 of 3 scheduled tasks failed: late (status 41), early (status 17)",
            report,
        )

    def test_a_failure_reaps_only_its_own_tree_and_leaves_siblings_alone(self) -> None:
        directory = self.temp_dir()
        descendant_pid = directory / "descendant.pid"
        failed_marker = directory / "failed"
        released = directory / "sibling-released"
        failure = self.write_failing_descendant_script(
            directory, "failure.py", "deliberate failure", 23,
        )
        sibling = self.write_script(
            directory,
            "surviving-sibling.py",
            """
            #!/usr/bin/env python3
            from pathlib import Path
            import subprocess
            import sys
            sys.path.insert(0, HELPERS)
            from directory_watch import await_path

            child = subprocess.Popen(
                [sys.executable, "-c", "import signal; signal.pause()"]
            )
            try:
                await_path(Path(sys.argv[1]), seconds=30)
            except TimeoutError:
                raise SystemExit("the scheduler never went on with this task")
            # A live descendant of a task nobody cancelled must still be
            # alive once the failure beside it has been dealt with.
            if child.poll() is not None:
                raise SystemExit("this task's own descendant was killed")
            child.terminate()
            child.wait()
            print("sibling survived", flush=True)
            """,
        )
        output = io.BytesIO()
        tasks = (
            ScheduledTask(
                name="failure",
                command=(
                    os.fspath(failure),
                    os.fspath(descendant_pid),
                    os.fspath(failed_marker),
                ),
            ),
            ScheduledTask(
                name="sibling",
                command=(os.fspath(sibling), os.fspath(released)),
            ),
        )

        with self.released_once_the_failure_is_dealt_with(
            output, "failure", sibling, released,
        ):
            failed, report = self.run_failed(tasks, directory, heading="failure test", output=output)

        self.assertEqual([outcome.name for outcome in failed.failures], ["failure"])
        self.assertEqual(failed.outcome.returncode, 23)
        pid = int(descendant_pid.read_text())
        self.assertTrue(await_exit(pid, seconds=2), "the failure's descendant still runs")
        self.assertIn("[failure] failed with status 23", report)
        self.assertIn("[failure] deliberate failure", report)
        self.assertIn("[sibling] passed", report)
        self.assertIn("[sibling] sibling survived", report)

    def test_a_host_that_cannot_run_a_check_abandons_the_rest(self) -> None:
        directory = self.temp_dir()
        never_started = directory / "never-started"
        slow = self.write_script(
            directory,
            "slow.py",
            """
            #!/usr/bin/env python3
            import signal
            print("slow work", flush=True)
            signal.pause()
            """,
        )
        tasks = (
            ScheduledTask(
                name="unusable host",
                command=(
                    sys.executable,
                    "-c",
                    f"raise SystemExit({HOST_UNAVAILABLE_STATUS})",
                ),
            ),
            ScheduledTask(name="slow", command=(os.fspath(slow),)),
            ScheduledTask(
                name="later", command=("/usr/bin/touch", os.fspath(never_started))
            ),
        )
        failed, report = self.run_failed(tasks, directory, heading="unusable host test")

        self.assertEqual([outcome.name for outcome in failed.failures], ["unusable host"])
        self.assertIn("cannot run its check at all", failed.host_unavailable or "")
        self.assertFalse(never_started.exists())
        self.assertIn("[slow] cancelled and reaped", report)
        self.assertIn(
            "[later] not run: the schedule stopped before it could start", report
        )

    def test_a_fail_slow_schedule_still_runs_every_lane_it_can(self) -> None:
        directory = self.temp_dir()
        later = directory / "later"
        tasks = (
            ScheduledTask(
                name="ordinary failure",
                command=(sys.executable, "-c", "raise SystemExit(3)"),
            ),
            ScheduledTask(name="later", command=("/usr/bin/touch", os.fspath(later))),
        )
        failed, _report = self.run_failed(
            tasks,
            directory,
            max_parallel=1,
            heading="fail slow test",
            host_unavailable=lambda: None,
        )

        self.assertIsNone(failed.abandoned)
        self.assertTrue(later.exists())

    def test_an_ordinary_failure_on_an_exhausted_filesystem_abandons_the_rest(
        self,
    ) -> None:
        directory = self.temp_dir()
        never_started = directory / "never-started"
        tasks = (
            ScheduledTask(
                name="ordinary failure",
                command=(sys.executable, "-c", "raise SystemExit(3)"),
            ),
            ScheduledTask(
                name="later", command=("/usr/bin/touch", os.fspath(never_started))
            ),
        )
        failed, _report = self.run_failed(
            tasks,
            directory,
            max_parallel=1,
            heading="no space test",
            host_unavailable=lambda: "the filesystem holding /x has 0 bytes free",
        )

        self.assertEqual(failed.outcome.returncode, 3)
        self.assertEqual(
            failed.host_unavailable,
            "the filesystem holding /x has 0 bytes free",
        )
        self.assertFalse(never_started.exists())

    def test_an_exhausted_filesystem_is_named_and_a_roomy_one_is_not(self) -> None:
        directory = self.temp_dir()
        self.assertIsNone(exhausted_filesystem((directory,)))
        self.assertIsNone(exhausted_filesystem((directory / "absent",)))
        statistics = os.statvfs(directory)
        with mock.patch.object(
            os,
            "statvfs",
            return_value=os.statvfs_result(
                (
                    statistics.f_bsize,
                    statistics.f_frsize,
                    statistics.f_blocks,
                    0,
                    0,
                    statistics.f_files,
                    0,
                    0,
                    statistics.f_flag,
                    statistics.f_namemax,
                )
            ),
        ):
            reason = exhausted_filesystem((directory,))
        self.assertIsNotNone(reason)
        self.assertIn(os.fspath(directory), reason)
        self.assertIn(str(MINIMUM_FREE_BYTES), reason)

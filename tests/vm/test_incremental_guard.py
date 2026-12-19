#!/usr/bin/env python3

from __future__ import annotations

from contextlib import ExitStack
import fcntl
import itertools
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock



ROOT = Path(__file__).resolve().parents[2]
GUARD = ROOT / "scripts/incremental_guard.py"
sys.path.insert(0, str(ROOT / "scripts"))
import incremental_guard  # noqa: E402
from process_scope import descendant_scope, subreaper  # noqa: E402
import atomic_file
from directory_watch import wait_until


# A hang guard for one short guarded command, sized for a loaded gate host;
# every wait below ends as soon as the observed process does.
GUARDED_COMMAND_SECONDS = 120.0


class IncrementalGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.lifetime = ExitStack()
        self.addCleanup(self.lifetime.close)
        self.root = Path(self.lifetime.enter_context(tempfile.TemporaryDirectory()))
        self.lifetime.enter_context(subreaper())
        self.lifetime.enter_context(descendant_scope())
        self.target = self.root / "target"
        self.incremental = self.target / "debug/incremental"
        self.owners = self.target / incremental_guard.OWNERS_LEAF
        self.observed = self.root / "observed.json"

    def crate(self, name: str, *, interrupted: bool) -> Path:
        crate = self.incremental / name
        finished = crate / "s-hmenlyaton-1tdjewx-8ve8bo98p3uixbydhwz7dxsaz"
        finished.mkdir(parents=True)
        atomic_file.write_bytes(finished / "query-cache.bin", b"finished session")
        (crate / "s-hmenlyaton-1tdjewx.lock").touch()
        if interrupted:
            (crate / "s-hmenph63o7-10fmi8u-working").mkdir()
            atomic_file.write_bytes(crate / "s-hmenph63o7-10fmi8u-working/dep-graph.part.bin", b"x")
            (crate / "s-hmenph63o7-10fmi8u.lock").touch()
        return crate

    def observer(self, *, exit_status: int = 0) -> list[str]:
        source = (
            "import json, os, sys\n"
            f"target = {os.fspath(self.target)!r}\n"
            "incremental = os.path.join(target, 'debug', 'incremental')\n"
            "owners = os.path.join(target, 'seeddesk-incremental-owners')\n"
            "state = {\n"
            "    'crates': sorted(os.listdir(incremental)) if os.path.isdir(incremental) else None,\n"
            "    'markers': sorted(n for n in os.listdir(owners) if n.endswith('.owner.json')),\n"
            "    'incremental_variable': os.environ.get('CARGO_INCREMENTAL'),\n"
            "}\n"
            f"observed = {os.fspath(self.observed)!r}\n"
            "staged = observed + '.partial'\n"
            "with open(staged, 'w') as stream:\n"
            "    stream.write(json.dumps(state))\n"
            "os.replace(staged, observed)\n"
            f"sys.exit({exit_status})\n"
        )
        return [sys.executable, "-c", source]

    def guard(self, command: list[str], **keywords) -> subprocess.Popen:
        return subprocess.Popen(
            [
                sys.executable, "-B", os.fspath(GUARD),
                "--target-directory", os.fspath(self.target),
                "--profile-directory", "debug",
                "--", *command,
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
            **keywords,
        )

    def finish(self, process: subprocess.Popen) -> tuple[int, str]:
        try:
            _, error = process.communicate(timeout=GUARDED_COMMAND_SECONDS)
        except BaseException:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        return process.returncode, error

    def markers(self) -> list[str]:
        if not self.owners.is_dir():
            return []
        return sorted(
            path.name
            for path in self.owners.iterdir()
            if path.name.endswith(incremental_guard.MARKER_SUFFIX)
        )

    def killed_run(self) -> None:
        """A guarded run whose whole process group dies, as a gate reaps it."""
        status, error = self.finish(
            self.guard(
                [sys.executable, "-c", "import os, signal; os.killpg(os.getpgrp(), signal.SIGKILL)"]
            )
        )
        self.assertEqual(status, -signal.SIGKILL, error)
        self.assertEqual(len(self.markers()), 1)

    def test_a_run_that_returns_on_its_own_leaves_no_marker_whatever_its_status(self) -> None:
        for exit_status in (0, 3):
            with self.subTest(exit_status=exit_status):
                status, error = self.finish(self.guard(self.observer(exit_status=exit_status)))
                self.assertEqual(status, exit_status, error)
                observed = json.loads(self.observed.read_text())
                self.assertEqual(len(observed["markers"]), 1)
                self.assertIsNone(observed["incremental_variable"])
                self.assertEqual(self.markers(), [])

    def test_a_command_killed_by_a_signal_keeps_its_marker(self) -> None:
        status, error = self.finish(
            self.guard([sys.executable, "-c", "import os, signal; os.kill(os.getpid(), signal.SIGKILL)"])
        )
        self.assertEqual(status, 128 + signal.SIGKILL, error)
        self.assertEqual(len(self.markers()), 1)

    def test_after_a_killed_run_only_crates_left_mid_session_are_removed(self) -> None:
        self.crate("finished-0aykhz475on1g", interrupted=False)
        self.crate("interrupted-1zfuhszysuqpo", interrupted=True)
        self.killed_run()
        status, error = self.finish(self.guard(self.observer()))
        self.assertEqual(status, 0, error)
        observed = json.loads(self.observed.read_text())
        self.assertEqual(observed["crates"], ["finished-0aykhz475on1g"])
        self.assertEqual(len(observed["markers"]), 1)
        self.assertIn("interrupted-1zfuhszysuqpo", error)
        self.assertEqual(self.markers(), [])
        self.assertEqual(list((self.owners / incremental_guard.TRASH_LEAF).iterdir()), [])
        self.assertEqual(
            (self.incremental / "finished-0aykhz475on1g/s-hmenlyaton-1tdjewx-8ve8bo98p3uixbydhwz7dxsaz"
             "/query-cache.bin").read_bytes(),
            b"finished session",
        )

    def test_without_a_killed_run_even_debris_is_left_to_rustc(self) -> None:
        self.crate("interrupted-1zfuhszysuqpo", interrupted=True)
        status, error = self.finish(self.guard(self.observer()))
        self.assertEqual(status, 0, error)
        self.assertEqual(
            json.loads(self.observed.read_text())["crates"], ["interrupted-1zfuhszysuqpo"]
        )

    def test_a_live_owner_is_never_repaired(self) -> None:
        self.crate("interrupted-1zfuhszysuqpo", interrupted=True)
        self.owners.mkdir(parents=True)
        live = incremental_guard.write_marker(self.owners, "debug")
        status, error = self.finish(self.guard(self.observer()))
        self.assertEqual(status, 0, error)
        self.assertEqual(
            json.loads(self.observed.read_text())["crates"], ["interrupted-1zfuhszysuqpo"]
        )
        self.assertEqual(self.markers(), [live.name])

    def test_an_unreadable_marker_or_layout_takes_the_whole_directory(self) -> None:
        self.crate("finished-0aykhz475on1g", interrupted=False)
        atomic_file.write_bytes(self.incremental / "not-a-crate", b"rustc keeps only directories here")
        self.owners.mkdir(parents=True)
        atomic_file.write_bytes(self.owners / f"{'0' * 32}{incremental_guard.MARKER_SUFFIX}", b"{")
        status, error = self.finish(self.guard(self.observer()))
        self.assertEqual(status, 0, error)
        self.assertIsNone(json.loads(self.observed.read_text())["crates"])
        self.assertIn("all of incremental", error)
        self.assertEqual(self.markers(), [])

    def test_a_pending_marker_whose_writer_died_is_removed(self) -> None:
        self.crate("interrupted-1zfuhszysuqpo", interrupted=True)
        writer = subprocess.run([sys.executable, "-c", "import os; print(os.getpid())"],
                                capture_output=True, text=True, check=True)
        dead = int(writer.stdout)
        self.owners.mkdir(parents=True)
        pending = self.owners / f"{incremental_guard.PENDING_PREFIX}{dead}-1-{'0' * 32}"
        atomic_file.write_bytes(pending, b"")
        status, error = self.finish(self.guard(self.observer()))
        self.assertEqual(status, 0, error)
        self.assertFalse(pending.exists())
        # A writer that never finished its marker never started Cargo.
        self.assertEqual(
            json.loads(self.observed.read_text())["crates"], ["interrupted-1zfuhszysuqpo"]
        )

    def test_a_repair_is_waited_for_by_its_message_however_real_time_runs(self) -> None:
        """Guards against wall-clock wait flakiness: advancing the fake clock by 1 hour per read
        proves the repair wait is driven by the guard's stderr message rather than a 120s real-time
        loop.
        """

        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with mock.patch.object(sys.modules[__name__], "time", Clock()):
            self.test_a_repair_waits_for_cargo_and_says_why()

    def test_a_repair_waits_for_cargo_and_says_why(self) -> None:
        self.crate("interrupted-1zfuhszysuqpo", interrupted=True)
        self.killed_run()
        cargo_lock = os.open(self.target / "debug/.cargo-lock", os.O_RDWR | os.O_CREAT, 0o644)
        self.addCleanup(os.close, cargo_lock)
        # Current Cargo holds the build directory's legacy lock shared.
        fcntl.flock(cargo_lock, fcntl.LOCK_SH)
        process = self.guard(self.observer())
        waiting = ""
        while "Waiting for Cargo's lock" not in waiting:
            line = process.stderr.readline()
            self.assertTrue(line, "the guard ended without waiting for Cargo: " + waiting)
            waiting += line
        self.assertIn("purpose=acceptance_build_lane_cleanup", waiting)
        self.assertIn("Cargo publishes none", waiting)
        self.assertTrue((self.incremental / "interrupted-1zfuhszysuqpo").is_dir())
        self.assertFalse(self.observed.exists())
        fcntl.flock(cargo_lock, fcntl.LOCK_UN)
        status, error = self.finish(process)
        self.assertEqual(status, 0, waiting + error)
        self.assertEqual(json.loads(self.observed.read_text())["crates"], [])
        self.assertEqual((self.owners / "debug.repair-lock.json").read_bytes(), b"")

    def test_a_cancelled_guard_stops_cargo_and_keeps_its_marker(self) -> None:
        started = self.root / "started"
        process = self.guard([
            sys.executable, "-c",
            f"import pathlib, signal; pathlib.Path({os.fspath(started)!r}).touch(); signal.pause()",
        ])

        def running():
            self.assertIsNone(process.poll())
            return started.exists()

        wait_until(running, seconds=GUARDED_COMMAND_SECONDS, what="the guarded command starting",
                   watching=(started.parent,), exits=(process.pid,))
        process.send_signal(signal.SIGTERM)
        status, error = self.finish(process)
        self.assertEqual(status, 128 + signal.SIGTERM, error)
        self.assertEqual(len(self.markers()), 1)

    def test_an_inherited_descriptor_reaches_the_command(self) -> None:
        read_end, write_end = os.pipe()
        self.addCleanup(os.close, read_end)
        os.write(write_end, b"inherited through the guard")
        os.close(write_end)
        reader = [
            sys.executable, "-c",
            f"import sys; sys.stdout.write(open('/proc/self/fd/{read_end}').read())",
        ]
        process = self.guard(reader, pass_fds=(read_end,))
        try:
            output, error = process.communicate(timeout=GUARDED_COMMAND_SECONDS)
        except BaseException:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        self.assertEqual(process.returncode, 0, error)
        self.assertEqual(output, "inherited through the guard")

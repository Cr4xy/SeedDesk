"""Namespace-independent supervisor liveness, using real kernel listeners."""
from __future__ import annotations

import argparse
import contextlib
import io
import os
from pathlib import Path
import socket
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file
import flake_hunt


class SupervisorNamespaceTests(unittest.TestCase):
    def test_live_listener_survives_an_unresolvable_host_pid(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / ("long-repository-location-" * 6)
            directory.mkdir()
            atomic_file.write_text(directory / flake_hunt.PID_FILE, "99999999")
            endpoint = directory / flake_hunt.LIVE_SOCKET
            with flake_hunt.live_socket_address(directory) as address, socket.socket(socket.AF_UNIX) as listener:
                listener.bind(address)
                listener.listen(1)
                with mock.patch.object(flake_hunt.os, "kill", side_effect=ProcessLookupError) as kill:
                    # Fill the backlog too; a busy live listener stays alive.
                    for _ in range(5):
                        self.assertTrue(flake_hunt.supervisor_alive(directory))
                    kill.assert_not_called()
            self.assertFalse(flake_hunt.supervisor_alive(directory), "a stale socket path is not a live supervisor")

    def test_duplicate_start_preserves_the_live_hunts_state(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            previous = home / "hunts/previous"
            previous.mkdir(parents=True)
            (home / "current").symlink_to(Path("hunts/previous"))
            options = previous / flake_hunt.OPTIONS_FILE
            atomic_file.write_text(options, "unchanged")
            arguments = argparse.Namespace(home=home, select=[], branch="main", session="fixture")
            with flake_hunt.live_socket_address(previous) as address, socket.socket(socket.AF_UNIX) as listener:
                listener.bind(address)
                listener.listen(1)
                with mock.patch.object(flake_hunt, "is_hunt_worktree", return_value=True), mock.patch.object(flake_hunt, "home_argument", return_value=home), contextlib.redirect_stderr(io.StringIO()):
                    self.assertIsNone(flake_hunt.prepare_start(arguments))
            self.assertEqual((home / "current").resolve(), previous)
            self.assertEqual(options.read_text(), "unchanged")
            self.assertEqual(list((home / "hunts").iterdir()), [previous])

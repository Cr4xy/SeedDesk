"""Guards `scripts/answer_timeout_check.py` (enforced by `make tree-check`): local peers signal
absence via close/exit, whereas short wall-clock timeouts fail under load (e.g. a 1s slice killing
an exchange while writing its journal on a busy disk).
"""

from __future__ import annotations

import unittest

from tree_check_test_support import (
    ExistingCheckContractMixin, ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin,
)
import answer_timeout_check  # noqa: E402
from answer_timeout_check import MARKER, MINIMUM_SECONDS  # noqa: E402


class TheCheckerFindsShortAnswerTimeouts(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin,
    ExistingCheckContractMixin, unittest.TestCase
):
    check_module = answer_timeout_check
    default_path = "scripts/t.py"
    scanned_cases = [(
        ["scripts/a.py", "tools/fresh-install/b.py", "tools/fresh-install/test_b.py",
         "tests/vm/test_c.py", "scripts/answer_timeout_check.py", "src/d.rs"],
        ["scripts/a.py", "tools/fresh-install/b.py"],
    )]
    unreadable_samples = (b"def f(:\n    c.settimeout(1)\n",)
    existing_path = "scripts/t.py"
    existing_entry = "scripts/t.py::Client.ask"
    existing_offending_source = """
        class Client:
            def ask(self, connection):
                connection.settimeout(2)
        """
    existing_repaired_source = f"""
        class Client:
            def ask(self, connection):
                # {MARKER} display only
                connection.settimeout(2)
        """
    existing_gone_message = "remove the entries of files that are gone from EXISTING (scripts/answer_timeout_check.py)"
    repo_failure_message = (
        "wait for a local peer's answer until its connection's end or its process's end, "
        f"keep a bound of at least {MINIMUM_SECONDS} s only as a stall detector, or say why wall time "
        f"may decide with `{MARKER} <reason>` (scripts/answer_timeout_check.py)"
    )

    def test_a_short_timeout_on_an_answer_is_refused(self):
        # The retained executor's exchange as it was: one second for the original's reply.
        self.assertEqual(self.found("""
            SLICE = 1
            HALF = SLICE / 2
            def dispatch_once(connection):
                connection.settimeout(1)
                return receive_packet(connection)
            class Gate:
                def serve(self, connection):
                    connection.settimeout(SLICE)
                def poll(self, listener):
                    listener.settimeout(0.1)
                def quick(self, connection):
                    connection.settimeout(HALF * 2 + 0.5)
            """), ["dispatch_once", "Gate.serve", "Gate.poll", "Gate.quick"])

    def test_a_generous_bound_no_bound_or_non_blocking_is_accepted(self):
        self.assertEqual(self.found(f"""
            STALL = 120
            def exchange(connection, seconds):
                connection.settimeout(STALL)
                connection.settimeout({MINIMUM_SECONDS})
                connection.settimeout(60 * 60)
                connection.settimeout(None)
                connection.settimeout(0)
                connection.settimeout(seconds)
                connection.settimeout(self.timeout)
            """), [])

    def test_an_explained_timeout_is_accepted_and_the_reason_is_required(self):
        self.assertEqual(self.found(f"""
            def remote(connection):
                # {MARKER} a remote machine that vanishes sends no end
                connection.settimeout(10)
            def accepting(listener):  # {MARKER} how often the loop looks at its stop, not an answer
                listener.settimeout(0.1)
            """), [])
        self.assertEqual(self.found(f"""
            def remote(connection):
                # {MARKER}
                connection.settimeout(10)
            """), ["remote"])

    def test_a_constant_bound_twice_is_not_judged(self):
        # A name assigned twice could be either value: not judged, as an argument is not.
        self.assertEqual(self.found("""
            BOUND = 1
            BOUND = 120
            def f(connection):
                connection.settimeout(BOUND)
            """), [])

    def test_the_retained_executor_needs_no_exception(self):
        listed = {entry.split("::", 1)[0] for entry in answer_timeout_check.EXISTING}
        self.assertNotIn("scripts/scheduler_retained_executor.py", listed)

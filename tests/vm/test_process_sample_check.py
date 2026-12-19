"""
Regression guard for vm-desktop-application-shortcuts ("the live producer lost its retained owning
shell"): sampling producer and shell in two guest calls raced under load when both exited in
between.
make tree-check (scripts/process_sample_check.py) rejects a second guest process sample in one
function unless justified.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import process_sample_check as check  # noqa: E402

PATH = "tests/vm/vm_acceptance/fixture.py"


def _again(line: int, function: str, first: int, text: str) -> str:
    return f"{PATH}:{line}: {function} samples guest processes again after line {first}: {text}"


class AVerdictComesFromOneSample(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = check
    default_path = PATH
    split_finding = False
    repo_require_nonempty = True
    scanned_cases = [(
        ["tests/vm/vm_acceptance/owned_process.py", "tests/vm/vm_acceptance/fixtures/printing.py",
         "tests/vm/test_owned_process.py", "tools/fresh-install/fresh_install.py",
         "scripts/test_jobs.py", "tests/vm/vm_acceptance/tjm.json"],
        ["tests/vm/vm_acceptance/owned_process.py", "tests/vm/vm_acceptance/fixtures/printing.py"],
    )]
    unreadable_samples = (b"def judge(:\n    _process_status(guest)\n",)
    unreadable_prefix = f"{PATH}: cannot be read ("

    def test_the_met_status_is_refused(self):
        # OwnedProcessSource._status before its repair: the producer, then its shell, in two guest calls.
        self.assertEqual(self.found('''
            def _status(self, deadline):
                value = self.process_owner
                current = _process_status(self.guest, ProcessIdentity(value.pid, value.start_ticks),
                                          self.owner.process, deadline)
                if current["status"] == "live":
                    parent = _process_status(self.guest, ProcessIdentity(value.parent_pid, value.parent_start_ticks),
                                             self.owner.process, deadline)
                    if current.get("parent_pid") != value.parent_pid or parent["status"] != "live":
                        raise StaleObservation("the live producer lost its retained owning shell")
                return current["status"]
        '''), [_again(7, "_status", 4, "parent = _process_status(self.guest, "
                      "ProcessIdentity(value.parent_pid, value.parent_start_ticks),")])

    def test_the_met_owner_wait_is_refused(self):
        # OwnedProcessSource.await_owner before its repair: the shell, then the producer.
        self.assertEqual(self.found('''
            def await_owner(self, deadline):
                while True:
                    value = self.read_owner(deadline)
                    if value is not None:
                        parent_state = _process_status(self.guest, parent, self.owner.process, deadline)
                        child_state = _process_status(self.guest, child, self.owner.process, deadline)
                        return value
        '''), [_again(7, "await_owner", 6,
                      "child_state = _process_status(self.guest, child, self.owner.process, deadline)")])

    def test_every_further_sample_and_every_sampler_counts(self):
        self.assertEqual(self.found('''
            def judge(self, deadline):
                first = self.source._producer_status(guest, value, owner, deadline)
                second = native_process_status(guest, (leader,), deadline=deadline)
                third = process_status(guest, child, owner, deadline=deadline)
        '''), [_again(4, "judge", 3, "second = native_process_status(guest, (leader,), deadline=deadline)"),
               _again(5, "judge", 3, "third = process_status(guest, child, owner, deadline=deadline)")])

    def test_a_command_built_from_a_guest_program_is_a_sample(self):
        self.assertEqual(self.found('''
            def judge(guest, request):
                guest.ssh("python3 -c " + shlex.quote(PORTAL_PROCESS_OWNERSHIP) + " " + request)
                guest.ssh("python3 -c " + shlex.quote(native_processes.NATIVE_PROCESS_BATCH) + " " + request)
        '''), [_again(4, "judge", 3, 'guest.ssh("python3 -c " + shlex.quote(native_processes.NATIVE_PROCESS_BATCH) '
                                     '+ " " + request)')])

    def test_one_call_for_several_processes_is_accepted(self):
        # The repaired shape: one helper reply names the producer and its parent; one batch samples many births.
        self.assertEqual(self.found('''
            from .portal_source import PORTAL_PROCESS_OWNERSHIP

            PROGRAM = "unrelated"

            def _process_status(guest, process, owner, deadline):
                return guest.ssh("python3 -c " + shlex.quote(PORTAL_PROCESS_OWNERSHIP) + " " + request(process))

            def _producer_status(guest, value, owner, deadline):
                state = _process_status(guest, ProcessIdentity(value.pid, value.start_ticks), owner, deadline)
                return state["status"], state.get("parent_pid") == value.parent_pid

            def retire(self, deadline):
                while not self.done:
                    statuses = native_process_status(self.guest, self.births, deadline=deadline)
                    self.done = all(status.state == "gone" for status in statuses)
        '''), [])

    def test_each_function_answers_for_its_own_samples(self):
        self.assertEqual(self.found('''
            def outer(guest, deadline):
                first = _process_status(guest, a, owner, deadline)

                def inner():
                    return _process_status(guest, b, owner, deadline)

                look = lambda: _process_status(guest, c, owner, deadline)
                return first, inner, look

            class Source:
                def status(self, deadline):
                    return _producer_status(self.guest, self.value, self.owner, deadline)

                def exited(self, deadline):
                    return _process_status(self.guest, self.value, self.owner, deadline)
        '''), [])

    def test_a_reason_given_where_the_sample_stands_exempts_it(self):
        self.assertEqual(self.found('''
            def cleanup(guest, deadline):
                _process_status(guest, child, owner, deadline, terminate=True)
                # process sample: exempt the end is proved after the signal; no verdict pairs the two.
                return _process_status(guest, child, owner, deadline)

            def judge(guest, deadline):
                _process_status(guest, a, owner, deadline)
                _process_status(guest, b, owner, deadline)  # process sample: exempt independent processes
        '''), [])

    def test_a_mark_without_a_reason_or_away_from_the_sample_exempts_nothing(self):
        self.assertEqual(self.found('''
            def judge(guest, deadline):
                # process sample: exempt the two are independent
                _process_status(guest, a, owner, deadline)
                _process_status(guest, b, owner, deadline)  # process sample: exempt
        '''), [_again(5, "judge", 4, "_process_status(guest, b, owner, deadline)  # process sample: exempt")])

    def test_a_reference_that_is_no_call_or_command_is_no_sample(self):
        self.assertEqual(self.found('''
            def plan(self, deadline):
                """Two _process_status calls would race; PORTAL_PROCESS_OWNERSHIP answers both."""
                handler = _process_status
                record.process_status = "live"
                return handler, record.process_status
        '''), [])


if __name__ == "__main__":
    unittest.main()

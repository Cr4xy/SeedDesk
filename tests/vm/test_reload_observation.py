"""Delayed and foreign-result controls for the installed reload's readers."""
import json
import os
from pathlib import Path
import select
import subprocess
from types import SimpleNamespace
import unittest
from unittest import mock

from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance import focused_desktop_fixture_backend as fixture_backend
from vm_acceptance.operation import Deadline, ObservationAuthority
from vm_acceptance.reload_observation import (
    Activation,
    ApplicationExit,
    canonical_refused,
    explorer_filter,
    wait_for_activation,
)
from vm_acceptance.process_retirement import process_retired
from vm_acceptance.terminal_command import CommandCompletion, ShellIdentity


def event(**fields):
    return json.dumps({"fields": fields}, separators=(",", ":"))


class ReloadObservationTests(unittest.TestCase):
    def setUp(self):
        self.authority = ObservationAuthority()
        self.instance = ApplicationInstance("file-explorer", "broker-a", 17,
            ProcessIdentity(105, 231), 45, self.authority.capture(),
            client_process=ProcessIdentity(108, 236))
        self.exit = dict(event="application_process_exited", application_id="file-explorer",
                         pid=105, start_ticks=231, launch_serial=17, exit_code=0)
        self.activation = Activation("a" * 64, "550e8400-e29b-41d4-a716-446655440000", "build-a")
        self.commit = dict(event="desktop_generation_activated", initial=False,
            old_pid=51, new_pid=93, candidate_id=self.activation.candidate,
            activation_token=self.activation.token, new_build_id=self.activation.build)

    def test_only_exact_controller_reply_can_name_the_transaction(self):
        value = dict(status="activated", candidate_id=self.activation.candidate,
                     activation_token=self.activation.token, build_id=self.activation.build)
        self.assertEqual(Activation.parse(value, self.activation.candidate), self.activation)
        for key, wrong in (("status", "rejected"), ("candidate_id", "b" * 64),
                           ("activation_token", ""), ("build_id", None)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                Activation.parse({**value, key: wrong}, self.activation.candidate)

    def test_delayed_exact_commit_ignores_old_and_foreign_activation(self):
        old = ProcessIdentity(51, 222)
        historical = event(**self.commit)
        foreign = event(**{**self.commit, "activation_token": "other"})
        self.assertIsNone(self.activation.committed(historical, historical + "\n" + foreign, old))
        self.assertEqual(self.activation.committed("", foreign + "\n" + historical, old), 93)

    def test_exact_commit_refuses_inconsistent_and_repeated_worker_results(self):
        for update in ({"old_pid": 52}, {"new_pid": 51}, {"new_pid": True},
                       {"initial": True}, {"new_build_id": "other"}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                self.activation.committed("", event(**{**self.commit, **update}), ProcessIdentity(51, 222))
        record = event(**self.commit)
        with self.assertRaises(ValueError):
            self.activation.committed("", record + "\n" + record, ProcessIdentity(51, 222))

    def test_activation_wait_ignores_delayed_duplicates_and_waits_for_the_app_commit(self):
        from vm_acceptance import journal
        record = {**self.commit, "repository_only": True}
        current = event(**record)
        # A previous invocation may have activated this same candidate. Its
        # retained event and a delayed full-reload duplicate cannot complete
        # the new app transaction; its token and repository flag must arrive.
        before = current
        delayed = before + "\n" + event(event="desktop_generation_activated")
        delayed += "\n" + event(**{**record, "candidate_id": "b" * 64})
        wrong_token = delayed + "\n" + event(**{**record, "activation_token": "other"})
        wrong_kind = wrong_token + "\n" + event(**{**record, "repository_only": False})
        complete = wrong_kind + "\n" + current
        frames = iter([delayed, wrong_token, wrong_kind, complete])
        seen, now = [], [0.0]
        def read(_command):
            value = next(frames)
            seen.append(value)
            return SimpleNamespace(stdout=value)
        def advance(seconds):
            now[0] += seconds
        clock = SimpleNamespace(monotonic=lambda: now[0], sleep=advance)
        guest = SimpleNamespace(ssh=read)
        with mock.patch.object(journal, "SYSTEM_CLOCK", clock):
            result, matched = wait_for_activation(
                guest, before, 15, candidate=self.activation.candidate,
                token=self.activation.token, repository_only=True,
            )
        self.assertTrue(matched)
        self.assertEqual(result, complete)
        self.assertEqual(seen, [delayed, wrong_token, wrong_kind, complete])

    def test_worker_activation_wait_ignores_another_candidates_delayed_record(self):
        from vm_acceptance import journal
        delayed = event(**{**self.commit, "candidate_id": "b" * 64})
        complete = delayed + "\n" + event(**self.commit)
        frames = iter([delayed, complete])
        now = [0.0]
        def advance(seconds):
            now[0] += seconds
        clock = SimpleNamespace(monotonic=lambda: now[0], sleep=advance)
        guest = SimpleNamespace(ssh=lambda _: SimpleNamespace(stdout=next(frames)))
        with mock.patch.object(journal, "SYSTEM_CLOCK", clock):
            result, matched = wait_for_activation(
                guest, "", 15, candidate=self.activation.candidate,
            )
        self.assertTrue(matched)
        self.assertEqual(result, complete)

    def test_only_new_canonical_refusal_of_original_worker_completes(self):
        worker = ProcessIdentity(93, 400)
        fields = dict(event="desktop_reload_failed", active_pid=93, target="Canonical", error="digest mismatch")
        historical = event(**fields)
        self.assertFalse(canonical_refused(historical, historical, worker))
        for changes in ({"active_pid": 94}, {"active_pid": "93"}, {"target": "Preview"}, {"error": ""}):
            self.assertFalse(canonical_refused("", event(**{**fields, **changes}), worker))
        self.assertTrue(canonical_refused("", historical, worker))

    def test_delayed_exit_rejects_same_app_other_launch_and_reused_pid(self):
        observed = ApplicationExit(self.instance, "")
        for key, wrong in (("pid", 106), ("start_ticks", 232), ("launch_serial", 18),
                           ("application_id", "seedterm"), ("launch_serial", "17")):
            self.assertFalse(observed.normal_exit(event(**{**self.exit, key: wrong})))
        self.assertTrue(observed.normal_exit(event(**self.exit)))

    def test_historical_exit_cannot_complete_the_original_close(self):
        old = event(**self.exit)
        self.assertFalse(ApplicationExit(self.instance, old).normal_exit(old))

    def test_original_failure_is_sticky_across_later_success_and_history_loss(self):
        observed = ApplicationExit(self.instance, "")
        with self.assertRaises(RuntimeError):
            observed.normal_exit(event(**{**self.exit, "event": "application_process_failed", "exit_code": 7}))
        for later in ("", event(**self.exit)):
            with self.assertRaises(RuntimeError):
                observed.normal_exit(later)

    def test_success_requires_actual_integer_zero_and_all_identity_fields(self):
        for status in (None, False, "0", 1):
            with self.subTest(status=status), self.assertRaises(RuntimeError):
                ApplicationExit(self.instance, "").normal_exit(event(**{**self.exit, "exit_code": status}))
        for key in ("pid", "start_ticks", "launch_serial"):
            incomplete = {k: v for k, v in self.exit.items() if k != key}
            self.assertFalse(ApplicationExit(self.instance, "").normal_exit(event(**incomplete)))

    def test_empty_malformed_or_unrelated_status_never_proves_refusal(self):
        shell, nonce = ShellIdentity(30, 240, 12), "b" * 32
        for text in ("", "\n", "garbage", "3", f"{nonce} 30 240 12 nope 5",
                     f"{nonce} 30 240 12 -1 5", f"{nonce} 30 240 12 256 5",
                     f"{nonce} 30 241 12 3 5", f"{'c' * 32} 30 240 12 3 5"):
            with self.subTest(text=text):
                self.assertIsNone(CommandCompletion.parse(text, nonce, shell))
        self.assertEqual(CommandCompletion.parse(f"{nonce} 30 240 12 0 5", nonce, shell).status, 0)
        self.assertEqual(CommandCompletion.parse(f"{nonce} 30 240 12 3 5\n", nonce, shell).status, 3)

    def inventory(self, text, **source):
        return {"session_id": "broker-a", "sources": [{"application_id": "file-explorer",
            "window": 45, "status": "complete", "build_id": "fixture-build", **source,
            "nodes": [{"role": "text-field", "control_id": "browser-filter", "label": "Filter",
                       "value": {"kind": "text", "complete": True, "text": text}}]}]}

    def test_filter_consumption_waits_for_actual_text_and_complete_exact_provider(self):
        self.assertEqual(explorer_filter(self.instance, self.inventory("")), "")
        self.assertIsNone(explorer_filter(self.instance, self.inventory("a", status="partial")))
        self.assertIsNone(explorer_filter(self.instance, self.inventory("a", window=46)))
        self.assertEqual(explorer_filter(self.instance, self.inventory("a")), "a")

    def test_filter_refuses_changed_session_and_incomplete_value(self):
        value = self.inventory("a")
        with self.assertRaises(RuntimeError):
            explorer_filter(self.instance, {**value, "session_id": "another"})
        value["sources"][0]["nodes"][0]["value"]["complete"] = False
        with self.assertRaises(ValueError):
            explorer_filter(self.instance, value)

    def test_retirement_waits_for_actual_reaping_and_rejects_pid_reuse(self):
        class Guest:
            @staticmethod
            def ssh(command):
                return subprocess.run(command, shell=True, capture_output=True, text=True,
                                      check=True, timeout=10)
        child = subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        def cleanup():
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)
            if not child.stdin.closed:
                child.stdin.close()
        self.addCleanup(cleanup)
        ticks = int(Path(f"/proc/{child.pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
        original = ProcessIdentity(child.pid, ticks)
        self.assertFalse(process_retired(Guest(), original))
        self.assertTrue(process_retired(Guest(), ProcessIdentity(child.pid, ticks + 1)))
        pidfd = os.pidfd_open(child.pid)
        self.addCleanup(os.close, pidfd)
        child.stdin.close()
        poll = select.poll()
        poll.register(pidfd, select.POLLIN)
        self.assertTrue(poll.poll(10000), "the finite child did not exit")
        self.assertFalse(process_retired(Guest(), original), "a zombie is not reaped")
        self.assertEqual(child.wait(timeout=10), 0)
        self.assertTrue(process_retired(Guest(), original))

    def test_failed_call_cleanup_leaves_an_independent_opportunity_for_capture(self):
        now, seen = [0.0], []
        clock = SimpleNamespace(monotonic=lambda: now[0])
        guest = SimpleNamespace(observation_authority=ObservationAuthority())
        backend = fixture_backend.GuestFocusedDesktopFixtures(guest, None, None, None, None)
        def terminate(deadline):
            seen.append(("call", deadline.expires))
            now[0] = deadline.expires
            raise TimeoutError("call did not retire")
        def capture(*, deadline):
            seen.append(("capture", deadline.expires))
            deadline.check("capture still has its own opportunity")
        backend.scratch.update(reload_call_owner=SimpleNamespace(terminate=terminate),
                               screencast_owner=SimpleNamespace(retire=capture), terminal=object())
        with self.assertRaisesRegex(TimeoutError, "call did not retire"):
            backend.retire_dependents(deadline=Deadline(10, clock))
        self.assertEqual(seen, [("call", 5), ("capture", 10)])

    def test_child_cleanup_requires_exact_birth_reaping_and_preserves_borrowed_terminal(self):
        guest = SimpleNamespace(observation_authority=ObservationAuthority())
        backend = fixture_backend.GuestFocusedDesktopFixtures(guest, None, None, None, None)
        child = SimpleNamespace(pid=71, start_ticks=234)
        owner, terminal = mock.Mock(process_owner=child), mock.Mock()
        backend.scratch.update(reload_call_owner=owner, terminal=terminal)
        with mock.patch.object(fixture_backend, "process_retired", return_value=True) as retired:
            backend.retire_dependents(deadline=Deadline.after(10, dilate=False))
        owner.terminate.assert_called_once()
        retired.assert_called_once_with(guest, ProcessIdentity(71, 234))
        self.assertEqual(terminal.mock_calls, [])

    def test_every_independent_cleanup_failure_is_retained(self):
        guest = SimpleNamespace(observation_authority=ObservationAuthority())
        backend = fixture_backend.GuestFocusedDesktopFixtures(guest, None, None, None, None)
        first = RuntimeError("first cleanup")
        call, capture = mock.Mock(), mock.Mock()
        call.terminate.side_effect = first
        capture.retire.side_effect = RuntimeError("second cleanup")
        backend.scratch.update(reload_call_owner=call, screencast_owner=capture)
        with self.assertRaises(RuntimeError) as failure:
            backend.retire_dependents(deadline=Deadline.after(10, dilate=False))
        self.assertIs(failure.exception, first)
        self.assertTrue(any("second cleanup" in note for note in first.__notes__))
        capture.retire.assert_called_once()

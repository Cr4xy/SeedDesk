"""Reload recovery observes a terminal refusal before any repeated input."""
import json
from types import SimpleNamespace
import unittest
from unittest import mock

from vm_acceptance import journal, sshfs_experiments
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired
from vm_acceptance.sshfs_fixtures import ReloadGeneration, SshfsExperiment, SshfsReload


SYNC_REFUSAL = 'sync generation entry "merge-manager" exceeded the generation snapshot deadline'


class ReloadGuest:
    def __init__(self, outcomes, history=()):
        self.observation_authority = ObservationAuthority()
        self.outcomes = outcomes
        self.events = list(history)
        self.commands = []
        self.presses = 0
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds

    def press(self, chord):
        assert chord == "meta_l-w"
        self.events.extend(self.outcomes[min(self.presses, len(self.outcomes) - 1)])
        self.presses += 1
        self.now += 0.25

    def ssh(self, command):
        self.commands.append(command)
        text = ""
        if "journalctl" in command:
            text = "\n".join(json.dumps({"fields": fields}, separators=(",", ":")) for fields in self.events)
        elif command == "cat /var/lib/seeddesk/staged/canonical":
            text = "candidate\n"
        return SimpleNamespace(stdout=text, stderr="", returncode=0)


def failed(error):
    return {"event": "desktop_reload_failed", "error": error}


ACTIVATED = {"event": "desktop_generation_activated", "initial": False}


class SshfsReloadContracts(unittest.TestCase):
    def run_reload(self, guest, outcome=SshfsReload.ACCEPT):
        backend = SimpleNamespace(require_session=mock.Mock(), reload_candidate=mock.Mock(
            return_value=("/fixture/desktop", "--app fixture=/fixture/app")))
        binding = sshfs_experiments.bind_sshfs_experiments(guest, backend)[SshfsExperiment.RELOAD_GENERATION]
        deadline = Deadline.after(2, dilate=False, clock=guest)
        with mock.patch.object(sshfs_experiments, "press_key", lambda g, chord: g.press(chord)), \
                mock.patch.object(journal, "SYSTEM_CLOCK", guest):
            binding.handler(ReloadGeneration(object(), outcome), deadline=deadline)
        backend.reload_candidate.assert_called_once()

    def test_a_sync_refusal_retries_the_same_candidate_and_ignores_old_events(self):
        guest = ReloadGuest([[failed(SYNC_REFUSAL)], [ACTIVATED]], history=[
            ACTIVATED, failed("old unrelated failure"), failed(SYNC_REFUSAL)])
        self.run_reload(guest)
        self.assertEqual(guest.presses, 2)
        self.assertEqual(sum("seeddeskctl stage" in command for command in guest.commands), 1)

    def test_a_snapshot_refusal_does_not_prove_the_corrupted_candidate_was_rejected(self):
        guest = ReloadGuest([[failed(SYNC_REFUSAL)], [failed("generation candidate content changed")]])
        self.run_reload(guest, SshfsReload.REJECT)
        self.assertEqual(guest.presses, 2)
        self.assertEqual(sum("dd if=/bin/false" in command for command in guest.commands), 1)
        self.assertIn("stage --desktop /opt/seeddesk/seeddesk-desktop --renderer /opt/seeddesk/seeddesk-renderer", guest.commands[-1])

    def test_other_refusals_fail_immediately_with_the_brokers_reason(self):
        for reason in ("candidate content changed", "copy generation entry exceeded the generation snapshot deadline",
                       "permission denied", SYNC_REFUSAL + ": another failure"):
            with self.subTest(reason=reason):
                guest = ReloadGuest([[failed(reason)], [ACTIVATED]])
                with self.assertRaisesRegex(RuntimeError, "SSHFS generation reload was refused") as raised:
                    self.run_reload(guest)
                self.assertIn(reason, str(raised.exception))
                self.assertEqual(guest.presses, 1)

    def test_silence_does_not_repeat_input_and_persistent_refusal_expires(self):
        for outcomes in ([[]], [[failed(SYNC_REFUSAL)]]):
            with self.subTest(outcomes=outcomes):
                guest = ReloadGuest(outcomes)
                with self.assertRaises((OperationExpired, RuntimeError)):
                    self.run_reload(guest)
                self.assertLessEqual(guest.now, 2.5)
                if not outcomes[0]:
                    self.assertEqual(guest.presses, 1)
                else:
                    self.assertGreater(guest.presses, 1)

    def test_unexpected_activation_and_conflicting_results_never_pass_or_retry(self):
        for outcome, events in ((SshfsReload.REJECT, [ACTIVATED]),
                                (SshfsReload.ACCEPT, [failed(SYNC_REFUSAL), ACTIVATED])):
            with self.subTest(outcome=outcome, events=events):
                guest = ReloadGuest([events])
                with self.assertRaises(RuntimeError):
                    self.run_reload(guest, outcome)
                self.assertEqual(guest.presses, 1)

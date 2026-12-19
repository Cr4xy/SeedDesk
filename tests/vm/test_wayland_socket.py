"""Socket discovery consumes fresh journal evidence, never a retained address."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest import mock

from idle_guest import idle_guest
from test_vm_transport import FakeJournalTransport
from vm_acceptance import guest as guest_module
from vm_acceptance.configuration import Clock
from vm_acceptance.observation_epoch import EvidenceSlot
from vm_acceptance.operation import (
    Deadline, ObservationAuthority, OperationExpired, StaleObservation, operation_scope,
)
from vm_acceptance.pointer import latest_wayland_socket
from vm_transport import JournalFollower, TransportMetrics


def exposed(name: str) -> str:
    return json.dumps({"fields": {"event": "wayland_socket_exposed", "path": name}})


class WaylandSocketTests(unittest.TestCase):
    def test_supplied_current_snapshot_selects_newest_valid_publication(self):
        guest = SimpleNamespace(ssh=mock.Mock(), journal_follower=mock.Mock())
        journal = "\n".join((
            exposed("/run/wayland-old"), "unrelated text", "{broken json",
            exposed("/run/wayland-current"), exposed("/tmp/not-a-socket"),
            json.dumps({"fields": {"event": "another_event", "path": "/run/wrong"}}),
        ))
        self.assertEqual(latest_wayland_socket(guest, journal), Path("/run/wayland-current"))
        guest.ssh.assert_not_called()
        guest.journal_follower.synchronized_snapshot.assert_not_called()

    def test_no_follower_reads_the_guest_again_on_every_lookup(self):
        guest = SimpleNamespace(ssh=mock.Mock(side_effect=[
            subprocess.CompletedProcess([], 0, exposed("/run/old")),
            subprocess.CompletedProcess([], 0, exposed("/run/new")),
        ]))
        self.assertEqual(latest_wayland_socket(guest), Path("/run/old"))
        self.assertEqual(latest_wayland_socket(guest), Path("/run/new"))
        self.assertEqual(guest.ssh.call_args_list, [
            mock.call("sudo journalctl -t seeddesk --no-pager -o cat"),
            mock.call("sudo journalctl -t seeddesk --no-pager -o cat"),
        ])

    def test_delayed_restart_publication_must_cross_this_lookups_barrier(self):
        """A real follower holds old evidence while the new lookup is in flight."""
        entered, deliver = threading.Event(), threading.Event()

        class DelayedTransport(FakeJournalTransport):
            def command(self, command, **kwargs):
                if len(self.control_commands) == 2:
                    entered.set()
                    if not deliver.wait(5):
                        raise RuntimeError("test did not release journal delivery")
                    self.processes[-1].stdout.feed(exposed("/run/restarted"), "restart")
                return super().command(command)

        with tempfile.TemporaryDirectory() as directory:
            metrics = TransportMetrics()
            transport = DelayedTransport(metrics)
            follower = JournalFollower(transport, metrics, Path(directory) / "journal.log")
            follower.start()
            try:
                transport.processes[-1].stdout.feed(exposed("/run/original"), "original")
                guest = SimpleNamespace(journal_follower=follower, ssh=mock.Mock())
                self.assertEqual(latest_wayland_socket(guest), Path("/run/original"))
                with ThreadPoolExecutor(max_workers=1) as workers:
                    future = workers.submit(latest_wayland_socket, guest)
                    try:
                        self.assertTrue(entered.wait(5))
                        self.assertFalse(future.done())
                        self.assertIn("/run/original", follower.snapshot())
                        self.assertNotIn("/run/restarted", follower.snapshot())
                    finally:
                        deliver.set()
                    self.assertEqual(future.result(timeout=5), Path("/run/restarted"))
                self.assertEqual(metrics.journal_barriers, 2)
                guest.ssh.assert_not_called()
            finally:
                deliver.set()
                follower.close()

    def test_failed_synchronization_never_reuses_a_previous_success(self):
        for failure in (RuntimeError("snapshot barrier deadline"),
                        RuntimeError("journal follower failed")):
            with self.subTest(failure=str(failure)):
                follower = mock.Mock(spec=JournalFollower)
                follower.synchronized_snapshot.side_effect = [exposed("/run/old"), failure]
                guest = SimpleNamespace(journal_follower=follower, ssh=mock.Mock())
                self.assertEqual(latest_wayland_socket(guest), Path("/run/old"))
                with self.assertRaisesRegex(RuntimeError, str(failure)):
                    latest_wayland_socket(guest)
                follower.snapshot.assert_not_called()
                guest.ssh.assert_not_called()

    def test_barrier_without_socket_publication_is_not_broker_readiness(self):
        follower = mock.Mock(spec=JournalFollower)
        follower.synchronized_snapshot.return_value = "only unrelated records"
        guest = SimpleNamespace(journal_follower=follower, ssh=mock.Mock())
        with self.assertRaisesRegex(RuntimeError, "no exposed Wayland socket"):
            latest_wayland_socket(guest)
        self.assertEqual(follower.synchronized_snapshot.call_count, 1)
        guest.ssh.assert_not_called()

    def test_expired_operation_or_retired_epoch_cannot_accept_socket_evidence(self):
        for retire in (False, True):
            with self.subTest(retire=retire):
                now = [0.0]
                clock = Clock(lambda: now[0], lambda seconds: None)
                authority = ObservationAuthority()
                def synchronize():
                    if retire:
                        authority.invalidate()
                    else:
                        now[0] = 2.0
                    return exposed("/run/old")
                guest = SimpleNamespace(observation_authority=authority,
                                        journal_follower=mock.Mock(spec=JournalFollower),
                                        ssh=mock.Mock())
                guest.journal_follower.synchronized_snapshot.side_effect = synchronize
                with self.assertRaises(StaleObservation if retire else OperationExpired):
                    with operation_scope(Deadline.after(1, clock=clock, dilate=False), guest=guest):
                        latest_wayland_socket(guest)
                        self.fail("the lookup accepted evidence after its operation expired")

    def test_snapshot_transport_reattachment_discards_future_socket_evidence(self):
        """Exercise the real detach/attach boundary used by GuestSnapshot.restore."""
        guest = idle_guest(self.addCleanup)
        guest._observation_epoch.publish()
        old_epoch = guest.observations
        guest.process = SimpleNamespace(poll=lambda: None)
        guest.wait_ssh = mock.Mock()
        guest.ssh_transport = mock.Mock()
        guest.ssh_transport_active = True
        guest.observation_directory = None
        guest.write_journal_observations = mock.Mock()
        old, restored = mock.Mock(spec=JournalFollower), mock.Mock(spec=JournalFollower)
        old.synchronized_snapshot.return_value = exposed("/run/future")
        restored.synchronized_snapshot.return_value = exposed("/run/saved")
        guest.journal_follower = old
        with tempfile.TemporaryDirectory() as directory:
            guest.work = Path(directory)
            self.assertEqual(latest_wayland_socket(guest), Path("/run/future"))
            guest.detach_host_transports()
            self.assertIsNone(guest.journal_follower)
            with mock.patch.object(guest_module, "InputStateFollower"), \
                 mock.patch.object(guest_module, "JournalFollower", return_value=restored):
                guest.attach_host_transports(publish=False)
                try:
                    guest.publish_observations()
                    self.assertEqual(latest_wayland_socket(guest), Path("/run/saved"))
                    old.close.assert_called_once()
                    self.assertEqual(old.synchronized_snapshot.call_count, 1)
                    restored.start.assert_called_once()
                    with self.assertRaises(StaleObservation):
                        old_epoch.lookup(EvidenceSlot.OUTPUT_SPACE, 0)
                finally:
                    guest.detach_host_transports()

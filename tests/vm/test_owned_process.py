"""Real held children and pidfds, independent of client/toolkit readiness."""
from contextlib import ExitStack, contextmanager
from dataclasses import replace
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
from vm_acceptance.owned_process import OwnedProcessSource, launch_source
from vm_acceptance.portal_source import PORTAL_PROCESS_OWNERSHIP, PortalCodec, PortalSource
import atomic_file
from host_pressure import dilated
from process_scope import descendant_scope, subreaper


def birth(pid):
    return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])


class LocalProcessGuest:
    def __init__(self):
        self.observation_authority = ObservationAuthority()

    def observe_desktop(self):
        return {"session_id": "owned-process-session"}

    def ssh(self, command, *, check=True):
        return subprocess.run(command, shell=True, check=check, capture_output=True,
                              text=True, timeout=30)


@contextmanager
def held_process(body, *, allocation="a" * 32):
    """Own every direct child before yielding; cleanup never depends on JSON."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        guest = LocalProcessGuest()
        owner = ApplicationInstance("seedterm", "owned-process-session", 1,
            ProcessIdentity(os.getpid(), birth(os.getpid())), 7, guest.observation_authority.capture())
        record = root / (allocation + ".owner")
        release = root / (allocation + ".release")
        business = root / "business.json"
        script = root / "held.py"
        atomic_file.write_text(script, launch_source((sys.executable, "-c", body, str(business)),
            allocation, str(record), str(release), seconds=30))
        source = OwnedProcessSource(guest, owner, allocation, str(record), str(release))
        with (root / "stdout").open("w+b") as stdout, (root / "stderr").open("w+b") as stderr:  # atomic-write: exempt captures a child's output, read after it exits
            child = subprocess.Popen([sys.executable, str(script)], stdout=stdout, stderr=stderr)
            try:
                yield source, child, business, record, release
            finally:
                if child.poll() is None:
                    child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=10)


FINAL_PRINT = r'''
import json, os, sys
from pathlib import Path
def birth(pid):
    return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
pid, parent = os.getpid(), os.getppid()
business = Path(sys.argv[1])
staged = business.with_name(business.name + ".partial")
staged.write_text(json.dumps(dict(
    allocation=os.environ["SEEDDESK_PROCESS_ALLOCATION"], pid=pid, start_ticks=birth(pid),
    parent_pid=parent, parent_start_ticks=birth(parent), phase="accepted", response=0,
    job=17, reuse_refused=False)))
staged.replace(business)
'''


#: A desktop entry's script in the shortcut fixture (`shortcut_fixture_backend.py`): the producer is
#: the shell's background child, and the shell ends as soon as its `wait` returns, right after it.
RETAINED_SHELL = 'set -eu\n"$1" "$2" &\nwait "$!"\n'

#: A producer that publishes its final record, says so, and ends when the case closes its pipe.
PUBLISH_THEN_HOLD = r'''
import json, os, sys
from pathlib import Path
def birth(pid):
    return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
business, published, finish = Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
pid, parent = os.getpid(), os.getppid()
staged = business.with_name(business.name + ".partial")
staged.write_text(json.dumps(dict(
    allocation=os.environ["SEEDDESK_PROCESS_ALLOCATION"], pid=pid, start_ticks=birth(pid),
    parent_pid=parent, parent_start_ticks=birth(parent), phase="closed")))
staged.replace(business)
os.write(published, b"P")
os.read(finish, 1)
'''


@contextmanager
def retained_shell_process(*, allocation="d" * 32):
    """
    Runs a held producer under a retained shell; the test controls when it publishes and exits.
    This process acts as child subreaper so any producer outliving its shell is adopted and all
    descendants are reaped.
    """
    with ExitStack() as lifetime:
        root = Path(lifetime.enter_context(tempfile.TemporaryDirectory()))
        lifetime.enter_context(subreaper())
        lifetime.enter_context(descendant_scope())
        guest = LocalProcessGuest()
        owner = ApplicationInstance("desktop-entry", "owned-process-session", 1,
            ProcessIdentity(os.getpid(), birth(os.getpid())), 7, guest.observation_authority.capture())
        record = root / (allocation + ".owner")
        release = root / (allocation + ".release")
        business = root / "business.json"
        descriptors = {}

        def close(name):
            descriptor = descriptors.pop(name, None)
            if descriptor is not None:
                os.close(descriptor)

        lifetime.callback(lambda: [close(name) for name in list(descriptors)])
        descriptors["published"], descriptors["publishing"] = os.pipe()
        descriptors["finishing"], descriptors["finish"] = os.pipe()
        script = root / "held.py"
        atomic_file.write_text(script, launch_source((sys.executable, "-c", PUBLISH_THEN_HOLD, str(business),
            str(descriptors["publishing"]), str(descriptors["finishing"])),
            allocation, str(record), str(release), seconds=30))
        source = OwnedProcessSource(guest, owner, allocation, str(record), str(release))
        shell = subprocess.Popen(["/bin/sh", "-c", RETAINED_SHELL, "sh", sys.executable, str(script)],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            pass_fds=(descriptors["publishing"], descriptors["finishing"]))

        def retire_shell():
            if shell.poll() is None:
                shell.kill()
            shell.wait(timeout=dilated(10))

        lifetime.callback(retire_shell)
        close("publishing")
        close("finishing")
        yield SimpleNamespace(source=source, shell=shell, business=business,
                              published=descriptors["published"], end=lambda: close("finish"))


class OwnedProcessContracts(unittest.TestCase):
    def test_actual_exec_waits_for_its_owned_release_and_preserves_the_process_birth(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, release):
            owner = source.await_owner(Deadline.after(30))
            self.assertEqual(owner.pid, child.pid)
            self.assertEqual(owner.start_ticks, birth(child.pid))
            self.assertEqual(owner.parent_pid, os.getpid())
            self.assertFalse(release.exists())
            self.assertFalse(business.exists(), "the client body ran before live ownership")
            self.assertIsNone(child.poll())
            self.assertEqual(source.release(Deadline.after(30)), owner)
            self.assertEqual(child.wait(timeout=10), 0)
            result = json.loads(business.read_text())
            self.assertEqual((result["pid"], result["start_ticks"]), (owner.pid, owner.start_ticks))
            self.assertFalse(source.check_record(result, Deadline.after(30)))
            with self.assertRaises(StaleObservation):
                source.release(Deadline.after(30))

    def test_fast_print_completion_is_read_after_exit_only_from_the_verified_startup(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, _):
            source.await_owner(Deadline.after(30))
            portal = PortalSource(source.guest, str(business), str(business) + ".log",
                                  source.owner, codec=PortalCodec.PRINTING, process_source=source)
            source.release(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), 0)
            # The first business read is deliberately after the actual exit.
            # The former live-only reader returns None for phase=accepted here.
            observed = portal.read(Deadline.after(30))
            self.assertEqual(observed["job"], 17)
            self.assertTrue(portal.verified_live)
            self.assertTrue(portal.retired)
            source.terminate(Deadline.after(30))
            self.assertEqual(portal.read(Deadline.after(30)), observed)

    def test_replaced_pid_is_ended_for_its_exact_final_record_and_never_live_evidence(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, _):
            source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), 0)
            value = json.loads(business.read_text())
            original = source.guest.ssh
            requests = []

            def replaced(command, **kwargs):
                parts = shlex.split(command)
                if len(parts) == 4 and parts[:2] == ["python3", "-c"] and parts[2] == PORTAL_PROCESS_OWNERSHIP:
                    request = json.loads(parts[3])
                    self.assertEqual(request["pid"], child.pid)
                    self.assertEqual(request["expected_start"], value["start_ticks"])
                    requests.append(request)
                    return SimpleNamespace(returncode=0, stdout='{"status":"replaced"}', stderr="")
                return original(command, **kwargs)

            # Model the actual primitive's replaced result. The original live
            # birth and final record are real; no PID-recycling race is needed.
            with mock.patch.object(source.guest, "ssh", replaced):
                with self.assertRaises(StaleObservation):
                    source.check_record(value, Deadline.after(30))
                self.assertTrue(source.exited(Deadline.after(30)))
                portal = PortalSource(source.guest, str(business), str(business) + ".log",
                                      source.owner, codec=PortalCodec.PRINTING, process_source=source)
                self.assertEqual(portal.read(Deadline.after(30))["job"], 17)
                self.assertFalse(any(request["terminate"] for request in requests))
                with self.assertRaises(StaleObservation):
                    source.check_terminal_record({**value, "start_ticks": value["start_ticks"] + 1},
                                                  Deadline.after(30))
                with self.assertRaises(StaleObservation):
                    source.check_terminal_record({**value, "allocation": "b" * 32}, Deadline.after(30))

    def test_cleanup_owns_a_child_that_never_publishes_business_readiness(self):
        body = "import signal; signal.pause()"
        with held_process(body) as (source, child, business, _, _):
            source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            self.assertFalse(business.exists())
            unrelated = subprocess.Popen([sys.executable, "-c", body])
            try:
                source.terminate(Deadline.after(30))
                self.assertEqual(child.wait(timeout=10), -15)
                self.assertIsNone(unrelated.poll())
                self.assertFalse(business.exists())
            finally:
                unrelated.terminate()
                unrelated.wait(timeout=10)

    def test_wrong_allocation_or_birth_cannot_supply_business_evidence_or_release(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, _):
            owner = source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), 0)
            value = json.loads(business.read_text())
            # Establish the exact same live-verified/released lifecycle first.
            # Refusal below must come from changed identity, not lifecycle.
            self.assertFalse(source.check_terminal_record(value, Deadline.after(30)))
            for field, wrong in (("allocation", "b" * 32), ("pid", owner.pid + 1),
                                 ("start_ticks", owner.start_ticks + 1),
                                 ("parent_pid", owner.parent_pid + 1),
                                 ("parent_start_ticks", owner.parent_start_ticks + 1)):
                with self.subTest(field=field):
                    with self.assertRaises(StaleObservation):
                        source.check_terminal_record({**value, field: wrong}, Deadline.after(30))
        with held_process(FINAL_PRINT) as (source, child, business, record, release):
            owner = source.await_owner(Deadline.after(30))
            value = json.loads(record.read_text())
            atomic_file.write_text(record, json.dumps({**value, "start_ticks": owner.start_ticks + 1}))
            with self.assertRaises(StaleObservation):
                source.release(Deadline.after(30))
            self.assertFalse(release.exists())
            self.assertFalse(business.exists())
            self.assertIsNone(child.poll())

    def test_a_changed_canonical_owner_birth_cannot_release_the_live_child(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, release):
            source.owner = replace(source.owner, process=ProcessIdentity(
                os.getpid(), source.owner.process.start_ticks + 1))
            with self.assertRaises(subprocess.CalledProcessError):
                source.release(Deadline.after(30))
            self.assertFalse(source.verified_live)
            self.assertFalse(source.released)
            self.assertFalse(release.exists())
            self.assertFalse(business.exists())
            self.assertIsNone(child.poll())

    def test_an_exited_final_record_without_prior_live_registration_is_not_accepted(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, release):
            # Observe the real allocation but deliberately omit the live
            # ancestry admission. A record's PID declaration is insufficient.
            deadline = Deadline.after(30)
            while source.read_owner(deadline) is None:
                deadline.check("the fixture owner record")
            # Published whole, as the product's own release is: the child
            # polls for the name and read an empty file (flake hunt report
            # #0028).
            staged = release.with_name(release.name + ".staged")
            atomic_file.write_text(staged, source.allocation)
            staged.rename(release)
            self.assertEqual(child.wait(timeout=10), 0)
            portal = PortalSource(source.guest, str(business), str(business) + ".log",
                                  source.owner, codec=PortalCodec.PRINTING, process_source=source)
            with self.assertRaises(StaleObservation):
                portal.read(Deadline.after(30))
            self.assertFalse(portal.verified_live)
            self.assertFalse(portal.retired)

    def test_business_reads_require_release_and_retirement_never_reopens_the_allocation(self):
        with held_process(FINAL_PRINT) as (source, child, business, record, _):
            source.await_owner(Deadline.after(30))
            held = json.loads(record.read_text())
            with self.assertRaises(StaleObservation):
                source.check_record(held, Deadline.after(30))
            with self.assertRaises(StaleObservation):
                source.status(Deadline.after(30))
            self.assertFalse(source.exited(Deadline.after(30)))
            source.release(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), 0)
            self.assertTrue(source.exited(Deadline.after(30)))
            value = json.loads(business.read_text())
            self.assertFalse(source.check_record(value, Deadline.after(30)))
            source.terminate(Deadline.after(30))
            with self.assertRaises(StaleObservation):
                source.check_record(value, Deadline.after(30))
            with self.assertRaises(StaleObservation):
                source.status(Deadline.after(30))
            with mock.patch.object(source.guest, "ssh", side_effect=AssertionError("retirement replay")):
                source.terminate(Deadline.after(30))

    def test_cleanup_does_not_claim_a_missing_owner_record_as_a_retired_process(self):
        guest = LocalProcessGuest()
        owner = ApplicationInstance("seedterm", "owned-process-session", 1,
            ProcessIdentity(os.getpid(), birth(os.getpid())), 7, guest.observation_authority.capture())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            allocation = "c" * 32
            source = OwnedProcessSource(guest, owner, allocation,
                str(root / (allocation + ".owner")), str(root / (allocation + ".release")))
            with self.assertRaises(OperationExpired):
                source.terminate(Deadline.after(.01))
            self.assertFalse(source.retired)


    def test_cleanup_before_startup_readiness_retains_exit_proof_without_live_authority(self):
        with held_process(FINAL_PRINT) as (source, child, business, record, release):
            self.assertFalse(source.verified_live)
            source.terminate(Deadline.after(30))
            self.assertEqual(child.wait(timeout=10), -15)
            self.assertTrue(source.retired)
            self.assertFalse(source.verified_live)
            self.assertFalse(source.released)
            self.assertFalse(release.exists())
            self.assertFalse(business.exists())
            with mock.patch.object(source.guest, "ssh", side_effect=AssertionError("exit proof replay")):
                self.assertTrue(source.exited(Deadline.after(30)))
                with self.assertRaises(StaleObservation):
                    source.release(Deadline.after(30))
                with self.assertRaises(StaleObservation):
                    source.status(Deadline.after(30))
                with self.assertRaises(StaleObservation):
                    source.check_record(json.loads(record.read_text()), Deadline.after(30))
                source.guest.observation_authority.invalidate()
                with self.assertRaises(StaleObservation):
                    source.exited(Deadline.after(30))

    def test_live_process_reply_cannot_become_a_retirement_proof(self):
        with held_process(FINAL_PRINT) as (source, child, business, _, _):
            source.await_owner(Deadline.after(30))
            actual_ssh = source.guest.ssh
            def reports_live(command, **kwargs):
                words = shlex.split(command)
                if len(words) == 4 and words[2] == PORTAL_PROCESS_OWNERSHIP:
                    request = json.loads(words[3])
                    if request["terminate"]:
                        return SimpleNamespace(returncode=0, stdout=json.dumps({"status": "live"}), stderr="")
                return actual_ssh(command, **kwargs)
            with mock.patch.object(source.guest, "ssh", side_effect=reports_live):
                with self.assertRaisesRegex(RuntimeError, "did not prove"):
                    source.terminate(Deadline.after(30))
            self.assertFalse(source.retired)
            self.assertFalse(source.exited(Deadline.after(30)))
            self.assertIsNone(child.poll())
            self.assertFalse(business.exists())


class RetainedShellContracts(unittest.TestCase):

    def test_a_producer_ending_with_its_shell_right_after_its_own_sample_is_read_as_sampled(self):
        # Guards the shortcut-fixture close race on loaded guests where the client publishes closed
        # and its shell wait returns right after sampling.
        # The reader must return what that sample saw rather than reporting that the live producer
        # lost its shell.
        for reader in ("read_publication", "status"):
            with self.subTest(reader=reader), retained_shell_process() as held:
                source, shell = held.source, held.shell
                owner = source.await_owner(Deadline.after(30))
                self.assertEqual((owner.parent_pid, owner.parent_start_ticks), (shell.pid, birth(shell.pid)))
                source.release(Deadline.after(30))
                self.assertEqual(os.read(held.published, 1), b"P")
                actual_ssh = source.guest.ssh
                sampled = []

                def ends_after_its_own_sample(command, **kwargs):
                    result = actual_ssh(command, **kwargs)
                    words = shlex.split(command)
                    if (not sampled and len(words) == 4 and words[2] == PORTAL_PROCESS_OWNERSHIP
                            and json.loads(words[3])["pid"] == owner.pid):
                        sampled.append(json.loads(result.stdout)["status"])
                        held.end()
                        self.assertEqual(shell.wait(timeout=dilated(10)), 0)
                    return result

                with mock.patch.object(source.guest, "ssh", side_effect=ends_after_its_own_sample):
                    if reader == "read_publication":
                        publication = source.read_publication(str(held.business), Deadline.after(30))
                        self.assertFalse(publication.ended)
                        self.assertEqual([record["phase"] for record in publication.records], ["closed"])
                    else:
                        self.assertEqual(source.status(Deadline.after(30)), "live")
                self.assertEqual(sampled, ["live"])
                if reader == "read_publication":
                    ended = source.read_publication(str(held.business), Deadline.after(30))
                    self.assertTrue(ended.ended)
                    self.assertEqual([record["phase"] for record in ended.records], ["closed", "closed"])
                else:
                    self.assertEqual(source.status(Deadline.after(30)), "gone")

    def test_a_producer_that_outlives_its_shell_is_never_read_as_live_or_ended(self):
        with retained_shell_process() as held:
            source, shell = held.source, held.shell
            source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            self.assertEqual(os.read(held.published, 1), b"P")
            shell.kill()
            self.assertEqual(shell.wait(timeout=dilated(10)), -signal.SIGKILL)
            # The producer lives on, adopted by this process, without its shell.
            with self.assertRaisesRegex(StaleObservation, "lost its retained owning shell"):
                source.status(Deadline.after(30))
            with self.assertRaisesRegex(StaleObservation, "lost its retained owning shell"):
                source.read_publication(str(held.business), Deadline.after(30))
            self.assertFalse(source.exited(Deadline.after(30)))
            source.terminate(Deadline.after(30))
            self.assertTrue(source.exited(Deadline.after(30)))

    def test_a_shell_of_another_birth_than_the_record_names_is_never_the_producers(self):
        with retained_shell_process() as held:
            source = held.source
            owner = source.await_owner(Deadline.after(30))
            source.release(Deadline.after(30))
            self.assertEqual(os.read(held.published, 1), b"P")
            source.process_owner = replace(owner, parent_start_ticks=owner.parent_start_ticks + 1)
            with self.assertRaises(StaleObservation):
                source.status(Deadline.after(30))
            self.assertIsNone(held.shell.poll())

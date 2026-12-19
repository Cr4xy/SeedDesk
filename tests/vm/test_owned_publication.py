"""The actual owned audio source reader with controlled publication/exit transport order."""
import copy
import json
import shlex
from types import SimpleNamespace
import unittest

from vm_acceptance import audio_source, owned_process
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
from vm_acceptance.portal_source import PORTAL_PROCESS_OWNERSHIP


class PublicationWorld:
    """Only canonical/process/record transports are substituted; admission is real."""

    def __init__(self, *, first="pending", final="completed", ended="gone"):
        self.now = 0.0
        self.clock = Clock(lambda: self.now, self.sleep)
        self.observation_authority = ObservationAuthority()
        self.session = "publication-session"
        self.allocation = "a" * 32
        self.owner = ApplicationInstance("seedterm", self.session, 1, ProcessIdentity(100, 1000), 7,
                                         self.observation_authority.capture())
        self.identity = dict(allocation=self.allocation, pid=200, start_ticks=2000,
                             parent_pid=100, parent_start_ticks=1000)
        self.first, self.final, self.ended = first, final, ended
        self.active = False
        self.frames = 0
        self.events = []
        self.commands = []
        self.process_requests = []
        self.after_reply = None
        directory = "/tmp/" + self.allocation
        self.source = audio_source.AudioSource.allocate(self, self.owner, directory, self.allocation)
        self.controller = self.source.controller
        self.controller.await_owner(self.deadline())
        self.controller.release(self.deadline())
        self.events.clear()
        self.process_requests.clear()

    def sleep(self, seconds):
        self.now += seconds

    def deadline(self):
        return Deadline.after(1, dilate=False, clock=self.clock)

    def observe_desktop(self):
        return {"session_id": self.session}

    def value(self, mode):
        if mode == "absent":
            return None
        value = dict(self.identity, sequence=0, command=None, command_state="idle", phase="idle",
            server=None, created=None, server_attempted=False, socket="/tmp/pulse", created_directory=None,
            step=None, pending_effects=[], consumed=[], modules=[], module_listing_refusal=None,
            original=None, current=None,
            desktop_joined=False, failures=[], stopped=False, restored=False)
        if mode != "idle":
            value.update(sequence=1, command="STOP", command_state="pending", consumed=["STOP"])
        if mode not in {"idle", "pending"}:
            value.update(command_state="completed", phase="stopped", stopped=True, restored=True)
        if mode in {"allocation", "pid", "start_ticks", "parent_pid", "parent_start_ticks"}:
            value[mode] = "b" * 32 if mode == "allocation" else value[mode] + 1
        elif mode == "malformed":
            value.pop("phase")
        elif mode == "wrong-command":
            value.update(command="RESTORE", consumed=["RESTORE"])
        return value

    def ssh(self, command, *, check=True):
        parts = shlex.split(command)
        if parts[:2] != ["python3", "-c"]:
            raise AssertionError("the source used an undeclared transport")
        program = parts[2]
        if program == owned_process.READ_OWNER:
            reply = {"present": True, "owner": self.identity}
        elif program == owned_process.RELEASE:
            if parts[3:] != [self.controller.release_path, self.allocation]:
                raise AssertionError("release changed its original allocation")
            reply = {}
        elif program == PORTAL_PROCESS_OWNERSHIP:
            request = json.loads(parts[3])
            self.process_requests.append(request)
            if (request["owner_pid"], request["owner_start"]) != (100, 1000):
                raise AssertionError("the process check changed canonical root")
            expected = {100: 1000, 200: 2000}
            if expected.get(request["pid"]) != request["expected_start"] or request["terminate"]:
                raise AssertionError("the publication read changed birth or sent a signal")
            status = self.ended if self.active and self.frames and request["pid"] == 200 else "live"
            self.events.append("status:" + status)
            # The parent as the helper's one verified walk saw it, birth included.
            reply = dict(status=status, parent_pid=100, parent_start_ticks=1000,
                         start_ticks=expected[request["pid"]])
        elif program == audio_source.PUBLISH_COMMAND:
            request = json.loads(parts[4])
            self.commands.append(request)
            if request["command"] != "STOP" or request["sequence"] != 1:
                raise AssertionError("the cutover replayed or changed the finite command")
            self.active = True
            reply = {}
        elif program == owned_process.READ_PUBLICATION:
            if self.active:
                self.frames += 1
                mode = self.first if self.frames == 1 else self.final
                self.events.append("read:" + mode)
            else:
                mode = "idle"
            value = self.value(mode)
            reply = {"present": False} if value is None else {"present": True, "value": value}
            if self.active and self.frames == 2:
                if self.after_reply == "deadline":
                    self.now = 2
                elif self.after_reply == "token":
                    self.observation_authority.invalidate()
                elif self.after_reply == "session":
                    self.session = "another-session"
        else:
            raise AssertionError("the source used an unknown transport program")
        return SimpleNamespace(returncode=0, stdout=json.dumps(copy.deepcopy(reply)), stderr="")

    def run(self):
        return self.source.command("STOP", self.deadline())


class OwnedPublicationContracts(unittest.TestCase):
    def test_the_reader_requires_the_post_exit_publication_without_new_dispatch(self):
        for first in ("pending", "absent"):
            for ended in ("gone", "replaced"):
                with self.subTest(first=first, ended=ended):
                    world = PublicationWorld(first=first, ended=ended)
                    value = world.run()
                    self.assertEqual(value["phase"], "stopped")
                    self.assertEqual(world.frames, 2)
                    self.assertLess(world.events.index("read:" + first), world.events.index("status:" + ended))
                    self.assertLess(world.events.index("status:" + ended), world.events.index("read:completed"))
                    self.assertEqual(len(world.commands), 1)
                    self.assertFalse(any(item["terminate"] for item in world.process_requests))

    def test_post_exit_absence_nonterminal_foreign_and_malformed_records_still_refuse(self):
        for final in ("absent", "pending", "allocation", "pid", "start_ticks", "parent_pid",
                      "parent_start_ticks", "malformed"):
            with self.subTest(final=final):
                world = PublicationWorld(final=final)
                exception = (RuntimeError if final in {"absent", "pending"} else
                             ValueError if final == "malformed" else StaleObservation)
                with self.assertRaises(exception):
                    world.run()
                self.assertEqual(world.frames, 2)
                self.assertEqual(len(world.commands), 1)
                self.assertEqual(world.source.last["phase"], "idle")

    def test_final_reply_keeps_original_deadline_token_and_session(self):
        for fault in ("deadline", "token", "session"):
            with self.subTest(fault=fault):
                world = PublicationWorld()
                world.after_reply = fault
                with self.assertRaises(OperationExpired if fault == "deadline" else StaleObservation):
                    world.run()
                self.assertEqual(world.frames, 2)
                self.assertEqual(len(world.commands), 1)
                self.assertEqual(world.source.last["phase"], "idle")

    def test_valid_final_record_cannot_hide_a_malformed_or_foreign_command_first_record(self):
        for first, exception in (("malformed", ValueError), ("wrong-command", StaleObservation)):
            with self.subTest(first=first):
                world = PublicationWorld(first=first)
                with self.assertRaises(exception):
                    world.run()
                self.assertEqual(world.frames, 2)
                self.assertEqual(len(world.commands), 1)
                self.assertEqual(world.source.last["phase"], "idle")

    def test_final_reconciliation_keeps_command_and_phase_ownership(self):
        world = PublicationWorld(final="wrong-command")
        with self.assertRaises(StaleObservation):
            world.run()
        self.assertEqual(len(world.commands), 1)
        self.assertEqual(world.source.pending, (1, "STOP"))
        self.assertEqual(world.source.last["phase"], "idle")
        with self.assertRaises(StaleObservation):
            world.source.command("STOP", world.deadline())
        self.assertEqual(len(world.commands), 1)

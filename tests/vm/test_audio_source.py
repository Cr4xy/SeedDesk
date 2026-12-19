"""Actual held actor/mailbox custody; only the Pulse endpoint is controlled."""
from contextlib import contextmanager
import copy
import json
import os
from pathlib import Path
import select
import shlex
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from audio_fixture_custody import AudioFixtureCustody, AudioProcessTree
from directory_watch import wait_until
from test_audio_actor import ActorWorld
from test_owned_process import birth
from vm_acceptance import audio_actor, audio_source
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, StaleObservation, current_deadline
from vm_acceptance.margins import MarginLedger, recording_margins
from vm_acceptance.owned_process import launch_source
from vm_acceptance.ui_outcomes import WindowRef
import atomic_file


class BashBridge:
    """The real fixture Bash stands in for the canonical terminal's shell."""

    def __init__(self, guest, owner, bash):
        self.guest, self.owner, self.bash = guest, owner, bash
        self.submissions = 0

    def require_native(self, owner, deadline):
        if owner != self.owner or self.bash.poll() is not None:
            raise StaleObservation("the controlled canonical terminal ended")
        owner.check(self.guest)
        deadline.check("requiring the actual fixture Bash")

    def submit_terminal(self, window, text, marker, *, deadline):
        self.require_native(window.instance, deadline)
        self.submissions += 1
        self.bash.stdin.write((text + "\nprintf 'bash-bridge-return\\n'\n").encode())
        self.bash.stdin.flush()
        if not select.select([self.bash.stdout], [], [], deadline.remaining)[0]:
            raise TimeoutError("the actual fixture Bash did not return after its sourced script")
        if self.bash.stdout.readline() != b"bash-bridge-return\n" or not Path(marker).is_file():
            raise AssertionError("the real fixture Bash did not complete its one source command")


class AudioSourceGuest:
    def __init__(self):
        self.observation_authority = ObservationAuthority()
        self.commands = []
        self.lose_sequence = None

    def observe_desktop(self):
        return {"session_id": "owned-audio-session"}

    def ssh(self, command, *, check=True):
        self.commands.append(command)
        deadline = current_deadline()
        seconds = 30 if deadline is None else deadline.remaining
        parts = shlex.split(command)
        if parts[:2] != ["python3", "-c"] or not 4 <= len(parts) <= 5:
            raise AssertionError("the finite audio source used an undeclared transport command")
        # These actual scripts create no subprocesses. Own the Python child
        # directly so a timeout cannot kill an intermediate shell alone.
        result = subprocess.run(parts, check=check, capture_output=True,
                                text=True, timeout=max(.001, seconds))
        if (len(parts) == 5 and parts[:2] == ["python3", "-c"]
                and parts[2] == audio_source.PUBLISH_COMMAND
                and json.loads(parts[4])["sequence"] == self.lose_sequence):
            self.lose_sequence = None
            raise ConnectionError("controlled lost reply after the actual atomic command publication")
        return result


def _audio_fixture_source(endpoint):
    endpoint.release.set()
    if not endpoint.source.retired and not endpoint.source.detached:
        try:
            endpoint.source.retire(Deadline.after(10))
        except BaseException:
            # Expected source failures remain asserted in the test body. The
            # direct process handle and endpoint still retire independently.
            pass


def _audio_fixture_staged_source(source):
    try:
        if not source.retired:
            try:
                source.retire(Deadline.after(10))
            except BaseException:
                pass
    finally:
        if source.controller.process_owner is not None:
            source.controller.terminate(Deadline.after(5))


@contextmanager
def source_world(*, fault=None, before_sample=False, hold_stop=False, held_start=False):
    with tempfile.TemporaryDirectory() as directory, AudioFixtureCustody() as cleanup:
        root = Path(directory)
        endpoint = ActorWorld(root, fault=fault, external_actor=True)
        cleanup.callback(endpoint.close)
        errors = cleanup.enter_context((root / "actor-error").open("w+b"))  # atomic-write: exempt captures a child's output, read after it exits
        tree = AudioProcessTree(errors)
        cleanup.callback(tree.close)
        guest = AudioSourceGuest()
        owner = ApplicationInstance("seedterm", "owned-audio-session", 1,
            ProcessIdentity(tree.supervisor.pid, birth(tree.supervisor.pid)), 7, guest.observation_authority.capture())
        source = audio_source.AudioSource.allocate(guest, owner, str(endpoint.directory), endpoint.allocation)
        endpoint.source = source
        endpoint.guest = guest
        body = r'''
import os, sys
from pathlib import Path
from directory_watch import await_path
from vm_acceptance import audio_actor, audio_relay
audio_relay.PACTL_EXECUTABLE = sys.argv[1]
if sys.argv[5] == "held":
    before_first = audio_actor._atomic_json
    def first_publication(path, value):
        marker = Path(sys.argv[2]) / "first-publication"
        temporary = marker.with_suffix(".pending")
        temporary.write_text("held")
        os.replace(temporary, marker)
        await_path(Path(sys.argv[2]) / "release-publication", seconds=None)
        before_first(path, value)
    audio_actor._atomic_json = first_publication
if sys.argv[6] == "held":
    before_final = audio_actor._atomic_json
    def final_publication(path, value):
        if value.get("stopped") and value.get("command_state") == "completed":
            await_path(Path(sys.argv[2]) / "release-stop", seconds=None)
        before_final(path, value)
    audio_actor._atomic_json = final_publication
audio_actor.serve(sys.argv[2], sys.argv[3], sys.argv[4])
'''
        args = (sys.executable, "-c", body, str(endpoint.client), str(endpoint.directory),
                endpoint.allocation, str(endpoint.socket), "held" if before_sample else "ready",
                "held" if hold_stop else "ready")
        startup = root / "actor-launch.py"
        atomic_file.write_text(startup, launch_source(args, endpoint.allocation, source.controller.owner_path,
                                        source.controller.release_path, seconds=20))
        environment = dict(os.environ, PYTHONPATH=str(Path(audio_source.__file__).resolve().parent.parent))
        source._launch_attempted = True
        child = tree.start((sys.executable, str(startup)), environment=environment)
        endpoint.child = child
        cleanup.callback(_audio_fixture_source, endpoint)
        deadline = Deadline.after(20)
        if held_start:
            # Observe the actual held child without admitting it through the
            # production reader. Retirement must acquire its exact owner itself.
            owner_path = Path(source.controller.owner_path)
            awaited(owner_path.exists, (owner_path.parent,), deadline,
                    "waiting for the actual held owner's publication")
            yield endpoint
            return
        source.controller.await_owner(deadline)
        source.controller.release(deadline)
        if before_sample:
            entered = (endpoint.directory / "first-publication").exists
        else:
            def entered():
                return source.read(deadline) is not None
        awaited(entered, (endpoint.directory,), deadline,
                "waiting for the real held actor to enter its mailbox boundary")
        yield endpoint


def awaited(condition, directories, deadline, boundary):
    try:
        wait_until(condition, seconds=max(0.0, deadline.remaining), what=boundary, watching=directories)
    except TimeoutError:
        deadline.check(boundary)
        raise


def published_commands(world):
    return [json.loads(path.read_text()) for path in sorted(world.directory.glob("command-*.json"))]


def command_names(world):
    return [row["command"] for row in published_commands(world)]


class AudioSourceContracts(unittest.TestCase):
    @contextmanager
    def _assert_no_ssh_commands(self, guest):
        before = len(guest.commands)
        yield
        self.assertEqual(len(guest.commands), before)

    def _assert_restored_audio(self, world):
        self.assertEqual(world.modules, {})
        self.assertEqual(world.defaults, ["original_sink", "original_source"])

    def test_module_refusal_evidence_keeps_closed_fields_and_exact_coverage(self):
        with source_world() as world:
            value = world.read()
            self.assertIs(audio_source._audio_decode(value, world.allocation), value)
            value["step"] = dict(sequence=10, label="read_modules", state="completed")
            short = dict(characters=4, truncated=False, step_sequence=7,
                         peer=dict(pid=world.child.pid, start_ticks=birth(world.child.pid), uid=os.getuid()), stdout="a\t\n\x00")
            full = dict(short, characters=5000, truncated=True, prefix="x" * 2048, suffix="y" * 2048)
            del full["stdout"]
            for record in (short, full):
                value["module_listing_refusal"] = record
                self.assertIs(audio_source._audio_decode(value, world.allocation), value)
            invalid = [dict(short, characters=3), dict(short, truncated=0), dict(short, step_sequence=0),
                       dict(short, step_sequence=11), dict(short, peer=dict(short["peer"], pid=False)),
                       dict(short, peer=dict(short["peer"], uid="1000")), dict(short, unknown="field"),
                       dict(short, characters=4097, stdout="x" * 4097),
                       dict(full, characters=4096), dict(full, prefix="x" * 2047),
                       dict(full, suffix="y" * 2049), dict(full, stdout="unclaimed middle"), {}, []]
            for record in invalid:
                with self.subTest(record=record):
                    value["module_listing_refusal"] = record
                    with self.assertRaisesRegex(ValueError, "refused module listing"):
                        audio_source._audio_decode(value, world.allocation)
            value["module_listing_refusal"] = short
            value["unknown"] = None
            with self.assertRaisesRegex(ValueError, "malformed or foreign state"):
                audio_source._audio_decode(value, world.allocation)

    def test_unadmitted_held_actor_is_cancelled_without_release_or_business_reads(self):
        with source_world(held_start=True) as world:
            source = world.source
            self.assertIsNone(source.controller.process_owner)
            self.assertFalse(source.controller.released)
            with mock.patch.object(source, "read", side_effect=AssertionError("unreleased business read")):
                source.retire(Deadline.after(10))
            self.assertEqual(source.controller.process_owner.pid, world.child.pid)
            self.assertFalse(source.controller.released)
            self.assertFalse(Path(source.controller.release_path).exists())
            self.assertFalse((world.directory / "state.json").exists())
            self.assertTrue(source.controller.exited(Deadline.after(5)))
            self.assertTrue(source.resources_ended)
            self.assertTrue(source.retired)
            self.assertEqual(world.calls, [])
            self.assertEqual(published_commands(world), [])

    def test_missing_first_owner_keeps_the_live_held_actor_and_paths_unresolved(self):
        from vm_acceptance.owned_process import READ_OWNER
        with source_world(held_start=True) as world:
            source = world.source
            original = world.guest.ssh
            reads = []

            def lost_publication(command, **kwargs):
                parts = shlex.split(command)
                if parts[2] == READ_OWNER:
                    reads.append(parts[-1])
                    return SimpleNamespace(returncode=0, stdout='{"present":false}', stderr="")
                return original(command, **kwargs)

            deadline = Deadline.after(10)
            with mock.patch.object(world.guest, "ssh", lost_publication), mock.patch.object(
                    source, "read", side_effect=AssertionError("unreleased business read")):
                with self.assertRaisesRegex(RuntimeError, "unresolved controller") as first:
                    source.retire(deadline)
                with self.assertRaises(RuntimeError) as repeated:
                    source.retire(deadline)
            self.assertIs(repeated.exception, first.exception)
            self.assertEqual(reads, [source.controller.owner_path])
            self.assertGreater(deadline.remaining, 0)
            self.assertIsNone(world.child.poll(), "absence of the record is not absence of the actor")
            self.assertTrue(Path(source.controller.owner_path).exists())
            self.assertFalse(Path(source.controller.release_path).exists())
            self.assertFalse((world.directory / "state.json").exists())
            self.assertFalse(source.retired)
            self.assertFalse(source.controller.retired)
            self.assertEqual(world.calls, [])
            self.assertEqual(published_commands(world), [])
            # The test supervisor, like outer Guest containment, owns this
            # still-unresolved actual child independently of fixture admission.

    def test_stalled_audio_stages_leave_time_to_cancel_the_actual_controller(self):
        for stage in ("receipt", "server"):
            with self.subTest(stage=stage), source_world(before_sample=True) as world:
                source = world.source
                now = [0.0]
                clock = Clock(lambda: now[0], lambda seconds: now.__setitem__(0, now[0] + seconds))
                deadline = Deadline.after(12, dilate=False, clock=clock)
                bounds = []
                failure = RuntimeError("controlled stalled " + stage)

                def stalled(bound):
                    bounds.append((stage, bound.remaining))
                    now[0] += bound.remaining
                    raise failure

                original = source.controller.terminate
                def cancel(bound):
                    bounds.append(("controller", bound.remaining))
                    bound.check("independent controller cancellation")
                    original(bound)

                if stage == "server":
                    source._server_possible = True
                target = source if stage == "receipt" else source.server
                name = "read" if stage == "receipt" else "read_owner"
                with mock.patch.object(target, name, stalled), mock.patch.object(
                        source.controller, "terminate", cancel):
                    with self.assertRaises(RuntimeError) as caught:
                        source.retire(deadline)
                self.assertIs(caught.exception, failure)
                self.assertEqual([label for label, _ in bounds], [stage, "controller"])
                self.assertTrue(all(remaining > 0 for _, remaining in bounds))
                self.assertLessEqual(now[0], deadline.expires)
                self.assertTrue(source.controller.exited(Deadline.after(5)))
                self.assertEqual(world.calls, [])
                self.assertEqual(published_commands(world), [])

    def test_lost_playback_reply_is_followed_without_replaying_the_new_module(self):
        with source_world() as world:
            source = world.source
            source.command("INSTALL", Deadline.after(20))
            source.command("SILENCE", Deadline.after(20))
            world.guest.lose_sequence = 3
            with self.assertRaises(OSError):
                source.command("PLAYBACK", Deadline.after(20))
            self.assertEqual(source.pending, (3, "PLAYBACK"))
            world.guest.lose_sequence = None
            with self.assertRaises(StaleObservation):
                source.command("PLAYBACK", Deadline.after(20))
            current = next(row for row in source.last["modules"] if row["kind"] == "playback_tone")
            self.assertEqual((current["index"], current["state"]), (6, "live"))
            source.retire(Deadline.after(20))
            self.assertEqual(command_names(world), ["INSTALL", "SILENCE", "PLAYBACK", "RESTORE", "STOP"])
            self._assert_restored_audio(world)
            self.assertTrue(source.resources_ended)
            self.assertTrue(source.controller.exited(Deadline.after(5)))

    def test_stop_final_publication_and_exit_after_read_does_not_replay_the_command(self):
        with source_world(hold_stop=True) as world:
            original = world.guest.ssh
            cutovers = []
            deadline = Deadline.after(20)

            def cutover(command, **kwargs):
                result = original(command, **kwargs)
                parts = shlex.split(command)
                if parts[2] == audio_source.READ_STATE and not cutovers:
                    envelope = json.loads(result.stdout)
                    value = envelope.get("value", {})
                    if value.get("command") == "STOP" and value.get("command_state") == "pending":
                        cutovers.append(value)
                        # Retain the actual old bytes, then let the real actor
                        # publish its final record and end before returning them.
                        (world.directory / "release-stop").touch()
                        poll = select.poll()
                        poll.register(world.child.handle, select.POLLIN)
                        if not poll.poll(max(1, int(deadline.remaining * 1000))):
                            raise TimeoutError("the actual actor did not finish its released STOP")
                        deadline.check("observing the actual actor exit cutover")
                return result

            with mock.patch.object(world.guest, "ssh", cutover):
                value = world.source.command("STOP", deadline)
            self.assertEqual(len(cutovers), 1)
            self.assertFalse(cutovers[0]["stopped"])
            self.assertTrue(value["stopped"])
            self.assertEqual(value["command_state"], "completed")
            self.assertTrue(world.source.controller.exited(deadline))
            self.assertEqual(command_names(world), ["STOP"])
            self.assertEqual(world.calls, [])

    def test_actual_installed_actor_transfers_to_fresh_readers_and_retires_once(self):
        with source_world() as world:
            original = world.source
            self.assertEqual(original.command("INSTALL", Deadline.after(20))["phase"], "installed")
            record = original.transfer_record(Deadline.after(10))
            self.assertEqual(record.controller.process.pid, world.child.pid)
            self.assertIsNone(record.server.created, "the endpoint was borrowed, not launched")
            original.detach_record(record)
            with self._assert_no_ssh_commands(world.guest), self.assertRaises(StaleObservation):
                original.read(Deadline.after(10))
            fresh = audio_source.AudioSource.bind_record(world.guest, record, deadline=Deadline.after(10))
            world.source = fresh
            self.assertIsNot(fresh.controller, original.controller)
            self.assertEqual(fresh.command("OBSERVE", Deadline.after(20))["sequence"], 2)
            fresh.retire(Deadline.after(20))
            self.assertTrue(fresh.resources_ended)
            self.assertTrue(fresh.controller.exited(Deadline.after(10)))
            self._assert_restored_audio(world)
            with self._assert_no_ssh_commands(world.guest):
                fresh.retire(Deadline.after(10))
            self.assertEqual(command_names(world), ["INSTALL", "OBSERVE", "RESTORE", "STOP"])
            self.assertEqual(world.errors, [])

    def test_lost_publication_reply_is_followed_then_restored_without_republishing_install(self):
        with source_world() as world:
            world.guest.lose_sequence = 1
            with self.assertRaisesRegex(ConnectionError, "actual atomic command"):
                world.source.command("INSTALL", Deadline.after(20))
            self.assertEqual(world.source.pending, (1, "INSTALL"))
            world.source.retire(Deadline.after(20))
            self.assertTrue(world.source.resources_ended)
            self.assertEqual(command_names(world), ["INSTALL", "RESTORE", "STOP"])
            self.assertEqual(sum(call[0] == "load-module" for call in world.calls), 5)
            self._assert_restored_audio(world)
            self.assertEqual(world.errors, [])

    def test_partial_load_keeps_unknown_effect_and_still_attempts_restore_and_stop(self):
        with source_world(fault="lost-second-reply") as world:
            atomic_file.write_text(Path(world.source.directory) / "pulse.log", "E: fixture server refused the load\n")
            with self.assertRaisesRegex(RuntimeError, "owned audio command failed") as failed:
                world.source.command("INSTALL", Deadline.after(20))
            self.assertIn("the fixture's Pulse server logged: E: fixture server refused the load",
                          failed.exception.__notes__)
            self.assertIsNone(world.source.pending)
            with self.assertRaisesRegex(RuntimeError, "owned audio command failed") as raised:
                world.source.retire(Deadline.after(20))
            self.assertFalse(world.source.retired, "the unknown module keeps audio retirement unresolved")
            self.assertFalse(world.source.resources_ended)
            self.assertTrue(world.source.controller.retired)
            self.assertTrue(world.source.controller.exited(Deadline.after(10)))
            self.assertEqual(command_names(world), ["INSTALL", "RESTORE", "STOP"])
            self.assertEqual(len(world.modules), 1, "an unacknowledged module index cannot be guessed during unload")
            self.assertEqual(world.source.last["pending_effects"], ["load:silent_sink"])
            self.assertTrue(world.source.last["stopped"])
            self.assertTrue(any("not proved restored" in note for note in raised.exception.__notes__))
            with self._assert_no_ssh_commands(world.guest), self.assertRaises(RuntimeError) as repeated:
                world.source.retire(Deadline.after(10))
            self.assertIs(repeated.exception, raised.exception)
            self.assertEqual(world.errors, [])

    def test_transferred_record_rejects_changed_module_defaults_or_command_before_any_new_command(self):
        with source_world() as world:
            world.source.command("INSTALL", Deadline.after(20))
            original = world.source
            record = original.transfer_record(Deadline.after(10))
            original.detach_record(record)
            value = world.read()
            for change in ("module", "original", "sequence"):
                with self.subTest(change=change):
                    wrong = copy.deepcopy(value)
                    if change == "module":
                        wrong["modules"][0]["index"] += 100
                    elif change == "original":
                        wrong["original"][0] = "unrelated_original"
                    else:
                        wrong["sequence"] += 1
                    audio_actor._atomic_json(world.directory / "state.json", wrong)
                    commands = published_commands(world)
                    with self.assertRaises(StaleObservation):
                        audio_source.AudioSource.bind_record(world.guest, record, deadline=Deadline.after(10))
                    self.assertEqual(published_commands(world), commands)
            audio_actor._atomic_json(world.directory / "state.json", value)
            world.source = audio_source.AudioSource.bind_record(world.guest, record, deadline=Deadline.after(10))
            world.source.retire(Deadline.after(20))
            self.assertEqual(world.modules, {})
            self.assertEqual(world.errors, [])

    def test_failure_before_first_state_sample_still_retires_the_actual_admitted_actor(self):
        with source_world(before_sample=True) as world:
            self.assertIsNone(world.source.read(Deadline.after(10)))
            self.assertEqual((world.directory / "first-publication").read_text(), "held")
            self.assertIsNone(world.child.poll())
            world.source.retire(Deadline.after(10))
            self.assertTrue(world.source.controller.exited(Deadline.after(10)))
            self.assertTrue(world.source.resources_ended, "no INSTALL was ever published")
            self.assertEqual(world.calls, [])
            self.assertEqual(published_commands(world), [])

    def test_stale_epoch_refuses_business_and_cleanup_transport_without_recapturing_authority(self):
        with source_world() as world:
            world.guest.observation_authority.invalidate()
            with self._assert_no_ssh_commands(world.guest):
                for operation in (world.source.read, world.source.retire):
                    with self.subTest(operation=operation.__name__), self.assertRaises(StaleObservation):
                        operation(Deadline.after(10))
            self.assertEqual(world.calls, [])

    def test_untriggered_allocation_has_no_children_and_no_caller_minted_transfer_record(self):
        guest = AudioSourceGuest()
        owner = ApplicationInstance("seedterm", "owned-audio-session", 1,
            ProcessIdentity(os.getpid(), birth(os.getpid())), 7, guest.observation_authority.capture())
        allocation = "b" * 32
        source = audio_source.AudioSource.allocate(guest, owner, "/tmp/audio-" + allocation, allocation)
        source.retire(Deadline.after(10))
        self.assertTrue(source.resources_ended)
        self.assertEqual(guest.commands, [])
        with self.assertRaises(TypeError):
            audio_source.AudioTransferRecord(allocation, owner, source.directory, None, None, None, None, (), 0)
        self.assertEqual(guest.commands, [])

    def test_actual_staged_actor_uses_one_bash_launch_and_preallocates_both_process_sources(self):
        for borrowed in (False, True):
            with self.subTest(borrowed=borrowed):
                with tempfile.TemporaryDirectory(prefix="sa-") as directory, AudioFixtureCustody() as cleanup:
                    root = Path(directory)
                    endpoint = ActorWorld(root, external_actor=True)
                    cleanup.callback(endpoint.close)
                    endpoint.directory = root / ("source-" + endpoint.allocation)
                    guest = AudioSourceGuest()
                    errors = cleanup.enter_context((root / "bash-error").open("wb"))  # atomic-write: exempt captures a child's output, read after it exits
                    bash = AudioProcessTree(errors)
                    cleanup.callback(bash.close)
                    bash.start(("/bin/bash", "--noprofile", "--norc"))
                    owner = ApplicationInstance("seedterm", "owned-audio-session", 1,
                        ProcessIdentity(bash.pid, birth(bash.pid)), 7, guest.observation_authority.capture())
                    source = audio_source.AudioSource.allocate(guest, owner, str(endpoint.directory), endpoint.allocation)
                    cleanup.callback(_audio_fixture_staged_source, source)
                    bridge = BashBridge(guest, owner, bash)
                    read_text = Path.read_text
                    def staged_text(path, *args, **kwargs):
                        text = read_text(path, *args, **kwargs)
                        if path.parent == Path(audio_source.__file__).parent:
                            if path.name == "audio_relay.py":
                                expected = 'PACTL_EXECUTABLE = "/usr/bin/pactl"'
                                if text.count(expected) != 1:
                                    raise AssertionError("the real relay executable endpoint changed")
                                return text.replace(expected, "PACTL_EXECUTABLE = " + repr(str(endpoint.client)))
                            if path.name == "audio_actor.py":
                                expected = 'serve(sys.argv[1], sys.argv[2], "/run/user/" + str(os.getuid()) + "/pulse/native")'
                                if text.count(expected) != 1:
                                    raise AssertionError("the real actor socket endpoint changed")
                                return text.replace(expected, 'serve(sys.argv[1], sys.argv[2], ' + repr(str(endpoint.socket)) + ')')
                        return text
                    terminal = WindowRef(owner)
                    bridge.require_native = mock.Mock(wraps=bridge.require_native)
                    if borrowed:
                        bridge.terminal_custody_record = mock.Mock(return_value=SimpleNamespace(terminal=terminal))
                    ledger = MarginLedger()
                    with mock.patch.object(Path, "read_text", staged_text), recording_margins(ledger):
                        result = source.start(bridge, Deadline.after(25),
                                              **({"borrowed_terminal": terminal} if borrowed else {}))
                    self.assertEqual(result["phase"], "installed")
                    # This controlled bridge validates Bash on submission too;
                    # only a fresh local lease adds AudioSource's own check.
                    self.assertEqual(bridge.require_native.call_count, 1 if borrowed else 2)
                    self.assertEqual(bridge.submissions, 1)
                    self.assertEqual(source.controller.process_owner.parent_pid, bash.pid)
                    self.assertTrue(source.controller.released)
                    self.assertIsNone(source.server.process_owner, "the controlled server remains borrowed")
                    self.assertTrue((endpoint.directory / "pulse-launch.py").is_file())
                    self.assertEqual(len(source.last["modules"]), 5)
                    self.assertGreaterEqual(ledger.samples(), 2)
                    with self._assert_no_ssh_commands(guest), self.assertRaises(StaleObservation):
                        source.start(bridge, Deadline.after(5))
                    source.retire(Deadline.after(20))
                    self._assert_restored_audio(endpoint)
                    self.assertTrue(source.controller.exited(Deadline.after(5)))
                    self.assertEqual(endpoint.errors, [])

    def test_readonly_startup_failure_cannot_invent_a_created_server_or_exhaust_known_owner_cleanup(self):
        with source_world(fault="missing-default") as world:
            with self.assertRaisesRegex(RuntimeError, "owned audio command failed"):
                world.source.command("INSTALL", Deadline.after(20))
            self.assertFalse(world.source.last["server_attempted"])
            self.assertEqual(world.source.last["pending_effects"], [])
            self.assertEqual(world.modules, {})
            world.source.retire(Deadline.after(10))
            self.assertTrue(world.source.resources_ended)
            self.assertTrue(world.source.controller.exited(Deadline.after(5)))
            self.assertFalse(any(world.source.server.owner_path in call for call in world.guest.commands))
            self.assertEqual(command_names(world), ["INSTALL", "RESTORE", "STOP"])
            self.assertEqual(world.defaults, ["original_sink", "original_source"])
            self.assertTrue(all(call[0] == "info" or call[:2] == ("--format=json", "info") for call in world.calls))
            self.assertEqual(world.errors, [])

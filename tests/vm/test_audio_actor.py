"""Actual actor/relay/state-file contracts with a controlled Pulse endpoint."""
from contextlib import contextmanager
import itertools
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

from audio_fixture_custody import AudioFixtureCustody, AudioSpawnGate
from directory_watch import await_path
from test_owned_process import LocalProcessGuest, birth
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.operation import Deadline, StaleObservation
from vm_acceptance.owned_process import OwnedProcessSource, launch_source
from vm_acceptance import audio_actor, audio_relay
import atomic_file


CLIENT = r'''
import json, os, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.connect(os.environ["PULSE_SERVER"].removeprefix("unix:"))
    stream.sendall(json.dumps(sys.argv[1:]).encode() + b"\n")
    data = bytearray()
    while not data.endswith(b"\n"):
        chunk = stream.recv(8192)
        if not chunk:
            raise RuntimeError("controlled Pulse endpoint lost the reply")
        data.extend(chunk)
    result = json.loads(data)
sys.stdout.write(result["stdout"])
sys.stderr.write(result.get("stderr", ""))
raise SystemExit(result["status"])
'''


class ActorWorld:
    def __init__(self, root, *, fault=None, external_actor=False):
        self.root = root
        self.fault = fault
        self.allocation = "a" * 32
        self.calls = []
        self.publications = []
        self.errors = []
        self.modules = {}
        self.next_module = 1
        self.defaults = ["original_sink", "original_source"]
        # module-always-sink's placeholder, as a server without a sound card
        # of its own has it: gone once another sink exists, and back a few
        # requests after the last one went.
        self.placeholder = fault in ("always-sink", "placeholder-never-returns")
        self.placeholder_returns = None
        if self.placeholder:
            self.defaults = ["auto_null", "auto_null.monitor"]
        self.release = threading.Event()
        self.held = threading.Event()
        #: Set whenever the endpoint holds a request or a background command
        #: ends: what `wait_held` wakes on.
        self.attention = threading.Event()
        self.end = threading.Event()
        self.workers = []
        self.spawn_gate = AudioSpawnGate()
        self.thread = None
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        with AudioFixtureCustody() as setup:
            setup.callback(self._close_endpoint)
            self.socket = root / "native"
            self.listener.bind(str(self.socket))
            self.listener.listen(4)
            self.listener.settimeout(.1)
            self.directory = root / ("actor-" + self.allocation)
            self.directory.mkdir(mode=0o700)
            self.client = root / "pactl"
            atomic_file.write_text(self.client, "#!" + sys.executable + "\n" + CLIENT)
            self.client.chmod(0o700)
            # Virtual clock only advances during server _sleep waits, so slow hosts never exhaust
            # command budgets while infinite waits still expire at the command's own budget.
            self.now = 0.0
            self.clock = audio_relay.AudioClock(lambda: self.now, self._sleep, real=False)
            self.actor = None if external_actor else audio_actor.AudioActor(
                self.directory, self.allocation, str(self.socket), tone_factory=mock.Mock(), clock=self.clock)
            self.thread = threading.Thread(target=self._serve)
            self.thread.start()
            setup.disarm()

    def _sleep(self, seconds):
        self.now += seconds

    def request(self, command, *, sequence=None):
        return dict(allocation=self.allocation,
                    sequence=self.actor.sequence + 1 if sequence is None else sequence,
                    command=command, seconds=10)

    def run(self, command):
        return self.actor.execute(self.request(command))

    def read(self):
        return audio_actor._read_json(self.directory / "state.json")

    def wait_held(self, worker, failures):
        """Until the endpoint holds the background command's request; the command
        ending first ends the wait at once, saying how. No real time bounds it."""
        while not self.held.is_set():
            if not worker.is_alive():
                raise AssertionError(f"the command ended before the endpoint held its request: {failures}")
            self.attention.wait()
            self.attention.clear()

    def background(self, command):
        failures = []
        def run():
            try:
                self.run(command)
            except BaseException as error:
                failures.append(error)
            finally:
                self.attention.set()
        thread = threading.Thread(target=run)
        self.workers.append(thread)
        self.spawn_gate.start_worker(thread)
        return thread, failures

    def _entities(self):
        sinks, sources = set(), set()
        for module in self.modules.values():
            for argument in module[1:]:
                if argument.startswith("sink_name="):
                    sinks.add(argument.removeprefix("sink_name="))
                if argument.startswith("source_name="):
                    sources.add(argument.removeprefix("source_name="))
        if self.placeholder:
            sinks.add("auto_null")
        return sinks, sources | {sink + ".monitor" for sink in sinks}

    def _follow_placeholder(self):
        if self.fault not in ("always-sink", "placeholder-never-returns"):
            return
        sinks, _sources = self._entities()
        if self.placeholder and sinks != {"auto_null"}:
            self.placeholder = False
        elif not self.placeholder and not sinks and self.placeholder_returns is None:
            self.placeholder_returns = 3
        elif self.placeholder_returns is not None and self.fault == "always-sink":
            self.placeholder_returns -= 1
            if self.placeholder_returns == 0:
                self.placeholder, self.placeholder_returns = True, None
        sinks, sources = self._entities()
        # The server chooses a default of its own for one that went away.
        if self.defaults[0] not in sinks:
            self.defaults[0] = min(sinks, default=None)
        if self.defaults[1] not in sources:
            self.defaults[1] = min(sources, default=None)

    def _response(self, arguments):
        self.calls.append(tuple(arguments))
        self.publications.append(self.read())
        output = self._answer(arguments)
        self._follow_placeholder()
        return output

    def _hold_request(self):
        self.held.set()
        self.attention.set()
        self.release.wait()

    def _answer(self, arguments):
        if arguments == ["info"]:
            return "read-only actual transport admission\n"
        if arguments == ["--format=json", "info"]:
            if self.fault == "missing-default":
                return json.dumps(dict(default_sink_name=self.defaults[0]))
            return json.dumps(dict(default_sink_name=self.defaults[0], default_source_name=self.defaults[1]))
        if arguments == ["list", "short", "modules"]:
            # Match pactl 16.1's normal short output. Its JSON module list
            # omits the index and cannot identify the actor's retained loads.
            return "".join(str(index) + "\t" + value[0] + "\t" + " ".join(value[1:]) + "\t\n"
                           for index, value in self.modules.items())
        if arguments == ["--format=json", "list", "short", "modules"]:
            return json.dumps([dict(name=value[0], argument=" ".join(value[1:]))
                               for value in self.modules.values()])
        if arguments == ["--format=json", "list", "clients"]:
            return json.dumps([{"properties": {"application.id": "org.seeddesk.Desktop"}}])
        if arguments[0] == "load-module":
            index = self.next_module
            self.next_module += 1
            self.modules[index] = tuple(arguments[1:])
            if (self.fault in ("hold-first-load", "unanswered-first-load") and index == 1) or (
                self.fault == "hold-playback-load" and index == 6
            ):
                self._hold_request()
                if self.fault == "unanswered-first-load":
                    return None
            if self.fault == "bad-index" and index == 1:
                return "unparseable-admitted-index\n"
            if self.fault == "lost-second-reply" and index == 2:
                return None
            return str(index) + "\n"
        if arguments[0] in ("set-default-sink", "set-default-source"):
            sink = arguments[0].endswith("sink")
            if (self.fault in ("always-sink", "placeholder-never-returns")
                    and arguments[1] not in self._entities()[0 if sink else 1]):
                return (1, "", "Failure: No such entity\n")
            self.defaults[0 if sink else 1] = arguments[1]
            return ""
        if arguments[0] == "unload-module":
            del self.modules[int(arguments[1])]
            return ""
        raise AssertionError("unexpected finite audio command: " + repr(arguments))

    def _serve(self):
        while not self.end.is_set():
            try:
                stream, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                if self.end.is_set():
                    return
                raise
            try:
                with stream:
                    data = bytearray()
                    while not data.endswith(b"\n"):
                        chunk = stream.recv(8192)
                        if not chunk:
                            break
                        data.extend(chunk)
                    if not data:
                        continue
                    output = self._response(json.loads(data))
                    if output is not None:
                        status, stdout, stderr = output if type(output) is tuple else (0, output, "")
                        stream.sendall(json.dumps(dict(status=status, stdout=stdout, stderr=stderr)).encode()
                                       + b"\n")
            except BaseException as error:
                self.errors.append(error)

    def close(self):
        self.release.set()
        # All callbacks run even if a worker cannot retire. The spawn gate
        # closes before joining, so no delayed Popen escapes child custody.
        with AudioFixtureCustody() as cleanup:
            cleanup.callback(self._close_endpoint)
            if self.actor is not None:
                cleanup.callback(self.actor.relay.retire_child, seconds=5)
            cleanup.callback(self.spawn_gate.close)

    def _close_endpoint(self):
        self.end.set()
        try:
            self.listener.close()
        finally:
            if self.thread is not None and self.thread.ident is not None:
                self.thread.join()


@contextmanager
def actor_world(*, fault=None):
    with tempfile.TemporaryDirectory() as directory, mock.patch.dict(
            os.environ, {"SEEDDESK_PROCESS_ALLOCATION": "a" * 32}):
        world = ActorWorld(Path(directory), fault=fault)
        with AudioFixtureCustody() as cleanup:
            cleanup.callback(world.close)
            with world.spawn_gate.bind(audio_actor, audio_relay), \
                    mock.patch.object(audio_relay, "PACTL_EXECUTABLE", str(world.client)):
                yield world


class AudioActorContracts(unittest.TestCase):
    @staticmethod
    def _module_row(document, kind="playback_tone"):
        return next(row for row in document["modules"] if row["kind"] == kind)

    @staticmethod
    def _call_count(world, verb):
        return sum(call[0] == verb for call in world.calls)

    def _assert_rejected_without_calls(self, world, command=None, *, pattern=None, request=None):
        before = tuple(world.calls)
        checker = self.assertRaisesRegex(ValueError, pattern) if pattern is not None else self.assertRaises(ValueError)
        with checker:
            if request is not None:
                world.actor.execute(request)
            else:
                world.run(command)
        self.assertEqual(tuple(world.calls), before)

    def test_the_actor_and_its_relay_end_no_answering_command_however_real_time_runs(self):
        """Verifies audio actor commands do not depend on a 10s wall-clock cap across pactl round
        trips by advancing the mocked clock 1 hour per reading, covering completion, missing-default
        failure, and server-dropped requests.
        """

        # The real clock, bound before the module's name is replaced below.
        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with mock.patch.object(audio_actor, "time", Clock()), mock.patch.object(audio_relay, "time", Clock()):
            for scenario in (self.test_real_relay_operations_publish_consumption_before_effect_and_restore_exact_defaults,
                             self.test_short_module_listing_preserves_foreign_modules_and_returned_load_indices,
                             self.test_a_displaced_default_that_never_returns_fails_restoration_by_its_deadline):
                with self.subTest(scenario.__name__):
                    scenario()
            with self.subTest("unanswered"), actor_world(fault="unanswered-first-load") as world:
                worker, failures = world.background("INSTALL")
                world.wait_held(worker, failures)
                world.release.set()
                worker.join()
                self.assertEqual(len(failures), 1, failures)
                self.assertNotIn("budget", str(failures[0]))
                self.assertEqual(world.read()["command_state"], "failed")

    def test_refused_module_listing_retains_exact_delimiters_with_explicit_coverage(self):
        details = json.dumps([dict(name="module-null-sink", argument="sink_name=fixture")])
        for reply in ("17\tmodule-null-sink\tsink_name=fixture\tforeign\n", "prefix\n" + "x" * 5000 + "\nsuffix"):
            with self.subTest(characters=len(reply)), actor_world() as world:
                world.actor._admit_server(world.now + 10)
                with mock.patch.object(world, "_answer", side_effect=[reply, details]), \
                        self.assertRaisesRegex(ValueError, "Pulse published an ambiguous or malformed module identity"):
                    world.actor._read_modules(world.now + 10)
                evidence = json.dumps(dict(short=reply, details=details))
                record = world.read()["module_listing_refusal"]
                self.assertEqual(record["characters"], len(evidence))
                self.assertEqual(record["step_sequence"], world.actor.step_sequence)
                self.assertEqual(record["peer"], dict(pid=os.getpid(),
                    start_ticks=audio_relay._birth(os.getpid()), uid=os.getuid()))
                self.assertIs(record["truncated"], len(evidence) > 4096)
                if len(evidence) <= 4096:
                    self.assertEqual(record["stdout"], evidence)
                else:
                    self.assertEqual(record["prefix"], evidence[:2048])
                    self.assertEqual(record["suffix"], evidence[-2048:])
                    self.assertNotIn("stdout", record)
                self.assertEqual(world.calls, [("info",), ("list", "short", "modules"),
                                               ("--format=json", "list", "short", "modules")])
                self.assertEqual(world.modules, {})

    def test_paired_module_records_keep_explicit_indices_and_exact_multiline_arguments(self):
        arguments = 'sink_name=fixture sink_properties="device.description=Owned sink"'
        # The native PipeWire listing contains SPA blocks, including tabbed
        # indentation and comment text which is not shell argument syntax.
        spa = '{\n nice.level = -11\n # "comment\n\t}\t\n37\trow-like argument text'
        rows = ('71\tmodule-null-sink\t' + arguments + '\t\n'
                '0\tmodule-device-restore\t\t\n'
                '4\tlibpipewire-module-rt\t' + spa + '\t\n')
        details = json.dumps([
            dict(name="module-null-sink", argument=arguments),
            dict(name="module-device-restore", argument=""),
            dict(name="libpipewire-module-rt", argument=spa),
        ])
        self.assertEqual(audio_actor._modules(rows, details), {
            71: ("module-null-sink", arguments),
            0: ("module-device-restore", ""),
            4: ("libpipewire-module-rt", spa),
        })
        self.assertEqual(audio_actor._modules("", "[]"), {})
        self.assertTrue(audio_actor._module_matches(("module-null-sink", arguments),
            ("module-null-sink", "sink_name=fixture", "sink_properties=device.description=Owned sink")))
        for actual in (None, ("module-sine", arguments), ("module-null-sink", '"unterminated'),
                       ("module-null-sink", "sink_name=foreign")):
            self.assertFalse(audio_actor._module_matches(actual, ("module-null-sink", "sink_name=fixture")))

    def test_paired_module_records_refuse_malformed_missing_or_duplicate_identities(self):
        valid = "17\tmodule-null-sink\tsink_name=fixture\t\n"
        details = json.dumps([dict(name="module-null-sink", argument="sink_name=fixture")])
        invalid = [
            # The pinned client's JSON has no index. Neither array position
            # nor a separate name match can invent that missing identity.
            json.dumps([dict(name="module-null-sink", argument="sink_name=fixture",
                             usage_counter="0", properties={})]),
            valid + valid, valid + "17\tmodule-sine\tfrequency=440\t\n",
            "17\tmodule-null-sink\tsink_name=fixture\n",
            "17\tmodule-null-sink\tsink_name=fixture\tforeign\n",
            "17\t\tsink_name=fixture\t\n", "17\tmodule-null-sink\t\"unterminated\t\n",
            "17\tmodule-null-sink\t" + "x" * 4097 + "\t\n",
            "17\tmodule-null-sink\tsink_name=fixture\x00\t\n",
            "\n", valid * 1025,
        ]
        invalid.extend(index + "\tmodule-null-sink\tsink_name=fixture\t\n"
                       for index in ("", "true", "1.0", "-1", "+1", "01", "１", "4294967296"))
        for rows in invalid:
            with self.subTest(rows=rows[:100]), self.assertRaises(ValueError):
                audio_actor._modules(rows, details)
        invalid_details = [
            "{}", "null", "true", "[]", "[{}]", "[{\"name\":true,\"argument\":\"\"}]",
            json.dumps([dict(name="module-null-sink", argument=True)]),
            json.dumps([dict(name="module-null-sink", argument=None)]),
            json.dumps([dict(name="module-null-sink", argument="sink_name=changed")]),
            json.dumps([dict(name="module-null-sink", argument="sink_name=fixture", index=17)]),
            '[{"name":"foreign","name":"module-null-sink","argument":"sink_name=fixture"}]',
            details[:-1] + "," + details[1:],
            json.dumps([dict(name="module-null-sink", argument="x" * 4097)]),
            json.dumps([dict(name="module-null-sink", argument="sink_name=fixture\x00")]),
            json.dumps([dict(name="module-null-sink", argument="sink_name=fixture")] * 1025),
        ]
        for metadata in invalid_details:
            with self.subTest(details=metadata[:100]), self.assertRaises(ValueError):
                audio_actor._modules(valid, metadata)
        # Two real indices must still be distinct, and neither reordered
        # observations nor omitted records can lend identity to another load.
        second = "18\tmodule-sine\tfrequency=440\t\n"
        other = dict(name="module-sine", argument="frequency=440")
        both = json.dumps([dict(name="module-null-sink", argument="sink_name=fixture"), other])
        for listing in (valid + valid, valid + second.replace("18\t", "17\t"), second + valid,
                        valid + second + "\n", valid):
            with self.subTest(listing=listing), self.assertRaises(ValueError):
                audio_actor._modules(listing, both)

    def test_short_module_listing_preserves_foreign_modules_and_returned_load_indices(self):
        with actor_world() as world:
            world.modules[99] = ("module-device-restore",)
            spa = '{\n nice.level = -11\n\trt.prio = 88\n}'
            world.modules[101] = ("libpipewire-module-rt", spa)
            world.next_module = 17
            installed = world.run("INSTALL")
            self.assertEqual([row["index"] for row in installed["modules"]], [17, 18, 19, 20, 21])
            world.run("OBSERVE")
            self.assertTrue(world.run("RESTORE")["restored"])
            self.assertEqual(world.modules, {99: ("module-device-restore",),
                                            101: ("libpipewire-module-rt", spa)})
            self.assertEqual({call for call in world.calls if call[0] == "unload-module"},
                             {("unload-module", str(index)) for index in (17, 18, 19, 20, 21)})
            self.assertTrue(any(call == ("list", "short", "modules") for call in world.calls))
            self.assertTrue(any(call == ("--format=json", "list", "short", "modules") for call in world.calls))
            self.assertTrue(world.run("STOP")["stopped"])
            self.assertEqual(world.errors, [])

    def test_silence_and_new_playback_keep_exact_modules_defaults_and_one_use_commands(self):
        with actor_world() as world:
            installed = world.run("INSTALL")
            old = self._module_row(installed)["index"]
            self._assert_rejected_without_calls(world, "PLAYBACK", pattern="current lifecycle")
            silence = world.run("SILENCE")
            self.assertNotIn(old, world.modules)
            self.assertEqual(silence["current"], ("sd_" + world.allocation + "_silence", world.actor._names()[1]))
            self._assert_rejected_without_calls(world, "SILENCE", pattern="current lifecycle")
            playback = world.run("PLAYBACK")
            new = self._module_row(playback)["index"]
            self.assertNotEqual(new, old)
            self.assertEqual(playback["current"], world.actor._names())
            self.assertEqual(len(world.modules), 5)
            self._assert_rejected_without_calls(world, "PLAYBACK", pattern="current lifecycle")
            self.assertTrue(world.run("RESTORE")["restored"])
            self.assertEqual(world.defaults, ["original_sink", "original_source"])
            self.assertEqual(world.modules, {})
            self.assertTrue(world.run("STOP")["stopped"])

    def test_delayed_new_playback_cannot_reuse_the_unloaded_module_receipt(self):
        with actor_world(fault="hold-playback-load") as world:
            world.run("INSTALL")
            world.run("SILENCE")
            worker, failures = world.background("PLAYBACK")
            world.wait_held(worker, failures)
            pending = world.read()
            self.assertEqual((pending["sequence"], pending["command"], pending["command_state"]),
                             (3, "PLAYBACK", "pending"))
            old = self._module_row(pending)
            self.assertEqual((old["index"], old["state"]), (5, "removed"))
            self.assertIn("load:playback_tone", pending["pending_effects"])
            world.release.set()
            worker.join()
            self.assertEqual(failures, [])
            completed = world.read()
            self.assertEqual(completed["command_state"], "completed")
            new = self._module_row(completed)
            self.assertEqual((new["index"], new["state"]), (6, "live"))
            self.assertEqual(completed["pending_effects"], [])
            world.run("RESTORE")
            world.run("STOP")

    def test_cleanup_from_silence_restores_defaults_without_restarting_playback(self):
        with actor_world() as world:
            world.run("INSTALL")
            world.run("SILENCE")
            world.run("RESTORE")
            self.assertEqual(world.defaults, ["original_sink", "original_source"])
            self.assertEqual(world.modules, {})
            self.assertEqual(self._call_count(world, "load-module"), 5)
            world.run("STOP")

    def test_silence_refuses_replaced_module_before_unloading_anything(self):
        with actor_world() as world:
            world.run("INSTALL")
            world.modules[4] = ("module-null-sink", "sink_name=foreign")
            with self.assertRaisesRegex(RuntimeError, "changed identity"):
                world.run("SILENCE")
            self.assertEqual(self._call_count(world, "unload-module"), 0)
            with self.assertRaisesRegex(RuntimeError, "different module"):
                world.run("RESTORE")
            self.assertEqual(world.modules, {4: ("module-null-sink", "sink_name=foreign")})
            self.assertEqual(world.defaults, ["original_sink", "original_source"])
            self.assertFalse(world.run("STOP")["restored"])

    def test_real_relay_operations_publish_consumption_before_effect_and_restore_exact_defaults(self):
        with actor_world() as world:
            installed = world.run("INSTALL")
            self.assertEqual(installed["phase"], "installed")
            self.assertEqual(len(installed["modules"]), 5)
            self.assertEqual(world.run("OBSERVE")["current"], world.actor._names())
            restored = world.run("RESTORE")
            self.assertTrue(restored["restored"])
            self.assertEqual(world.defaults, ["original_sink", "original_source"])
            self.assertEqual(world.modules, {})
            stopped = world.run("STOP")
            self.assertTrue(stopped["stopped"])
            self.assertTrue(stopped["restored"])
            self.assertIsNone(world.actor.server_child, "observing a borrowed server must not acquire a child")
            self.assertIsNone(world.actor.relay.pending_child)
            for call, publication in zip(world.calls, world.publications):
                if call[0] in {"load-module", "unload-module", "set-default-sink", "set-default-source"}:
                    self.assertEqual(publication["command_state"], "pending")
                    self.assertEqual(publication["step"]["state"], "pending")
                    self.assertTrue(publication["pending_effects"])
            self.assertEqual(world.errors, [])

    def test_unparseable_admitted_load_is_not_replayed_or_erased_by_stopping_the_actor(self):
        with actor_world(fault="bad-index") as world:
            with self.assertRaisesRegex(ValueError, "module index"):
                world.run("INSTALL")
            self.assertEqual(world.read()["pending_effects"], ["load:system_sink"])
            self._assert_rejected_without_calls(world, "INSTALL")
            with self.assertRaisesRegex(RuntimeError, "retains an effect"):
                world.run("RESTORE")
            stopped = world.run("STOP")
            self.assertTrue(stopped["stopped"])
            self.assertFalse(stopped["restored"])
            self.assertEqual(stopped["pending_effects"], ["load:system_sink"])
            self.assertEqual(len(world.modules), 1)
            self.assertEqual(self._call_count(world, "load-module"), 1)
            self.assertEqual(self._call_count(world, "unload-module"), 0)
            self.assertEqual(world.errors, [])

    def test_lost_second_reply_retains_first_index_and_attempts_its_cleanup_independently(self):
        with actor_world(fault="lost-second-reply") as world:
            with self.assertRaises(audio_relay.RelayUncertain):
                world.run("INSTALL")
            failed = world.read()
            self.assertEqual([value["index"] for value in failed["modules"]], [1])
            self.assertEqual(failed["pending_effects"], ["load:silent_sink"])
            with self.assertRaisesRegex(RuntimeError, "retains an effect"):
                world.run("RESTORE")
            self.assertEqual(set(world.modules), {2})
            self.assertEqual(self._call_count(world, "load-module"), 2)
            self.assertEqual([call for call in world.calls if call[0] == "unload-module"], [("unload-module", "1")])
            self.assertFalse(world.run("STOP")["restored"])
            self.assertEqual(world.errors, [])

    def test_foreign_default_does_not_block_other_cleanup_or_become_restoration_success(self):
        with actor_world() as world:
            world.run("INSTALL")
            world.defaults[0] = "unrelated_default"
            with self.assertRaisesRegex(RuntimeError, "unrelated default"):
                world.run("RESTORE")
            self.assertEqual(world.defaults, ["unrelated_default", "original_source"])
            self.assertEqual(world.modules, {})
            self.assertEqual(self._call_count(world, "unload-module"), 5)
            stopped = world.run("STOP")
            self.assertTrue(stopped["stopped"])
            self.assertFalse(stopped["restored"])
            self.assertEqual(world.errors, [])

    def test_a_placeholder_default_the_fixture_displaced_is_restored_once_the_server_returns_it(self):
        with actor_world(fault="always-sink") as world:
            installed = world.run("INSTALL")
            self.assertEqual(list(installed["original"]), ["auto_null", "auto_null.monitor"])
            self.assertFalse(world.placeholder)
            world.run("OBSERVE")
            restored = world.run("RESTORE")
            self.assertTrue(restored["restored"])
            self.assertEqual(restored["pending_effects"], [])
            self.assertEqual(world.defaults, ["auto_null", "auto_null.monitor"])
            self.assertEqual(world.modules, {})
            self.assertIn(("set-default-sink", "auto_null"), world.calls)
            self.assertEqual(world.errors, [])

    def test_a_displaced_default_that_never_returns_fails_restoration_by_its_deadline(self):
        with actor_world(fault="placeholder-never-returns") as world:
            world.run("INSTALL")
            with self.assertRaisesRegex(RuntimeError, "original default sink never returned"):
                world.run("RESTORE")
            self.assertEqual(world.modules, {})
            self.assertFalse(world.read()["restored"])

    def test_lost_caller_reply_follows_the_same_pending_command_without_repeating_input(self):
        with actor_world(fault="hold-first-load") as world:
            worker, errors = world.background("INSTALL")
            world.wait_held(worker, errors)
            pending = world.read()
            self.assertEqual((pending["sequence"], pending["command_state"]), (1, "pending"))
            self.assertEqual(pending["pending_effects"], ["load:system_sink"])
            # A fresh read stands for the caller whose initial transport reply
            # was lost. It consumes the actor's actual publication, not a new
            # command or a fabricated receiver revision.
            self.assertEqual(world.read(), pending)
            world.release.set()
            worker.join()
            self.assertEqual(errors, [])
            complete = world.read()
            self.assertEqual((complete["sequence"], complete["command_state"]), (1, "completed"))
            self._assert_rejected_without_calls(world, request=world.request("INSTALL", sequence=1))
            self.assertEqual(self._call_count(world, "load-module"), 5)
            world.run("RESTORE")
            world.run("STOP")
            self.assertEqual(world.errors, [])

    def test_missing_default_and_foreign_or_out_of_order_mailbox_never_authorize_input(self):
        with actor_world() as world:
            for request in ({**world.request("INSTALL"), "allocation": "b" * 32},
                            world.request("INSTALL", sequence=2), world.request("OBSERVE")):
                with self.subTest(request=request):
                    with self.assertRaises(ValueError):
                        world.actor.execute(request)
            self.assertEqual(world.calls, [])
            self.assertEqual(world.read()["sequence"], 0)
            for value in ({}, {"default_sink_name": None}, {"default_source_name": None}):
                with self.subTest(value=value):
                    with self.assertRaises(ValueError):
                        audio_actor._info(json.dumps(value))
            self.assertEqual(audio_actor._info(json.dumps(dict(default_sink_name=None, default_source_name=None))),
                             (None, None))
            self.assertTrue(world.run("STOP")["restored"])
            self.assertEqual(world.errors, [])


    def test_created_server_stays_held_until_host_admission_and_retires_before_readiness(self):
        allocation = "a" * 32
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(
                os.environ, {"SEEDDESK_PROCESS_ALLOCATION": allocation}):
            root = Path(directory)
            state = root / "actor"
            state.mkdir()
            owner_path = state / ("pulse-owner-" + allocation + ".json")
            release_path = state / ("pulse-release-" + allocation)
            marker = root / "initialized"
            body = ("import os, signal, sys; from pathlib import Path; "
                    "target=Path(sys.argv[1]); temporary=target.with_suffix('.pending'); "
                    "temporary.write_text('initialized'); os.replace(temporary,target); signal.pause()")
            atomic_file.write_text(state / "pulse-launch.py", launch_source(
                (sys.executable, "-c", body, str(marker)), allocation,
                str(owner_path), str(release_path), seconds=10))
            actor = audio_actor.AudioActor(state, allocation, str(root / "pulse" / "native"), tone_factory=mock.Mock())
            guest = LocalProcessGuest()
            terminal = ApplicationInstance("seedterm", "owned-process-session", 1,
                ProcessIdentity(os.getpid(), birth(os.getpid())), 7, guest.observation_authority.capture())
            source = OwnedProcessSource(guest, terminal, allocation, str(owner_path), str(release_path))
            failures = []
            def install():
                try:
                    actor.execute(dict(allocation=allocation, sequence=1, command="INSTALL", seconds=10))
                except BaseException as error:
                    failures.append(error)
            gate = AudioSpawnGate()
            with gate.bind(audio_actor, audio_relay), AudioFixtureCustody() as cleanup:
                cleanup.callback(actor.relay.retire_child, seconds=5)
                cleanup.callback(gate.close)
                worker = threading.Thread(target=install)
                gate.start_worker(worker)
                owner = source.await_owner(Deadline.after(10))
                self.assertEqual(owner.parent_pid, os.getpid())
                self.assertFalse(marker.exists(), "Pulse initialization preceded host owner admission")
                self.assertFalse(release_path.exists())
                with self.assertRaises(StaleObservation):
                    source.status(Deadline.after(10))
                source.release(Deadline.after(10))
                deadline = Deadline.after(10)
                try:
                    await_path(marker, seconds=deadline.remaining)
                except TimeoutError:
                    deadline.check("observing the released controlled server initializer")
                    raise
                self.assertEqual(marker.read_text(), "initialized")
                self.assertFalse((root / "pulse" / "native").exists())
                source.terminate(Deadline.after(10))
                worker.join(12)
                self.assertFalse(worker.is_alive())
                self.assertEqual(len(failures), 1)
                self.assertIsInstance(failures[0], RuntimeError)
                self.assertEqual(actor.phase, "failed")
                self.assertTrue(source.exited(Deadline.after(10)))
                self.assertIsNone(actor.relay.pending_child)
                stopped = actor.execute(dict(allocation=allocation, sequence=2, command="STOP", seconds=10))
                self.assertTrue(stopped["stopped"])
                self.assertTrue(stopped["restored"])
            # Gate closure fences all spawns before joining and retains even
            # a child whose producer assignment/publication did not complete.
            child = actor.server_child
            if child is not None:
                self.assertIsNotNone(child.poll())


    def test_actual_load_cancellation_consumes_the_command_and_keeps_its_unknown_effect(self):
        with actor_world() as world:
            receive = audio_relay._receive
            interrupted = []
            def cancel(stream, limit, credentials):
                value = receive(stream, limit, credentials)
                if value and credentials[0] == os.getpid() and world.calls[-1][0] == "load-module":
                    interrupted.append(world.calls[-1])
                    raise KeyboardInterrupt("controlled cancellation after actual module admission")
                return value
            with mock.patch.object(audio_relay, "_receive", cancel):
                with self.assertRaisesRegex(KeyboardInterrupt, "actual module admission"):
                    world.run("INSTALL")
            observed = world.read()
            self.assertEqual(observed["sequence"], 1)
            self.assertEqual(observed["command_state"], "failed")
            self.assertEqual(observed["consumed"], ["INSTALL"])
            self.assertEqual(observed["step"]["state"], "unknown")
            self.assertEqual(observed["pending_effects"], ["load:system_sink"])
            self.assertEqual(len(world.modules), 1)
            self.assertEqual(len(interrupted), 1)
            self.assertIsNone(world.actor.relay.pending_child)
            self._assert_rejected_without_calls(world, "INSTALL")
            self.assertFalse(world.run("STOP")["restored"])
            self.assertEqual(world.errors, [])

"""Finite guest audio owner consuming each mailbox command/mutation once; staged beside
audio_relay.py and started via the shared held-exec owner. Ordinary scenarios receive only their
issued Audio fixture reference.
"""
from __future__ import annotations

from dataclasses import asdict
import json
import math
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import time
import uuid
from audio_tone import ToneFeeders

if globals().get("__package__"):
    from .audio_relay import REAL_CLOCK, AudioClock, PactlRelay, PulsePeer, RelayUncertain, _birth
else:
    from audio_relay import REAL_CLOCK, AudioClock, PactlRelay, PulsePeer, RelayUncertain, _birth


MAX_SEQUENCE = (1 << 64) - 1
MAX_MAILBOX_BYTES = 65536
COMMANDS = frozenset({"INSTALL", "OBSERVE", "SILENCE", "PLAYBACK", "RESTORE", "STOP"})
MODULE_KINDS = ("system_sink", "silent_sink", "microphone_tone", "playback_source", "playback_tone")
NO_SUCH_ENTITY = "Failure: No such entity"


def _atomic_json(path, value):
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    if len(encoded) > MAX_MAILBOX_BYTES:
        raise ValueError("the finite audio record exceeds its bound")
    temporary = path.with_name(path.name + "." + uuid.uuid4().hex + ".pending")
    try:
        with temporary.open("xb") as stream:
            stream.write(encoded)
        temporary.chmod(0o600)
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def _read_json(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > MAX_MAILBOX_BYTES:
            raise ValueError("the audio mailbox record is not a bounded regular file")
        data = stream.read(MAX_MAILBOX_BYTES + 1)
    if len(data) > MAX_MAILBOX_BYTES:
        raise ValueError("the audio mailbox record grew beyond its bound")
    return json.loads(data)


def _name(value):
    if value is not None and (type(value) is not str or not value
            or len(value.encode()) > 1024 or not value.isprintable()):
        raise ValueError("Pulse did not publish a complete bounded default name")
    return value


def _info(text):
    value = json.loads(text)
    if (type(value) is not dict or "default_sink_name" not in value
            or "default_source_name" not in value):
        raise ValueError("Pulse did not explicitly publish both current defaults")
    return (_name(value["default_sink_name"]), _name(value["default_source_name"]))


def _modules(text, details):
    # pactl JSON omits indices while short text prints PipeWire SPA args verbatim (tabs/newlines).
    # Frame each text record with escaped JSON fields from the same server, keeping the explicit
    # text index rather than inferring from position (pulseaudio src/utils/pactl.c).
    def unique_fields(pairs):
        value = {}
        for key, item in pairs:
            if key in value:
                raise ValueError("Pulse published an ambiguous or malformed module identity")
            value[key] = item
        return value

    rows = json.loads(details, object_pairs_hook=unique_fields)
    if type(rows) is not list or len(rows) > 1024:
        raise ValueError("Pulse did not publish its bounded module list")
    result = {}
    offset = 0
    for row in rows:
        if type(row) is not dict or set(row) != {"name", "argument"}:
            raise ValueError("Pulse published an ambiguous or malformed module identity")
        name, arguments = row["name"], row["argument"]
        # pactl encodes a missing native argument as an empty string in both
        # formats, so neither identity field needs an absent-value fallback.
        if (type(name) is not str or not name or not name.isprintable()
                or type(arguments) is not str
                or "\x00" in name or "\x00" in arguments
                or len(name.encode()) + len(arguments.encode()) > 4096):
            raise ValueError("Pulse published an ambiguous or malformed module identity")
        index = re.match(r"(0|[1-9][0-9]{0,9})\t", text[offset:])
        if (index is None or int(index[1]) > 0xffffffff or int(index[1]) in result):
            raise ValueError("Pulse published an ambiguous or malformed module identity")
        offset += index.end()
        record = name + "\t" + arguments + "\t\n"
        if not text.startswith(record, offset):
            raise ValueError("Pulse published an ambiguous or malformed module identity")
        offset += len(record)
        result[int(index[1])] = (name, arguments)
    if offset != len(text):
        raise ValueError("Pulse published an ambiguous or malformed module identity")
    return result


def _module_matches(actual, expected):
    if actual is None or actual[0] != expected[0]:
        return False
    # Only our admitted Pulse modules use shell-style argument words; foreign
    # SPA configurations retain their exact bytes without that interpretation.
    try:
        return tuple(shlex.split(actual[1])) == tuple(expected[1:])
    except ValueError:
        return False


def _desktop_joined(text):
    value = json.loads(text)
    if type(value) is not list or len(value) > 1024:
        raise ValueError("Pulse did not publish its bounded client list")
    for row in value:
        if type(row) is not dict or type(row.get("properties")) is not dict:
            raise ValueError("Pulse did not publish complete client properties")
    return any(row["properties"].get("application.id") == "org.seeddesk.Desktop" for row in value)


class AudioActor:
    """One allocation retains its own children and a borrowed-or-created server."""

    def __init__(self, directory, allocation, socket_path, *, tone_factory=ToneFeeders,
                 clock: AudioClock = REAL_CLOCK):
        if (type(allocation) is not str or re.fullmatch(r"[0-9a-f]{32}", allocation) is None
                or os.environ.get("SEEDDESK_PROCESS_ALLOCATION") != allocation):
            raise ValueError("the audio actor requires its admitted held-exec allocation")
        self.directory = Path(directory)
        self.allocation = allocation
        self.socket_path = Path(socket_path)
        #: The real clock in a guest; a host test's own when it drives the actor
        #: in process, so its outcome never depends on how fast the machine is.
        self.clock = clock
        if not self.directory.is_dir() or not self.socket_path.is_absolute():
            raise ValueError("the audio actor requires its private directory and absolute Pulse socket")
        parent = os.getppid()
        self.owner = dict(allocation=allocation, pid=os.getpid(), start_ticks=_birth(os.getpid()),
                          parent_pid=parent, parent_start_ticks=_birth(parent))
        self.peer = None
        self.created = None
        self.server_child = None
        self.tones = tone_factory(self.directory, (("microphone.fifo", 440), ("playback.fifo", 880)))
        self.server_attempted = False
        self.created_directory = None
        self.sequence = 0
        self.command = None
        self.command_state = "idle"
        self.phase = "idle"
        self.step_sequence = 0
        self.step = None
        self.pending_effects = set()
        self.modules = {}
        self.original = None
        self.current = None
        self.joined = False
        self.install_consumed = False
        self.silence_consumed = False
        self.playback_consumed = False
        self.restore_consumed = False
        self.failures = []
        self.module_listing_refusal = None
        self.stopped = False
        self.restored = False
        self.stop_consumed = False
        self._publish()
        relay_directory = self.directory / "relay"
        relay_directory.mkdir(mode=0o700)
        self.relay = PactlRelay(relay_directory, str(self.socket_path), clock=clock)

    def snapshot(self):
        return {**self.owner, "sequence": self.sequence, "command": self.command,
                "command_state": self.command_state, "phase": self.phase,
                "server": None if self.peer is None else asdict(self.peer), "created": self.created,
                "server_attempted": self.server_attempted,
                "socket": str(self.socket_path), "created_directory": self.created_directory, "step": self.step,
                "pending_effects": sorted(self.pending_effects),
                "consumed": [name for name, consumed in (("INSTALL", self.install_consumed),
                    ("SILENCE", self.silence_consumed), ("PLAYBACK", self.playback_consumed),
                    ("RESTORE", self.restore_consumed), ("STOP", self.stop_consumed)) if consumed],
                "modules": list(self.modules.values()), "original": self.original,
                "current": self.current, "desktop_joined": self.joined,
                "failures": self.failures, "module_listing_refusal": self.module_listing_refusal,
                "stopped": self.stopped, "restored": self.restored}

    def _publish(self):
        _atomic_json(self.directory / "state.json", self.snapshot())

    def _publish_failure(self, error):
        try:
            self._publish()
        except BaseException as publication:
            error.add_note("the audio failure publication also failed: " + str(publication))

    def _remaining(self, end):
        remaining = end - self.clock.monotonic()
        if remaining <= 0:
            raise TimeoutError("the finite audio command exhausted its original budget")
        return remaining

    def _call(self, label, arguments, end, *, effect=None, admit=False):
        if self.step_sequence == MAX_SEQUENCE:
            raise OverflowError("the audio allocation exhausted its command sequence")
        self.step_sequence += 1
        self.step = {"sequence": self.step_sequence, "label": label, "state": "pending"}
        if effect is not None:
            self.pending_effects.add(effect)
        # A crash/cancellation/lost reply after this publication retains the
        # possible effect. The host cannot turn a missing reply into replay.
        self._publish()
        attempted = False
        try:
            seconds = self._remaining(end)
            attempted = True
            reply = self.relay.run(arguments, expected=None if admit else self.peer, seconds=seconds)
        except BaseException as error:
            refused = not attempted or isinstance(error, RelayUncertain) and not error.forwarded
            self.step["state"] = "refused" if refused else "unknown"
            if refused and effect is not None:
                self.pending_effects.discard(effect)
            self._publish_failure(error)
            raise
        self.step["state"] = "completed"
        # Semantic adoption (e.g. parsing a returned module index) clears the
        # effect only after its exact result has entered this actor's state.
        self._publish()
        return reply

    def _adopt(self, effect):
        self.pending_effects.discard(effect)
        self._publish()

    def _spec(self, kind):
        prefix = "sd_" + self.allocation
        # These synthetic sources share an exact sample rate. Keep the normal
        # loopback transport buffer and do not apply hardware clock correction.
        return {
            "system_sink": ("module-null-sink", "sink_name=" + prefix + "_system", "rate=48000"),
            "silent_sink": ("module-null-sink", "sink_name=" + prefix + "_silence", "rate=48000"),
            "microphone_tone": ("module-pipe-source", "source_name=" + prefix + "_mic",
                                "file=" + str(self.directory / "microphone.fifo"), "format=s16le", "rate=48000", "channels=2"),
            "playback_source": ("module-pipe-source", "source_name=" + prefix + "_playback",
                                "file=" + str(self.directory / "playback.fifo"), "format=s16le", "rate=48000", "channels=2"),
            "playback_tone": ("module-loopback", "source=" + prefix + "_playback",
                              "sink=" + prefix + "_system", "latency_msec=200", "adjust_time=0"),
        }[kind]

    def _names(self):
        return ("sd_" + self.allocation + "_system", "sd_" + self.allocation + "_mic")

    def _server_ended(self):
        if self.peer is None:
            return False
        try:
            return _birth(self.peer.pid) != self.peer.start_ticks
        except (FileNotFoundError, ProcessLookupError):
            return True

    def _admit_server(self, end):
        if not self.socket_path.exists():
            parent = self.socket_path.parent
            if not parent.exists():
                parent.mkdir(mode=0o700)
                metadata = parent.lstat()
                self.created_directory = (metadata.st_dev, metadata.st_ino)
            self.step_sequence += 1
            self.step = {"sequence": self.step_sequence, "label": "create_server", "state": "pending"}
            self.server_attempted = True
            self._publish()
            # Host stages the held-exec source with finite argv, admitting this exact prefix and
            # releasing before Pulse init so early parent death cannot orphan an unadmitted server.
            # Pulse logs stderr to pulse.log, whose tail the host reads on failure.
            with (self.directory / "pulse.log").open("ab") as log:
                child = subprocess.Popen(("/usr/bin/python3", str(self.directory / "pulse-launch.py")),
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log)
            self.server_child = child
            owner_path = self.directory / ("pulse-owner-" + self.allocation + ".json")
            while True:
                self._remaining(end)
                if child.poll() is not None:
                    raise RuntimeError("the held Pulse prefix exited before ownership admission")
                try:
                    owner = _read_json(owner_path)
                    break
                except FileNotFoundError:
                    self.clock.sleep(min(.02, self._remaining(end)))
            expected = dict(allocation=self.allocation, pid=child.pid, start_ticks=_birth(child.pid),
                            parent_pid=self.owner["pid"], parent_start_ticks=self.owner["start_ticks"])
            if owner != expected:
                raise RuntimeError("the held Pulse owner record names another process or parent")
            self.created = owner
            self._publish()
            # Only the finite host owner publishes the shared release file.
            # The actor never treats its own child PID observation as permission
            # to release the source or to transfer a host cleanup capability.
            while not self.socket_path.exists():
                if child.poll() is not None:
                    raise RuntimeError("the owned cardless Pulse server exited before its listener appeared")
                self.clock.sleep(min(.02, self._remaining(end)))
        if not stat.S_ISSOCK(self.socket_path.lstat().st_mode):
            raise ValueError("the Pulse endpoint is not a Unix socket")
        reply = self._call("admit_server", ("info",), end, admit=True)
        if self.created is not None and reply.peer != PulsePeer(
                self.created["pid"], self.created["start_ticks"], os.getuid()):
            raise RuntimeError("another Pulse server won the socket; the created process remains owned")
        self.peer = reply.peer
        self._publish()

    def _read_defaults(self, end):
        result = _info(self._call("read_defaults", ("--format=json", "info"), end).stdout)
        self.current = result
        self._publish()
        return result

    def _read_modules(self, end):
        reply = self._call("read_modules", ("list", "short", "modules"), end)
        details = self._call("read_module_details", ("--format=json", "list", "short", "modules"), end)
        try:
            return _modules(reply.stdout, details.stdout)
        except ValueError as error:
            # Keep exact delimiters from the authenticated peer, rather than
            # spending another VM run to learn which published row was refused.
            text = json.dumps({"short": reply.stdout, "details": details.stdout})
            self.module_listing_refusal = dict(characters=len(text), truncated=len(text) > 4096,
                                               step_sequence=self.step_sequence, peer=asdict(reply.peer))
            if len(text) <= 4096:
                self.module_listing_refusal["stdout"] = text
            else:
                self.module_listing_refusal.update(prefix=text[:2048], suffix=text[-2048:])
            self._publish_failure(error)
            raise

    def _observe(self, end):
        self._read_defaults(end)
        actual = self._read_modules(end)
        for value in self.modules.values():
            if value["state"] == "live" and not _module_matches(
                    actual.get(value["index"]), value["arguments"]):
                raise RuntimeError("an admitted audio module disappeared or changed identity")
        self.joined = _desktop_joined(self._call(
            "read_clients", ("--format=json", "list", "clients"), end).stdout)
        self._publish()

    def _install(self, end):
        self._admit_server(end)
        self.original = self._read_defaults(end)
        self._publish()
        for kind in MODULE_KINDS:
            self._load_module(kind, end)
        self.tones.start()
        for kind, name in zip(("sink", "source"), self._names()):
            self._call("set_" + kind, ("set-default-" + kind, name), end, effect="default:" + kind)
            current = self._read_defaults(end)
            if current[("sink", "source").index(kind)] != name:
                raise RuntimeError("the admitted default did not become the fixture object")
            self._adopt("default:" + kind)
        while True:
            self._observe(end)
            if self.current != self._names():
                raise RuntimeError("the fixture defaults changed while waiting for the desktop client")
            if self.joined:
                break
            self.clock.sleep(min(.1, self._remaining(end)))
        self.phase = "installed"

    def _load_module(self, kind, end):
        arguments = self._spec(kind)
        reply = self._call("load_" + kind, ("load-module", *arguments), end, effect="load:" + kind)
        index = reply.stdout.strip()
        if not index.isascii() or not index.isdecimal() or int(index) > 0xffffffff:
            raise ValueError("Pulse did not return the actual bounded module index")
        index = int(index)
        if any(value["index"] == index and value["state"] == "live" for value in self.modules.values()):
            raise ValueError("Pulse repeated an admitted module index")
        self.modules[kind] = dict(kind=kind, index=index, arguments=arguments, state="live")
        self._adopt("load:" + kind)

    def _silence(self, end):
        self._observe(end)
        if self.current != self._names():
            raise RuntimeError("the fixture defaults changed before selecting silence")
        value = self.modules["playback_tone"]
        if value["state"] != "live":
            raise RuntimeError("the exact playback module is no longer live")
        self._call("silence_playback", ("unload-module", str(value["index"])), end,
                   effect="unload:playback_tone")
        if value["index"] in self._read_modules(end):
            raise RuntimeError("the playback module remains after selecting silence")
        value["state"] = "removed"
        self._adopt("unload:playback_tone")
        wanted = "sd_" + self.allocation + "_silence"
        self._call("select_silence", ("set-default-sink", wanted), end, effect="default:sink")
        if self._read_defaults(end) != (wanted, self._names()[1]):
            raise RuntimeError("the silence sink and unchanged microphone were not selected")
        self._adopt("default:sink")

    def _playback(self, end):
        self._observe(end)
        if (self.current != ("sd_" + self.allocation + "_silence", self._names()[1])
                or self.modules["playback_tone"]["state"] != "removed"):
            raise RuntimeError("the fixture did not retain its exact silence selection")
        self._call("select_playback", ("set-default-sink", self._names()[0]), end, effect="default:sink")
        if self._read_defaults(end) != self._names():
            raise RuntimeError("the playback defaults did not return")
        self._adopt("default:sink")
        self._load_module("playback_tone", end)
        self._observe(end)

    def _restore(self, end):
        errors = []
        self.tones.stop()
        if self._server_ended():
            for value in self.modules.values():
                value["state"] = "server_ended"
            self.pending_effects.clear()
            self.phase = "restored"
            self.restored = True
            self._publish()
            return
        if self.peer is None or self.original is None and not self.pending_effects and not self.modules:
            if self.pending_effects or self.modules:
                raise RuntimeError("the audio allocation has unresolved effects without an admitted server")
            self.phase = "restored"
            self.restored = True
            return
        # A cardless session server defaults to module-always-sink's placeholder, which vanishes
        # once the fixture adds a sink; original defaults then name nothing until fixture sinks are
        # gone and the server asynchronously restores the placeholder.
        absent = []
        for index, (kind, installed) in enumerate(zip(("sink", "source"), self._names())):
            try:
                if self.original is None:
                    raise RuntimeError("the original audio defaults were not admitted")
                current = self._read_defaults(end)[index]
                wanted = self.original[index]
                allowed = (installed, wanted, "sd_" + self.allocation + "_silence") if kind == "sink" else (installed, wanted)
                if current not in allowed:
                    raise RuntimeError("an unrelated default prevents fixture restoration")
                if wanted is not None and current != wanted:
                    if not self._select_original(index, kind, wanted, end):
                        absent.append((index, kind, wanted))
                        continue
                self._adopt("default:" + kind)
            except Exception as error:
                errors.append(type(error).__name__ + ": " + str(error))
        for kind in reversed(MODULE_KINDS):
            value = self.modules.get(kind)
            if value is None or value["state"] != "live":
                continue
            try:
                actual = self._read_modules(end)
                if value["index"] in actual and not _module_matches(
                        actual[value["index"]], value["arguments"]):
                    raise RuntimeError("a different module occupies the retained index")
                if value["index"] in actual:
                    self._call("unload_" + kind, ("unload-module", str(value["index"])), end,
                               effect="unload:" + kind)
                    if value["index"] in self._read_modules(end):
                        raise RuntimeError("the admitted module remains after unload")
                    self._adopt("unload:" + kind)
                value["state"] = "removed"
                self._publish()
            except Exception as error:
                errors.append(type(error).__name__ + ": " + str(error))
        for index, kind, wanted in absent:
            try:
                while not self._select_original(index, kind, wanted, end):
                    self.clock.sleep(min(.1, self._remaining(end)))
                self._adopt("default:" + kind)
            except Exception as error:
                errors.append("RuntimeError: the original default " + kind + " never returned ("
                              + type(error).__name__ + ": " + str(error) + ")")
        try:
            if self.original is not None and self._read_defaults(end) != self.original:
                raise RuntimeError("the captured defaults have not been restored")
        except Exception as error:
            errors.append(type(error).__name__ + ": " + str(error))
        if self.pending_effects:
            errors.append("the allocation retains an effect whose reply was not admitted")
        if errors:
            raise RuntimeError("; ".join(errors)[:8192])
        self.phase = "restored"
        self.restored = True

    def _select_original(self, index, kind, wanted, end):
        """Restore wanted as default kind; a refused selection keeps its effect unresolved because
        only reading back the server's own default settles the outcome.
        """
        if self._read_defaults(end)[index] != wanted:
            try:
                self._call("restore_" + kind, ("set-default-" + kind, wanted), end,
                           effect="restore:" + kind)
            except RelayUncertain as error:
                if NO_SUCH_ENTITY not in str(error):
                    raise
            if self._read_defaults(end)[index] != wanted:
                return False
        self._adopt("restore:" + kind)
        return True

    def _stop(self, end):
        errors = []
        self.tones.stop()
        try:
            self.relay.retire_child(seconds=self._remaining(end))
        except Exception as error:
            errors.append(error)
        try:
            if self.server_child is not None:
                if self.server_child.poll() is None:
                    self.server_child.terminate()
                    self.server_child.wait(timeout=self._remaining(end))
                # Pulse owns and unlinks its socket on normal shutdown; path checks after connect
                # cannot prove a replacement belongs to this process, so never unlink the login
                # socket on the actor's behalf.
                if self.created_directory is not None and self.socket_path.parent.exists():
                    metadata = self.socket_path.parent.lstat()
                    if (metadata.st_dev, metadata.st_ino) != self.created_directory:
                        raise RuntimeError("the created Pulse directory was replaced before removal")
                    self.socket_path.parent.rmdir()
        except Exception as error:
            errors.append(error)
        if self._server_ended():
            for value in self.modules.values():
                value["state"] = "server_ended"
            self.pending_effects.clear()
            self.restored = True
        elif (self.peer is None or self.original is None) and not self.pending_effects and not self.modules:
            self.restored = True
        if errors:
            first = errors[0]
            for error in errors[1:]:
                first.add_note("another owned audio child could not retire: " + str(error))
            raise first
        # Stopping the actor after a failed borrowed-server restoration is an
        # explicit unresolved result, not proof that its modules/defaults ended.
        self.stopped = True
        self.phase = "stopped"

    def execute(self, request):
        if (type(request) is not dict or set(request) != {"allocation", "sequence", "command", "seconds"}
                or request["allocation"] != self.allocation or type(request["sequence"]) is not int
                or not 1 <= request["sequence"] <= MAX_SEQUENCE or type(request["command"]) is not str
                or request["command"] not in COMMANDS
                or type(request["seconds"]) not in (int, float) or not math.isfinite(request["seconds"])
                or request["seconds"] <= 0):
            raise ValueError("the finite audio mailbox command is malformed or foreign")
        if self.stopped or request["sequence"] != self.sequence + 1:
            raise ValueError("the audio command is repeated or outside its owned sequence")
        command = request["command"]
        if ((command == "INSTALL" and (self.install_consumed or self.phase != "idle"))
                or (command == "SILENCE" and (self.silence_consumed or self.phase != "installed"))
                or (command == "PLAYBACK" and (self.playback_consumed or not self.silence_consumed
                                               or self.phase != "installed"))
                or (command == "RESTORE" and self.restore_consumed)
                or (command == "OBSERVE" and self.phase != "installed")
                or (command == "STOP" and self.stop_consumed)):
            raise ValueError("the audio command is not admitted by its current lifecycle")
        self.sequence = request["sequence"]
        self.command = command
        self.command_state = "pending"
        if command == "INSTALL":
            self.install_consumed = True
            self.phase = "installing"
        elif command == "SILENCE":
            self.silence_consumed = True
        elif command == "PLAYBACK":
            self.playback_consumed = True
        elif command == "RESTORE":
            self.restore_consumed = True
            self.phase = "restoring"
        elif command == "STOP":
            self.stop_consumed = True
        self._publish()
        clock = self.clock
        end = clock.monotonic() + request["seconds"]
        try:
            {"INSTALL": self._install, "OBSERVE": self._observe,
             "SILENCE": self._silence, "PLAYBACK": self._playback,
             "RESTORE": self._restore, "STOP": self._stop}[command](end)
            self.command_state = "completed"
        except BaseException as error:
            self.command_state = "failed"
            self.phase = "failed"
            self.failures.append({"sequence": self.sequence, "command": command,
                                  "kind": type(error).__name__, "detail": str(error)[:8192]})
            self.failures = self.failures[-4:]
            self._publish_failure(error)
            raise
        self._publish()
        return self.snapshot()


def serve(directory, allocation, socket_path):
    actor = AudioActor(directory, allocation, socket_path)
    try:
        while not actor.stopped:
            path = actor.directory / ("command-" + str(actor.sequence + 1) + ".json")
            try:
                request = _read_json(path)
            except FileNotFoundError:
                time.sleep(.05)
                continue
            try:
                actor.execute(request)
            except Exception:
                # A consumed operation retains its failure for fresh readers and
                # permits the finite RESTORE cleanup command. A malformed unconsumed
                # file cannot be read repeatedly as a command.
                if type(request) is not dict or actor.sequence != request.get("sequence"):
                    raise

    finally:
        actor.tones.stop()

if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("the finite audio actor requires its allocation directory and identity")
    serve(sys.argv[1], sys.argv[2], "/run/user/" + str(os.getuid()) + "/pulse/native")

"""Fresh case-local readers for one actually admitted finite audio actor."""
from __future__ import annotations

from dataclasses import dataclass
import base64
from pathlib import Path
import json
import shlex

from .application_operations import ApplicationInstance, ProcessIdentity
from .operation import Deadline, StaleObservation, operation_scope
from .margins import MarginKind, bounded_wait
from .native_processes import native_process_status
from .owned_process import OwnedProcessRecord, OwnedProcessSource, READ_PUBLICATION, launch_source
from .scheduling import DelayLane, sleep_for
from .ui_outcomes import WindowRef

SERVER_LOG_TAIL = 4096
SERVER_LOG_COMMAND = """import os, sys
try:
    with open(sys.argv[1], "rb") as log:
        log.seek(max(0, os.fstat(log.fileno()).st_size - int(sys.argv[2])))
        sys.stdout.write(log.read().decode("utf-8", "replace"))
except FileNotFoundError:
    pass
"""


_RECORD_KEY = object()
_PHASES = {"idle", "installing", "installed", "restoring", "restored", "failed", "stopped"}
_KINDS = ("system_sink", "silent_sink", "microphone_tone", "playback_source", "playback_tone")


@dataclass(frozen=True)
class AudioModuleRecord:
    kind: str
    index: int
    arguments: tuple[str, ...]


@dataclass(frozen=True)
class PulseServerRecord:
    pid: int
    start_ticks: int
    uid: int
    socket_path: str
    # This is the host-admitted shared prefix, not an authority reconstructed
    # from the actor's JSON PID. Borrowed servers deliberately have no source.
    created: OwnedProcessRecord | None


@dataclass(frozen=True, init=False)
class AudioTransferRecord:
    allocation: str
    owner: ApplicationInstance
    directory: str
    controller: OwnedProcessRecord
    server: PulseServerRecord
    original_sink: str | None
    original_source: str | None
    modules: tuple[AudioModuleRecord, ...]
    last_completed_command: int

    def __init__(self, allocation, owner, directory, controller, server,
                 original_sink, original_source, modules, last_completed_command, *, _key=None):
        if _key is not _RECORD_KEY:
            raise TypeError("audio custody requires a record issued by its admitted finite source")
        for name, value in (("allocation", allocation), ("owner", owner), ("directory", directory),
                ("controller", controller), ("server", server), ("original_sink", original_sink),
                ("original_source", original_source), ("modules", modules),
                ("last_completed_command", last_completed_command)):
            object.__setattr__(self, name, value)


def _audio_number(value, *, positive=False):
    return type(value) is int and (1 if positive else 0) <= value <= (1 << 64) - 1


def _audio_name(value):
    return value is None or type(value) is str and bool(value) and value.isprintable() and len(value.encode()) <= 1024


def _module_listing_evidence(value, step):
    # Diagnostic bytes never grant server, module or command authority. Keep
    # their wire shape closed and their claimed coverage exact nevertheless.
    if value is None:
        return True
    base = {"characters", "truncated", "step_sequence", "peer"}
    if (type(value) is not dict or not base <= set(value)
            or not _audio_number(value["characters"]) or type(value["truncated"]) is not bool
            or not _audio_number(value["step_sequence"], positive=True)
            or step is None or value["step_sequence"] > step["sequence"]):
        return False
    peer = value["peer"]
    if (type(peer) is not dict or set(peer) != {"pid", "start_ticks", "uid"}
            or not _audio_number(peer["pid"], positive=True)
            or not _audio_number(peer["start_ticks"]) or not _audio_number(peer["uid"])):
        return False
    if value["truncated"]:
        return (set(value) == base | {"prefix", "suffix"} and value["characters"] > 4096
                and all(type(value[key]) is str and len(value[key]) == 2048 for key in ("prefix", "suffix")))
    return (set(value) == base | {"stdout"} and type(value["stdout"]) is str
            and len(value["stdout"]) == value["characters"] <= 4096)


def _audio_decode(value, allocation):
    keys = {"allocation", "pid", "start_ticks", "parent_pid", "parent_start_ticks", "sequence", "command",
            "command_state", "phase", "server", "created", "server_attempted", "socket", "created_directory", "step",
            "pending_effects", "consumed", "modules", "original", "current", "desktop_joined", "failures",
            "module_listing_refusal", "stopped", "restored"}
    if (type(value) is not dict or set(value) != keys or value["allocation"] != allocation
            or not _audio_number(value["sequence"]) or type(value["phase"]) is not str or value["phase"] not in _PHASES
            or value["command"] is not None and type(value["command"]) is not str
            or value["command"] not in {None, "INSTALL", "OBSERVE", "SILENCE", "PLAYBACK", "RESTORE", "STOP"}
            or type(value["command_state"]) is not str
            or value["command_state"] not in {"idle", "pending", "completed", "failed"}
            or type(value["consumed"]) is not list or len(value["consumed"]) > 5
            or any(type(item) is not str or item not in {"INSTALL", "SILENCE", "PLAYBACK", "RESTORE", "STOP"}
                   for item in value["consumed"])
            or len(set(value["consumed"])) != len(value["consumed"])
            or any(type(value[name]) is not bool for name in ("desktop_joined", "stopped", "restored", "server_attempted"))
            or type(value["pending_effects"]) is not list or len(value["pending_effects"]) > 16
            or any(type(item) is not str or len(item) > 64 for item in value["pending_effects"])
            or len(set(value["pending_effects"])) != len(value["pending_effects"])
            or type(value["modules"]) is not list or len(value["modules"]) > len(_KINDS)
            or type(value["failures"]) is not list or len(value["failures"]) > 4
            or type(value["socket"]) is not str or not value["socket"].startswith("/")
            or len(value["socket"].encode()) > 4096):
        raise ValueError("the finite audio actor published a malformed or foreign state")
    if ((value["sequence"] == 0 and (value["command"] is not None or value["command_state"] != "idle"
             or value["phase"] != "idle" or value["consumed"]))
            or value["sequence"] > 0 and (value["command"] is None or value["command_state"] == "idle")
            or value["created"] is not None and not value["server_attempted"]):
        raise ValueError("the audio actor lifecycle disagrees with its admitted command and startup")
    if (not _audio_number(value["pid"], positive=True) or not _audio_number(value["parent_pid"], positive=True)
            or not _audio_number(value["start_ticks"]) or not _audio_number(value["parent_start_ticks"])):
        raise ValueError("the audio actor omitted its actual process ownership")
    for key in ("original", "current"):
        item = value[key]
        if item is not None and (type(item) is not list or len(item) != 2 or not all(_audio_name(name) for name in item)):
            raise ValueError("the audio actor omitted its complete default observations")
    peer = value["server"]
    if peer is not None and (type(peer) is not dict or set(peer) != {"pid", "start_ticks", "uid"}
            or not _audio_number(peer["pid"], positive=True) or not _audio_number(peer["start_ticks"]) or not _audio_number(peer["uid"])):
        raise ValueError("the audio server has no complete connected peer identity")
    created = value["created"]
    if created is not None and (type(created) is not dict
            or set(created) != {"allocation", "pid", "start_ticks", "parent_pid", "parent_start_ticks"}
            or created["allocation"] != allocation or not _audio_number(created["pid"], positive=True)
            or not _audio_number(created["start_ticks"]) or created["parent_pid"] != value["pid"]
            or created["parent_start_ticks"] != value["start_ticks"]):
        raise ValueError("the created Pulse source is not the actor's exact child")
    step = value["step"]
    if step is not None and (type(step) is not dict or set(step) != {"sequence", "label", "state"}
            or not _audio_number(step["sequence"], positive=True) or type(step["label"]) is not str
            or not step["label"].isprintable() or len(step["label"]) > 64
            or type(step["state"]) is not str or step["state"] not in {"pending", "completed", "refused", "unknown"}):
        raise ValueError("the audio actor omitted its actual pending step")
    if not _module_listing_evidence(value["module_listing_refusal"], step):
        raise ValueError("the refused module listing has no bounded exact diagnostic coverage")
    directory = value["created_directory"]
    if directory is not None and (type(directory) is not list or len(directory) != 2
            or any(not _audio_number(part) for part in directory)):
        raise ValueError("the created audio directory has no complete identity")
    for failure in value["failures"]:
        if (type(failure) is not dict or set(failure) != {"sequence", "command", "kind", "detail"}
                or not _audio_number(failure["sequence"], positive=True) or failure["sequence"] > value["sequence"]
                or type(failure["command"]) is not str
                or failure["command"] not in {"INSTALL", "OBSERVE", "SILENCE", "PLAYBACK", "RESTORE", "STOP"}
                or type(failure["kind"]) is not str or len(failure["kind"]) > 128
                or type(failure["detail"]) is not str or len(failure["detail"]) > 8192):
            raise ValueError("the audio failure record has no bounded owned command")
    module_ids, kinds = set(), set()
    for module in value["modules"]:
        if (type(module) is not dict or set(module) != {"kind", "index", "arguments", "state"}
                or type(module["kind"]) is not str or module["kind"] not in _KINDS or module["kind"] in kinds
                or type(module["index"]) is not int or not 0 <= module["index"] <= 0xffffffff
                or module["index"] in module_ids or type(module["state"]) is not str
                or module["state"] not in {"live", "removed", "server_ended"}
                or type(module["arguments"]) is not list or not module["arguments"]
                or any(type(part) is not str or not part.isprintable() for part in module["arguments"])
                or sum(len(part.encode()) for part in module["arguments"]) > 4096):
            raise ValueError("the audio actor published an ambiguous module result")
        module_ids.add(module["index"])
        kinds.add(module["kind"])
    return value


class AudioSource:
    """One source owns its existing actor; transferring replaces every wrapper."""

    def __init__(self, guest, owner, directory, allocation, controller, server):
        if (type(owner) is not ApplicationInstance or type(controller) is not OwnedProcessSource
                or type(server) is not OwnedProcessSource or controller.owner != owner or server.owner != owner
                or controller.allocation != allocation or server.allocation != allocation
                or owner.application != "seedterm"
                or type(directory) is not str or not directory.startswith("/")
                or "\x00" in directory or len(directory.encode()) > 4096
                or allocation not in directory.rsplit("/", 1)[-1]):
            raise TypeError("audio startup requires its preallocated actor/server owners and canonical terminal")
        self.guest, self.owner, self.directory, self.allocation = guest, owner, directory, allocation
        self.controller, self.server = controller, server
        self.last = None
        self.sequence = 0
        self.pending = None
        self.detached = False
        self._offer = None
        self._server_possible = False
        self._install_possible = False
        self._retirement_started = False
        self._retirement_failure = None
        self.retired = False
        self.resources_ended = False
        self._staging_attempted = False
        self._launch_attempted = controller.process_owner is not None

    @classmethod
    def allocate(cls, guest, owner, directory, allocation):
        """Allocate both child records before any actor or Pulse launch trigger."""
        controller = OwnedProcessSource(guest, owner, allocation,
            directory + "/actor-owner-" + allocation + ".json", directory + "/actor-release-" + allocation)
        server = OwnedProcessSource(guest, owner, allocation,
            directory + "/pulse-owner-" + allocation + ".json", directory + "/pulse-release-" + allocation)
        return cls(guest, owner, directory, allocation, controller, server)

    def start(self, bridge, deadline, *, borrowed_terminal=None):
        with bounded_wait(MarginKind.CONDITION, deadline.remaining, clock=deadline.clock.monotonic) as margin:
            result = self._start(bridge, deadline, borrowed_terminal=borrowed_terminal)
            margin.matched = True
            return result

    def _start(self, bridge, deadline, *, borrowed_terminal=None):
        """Stage the finite actor and source it under the real terminal Bash. The caller must retain
        this object first so a lost terminal receipt still leaves both preallocated cleanup records.
        """
        self._check()
        if self._staging_attempted or self._launch_attempted:
            raise StaleObservation("the audio allocation already consumed its startup")
        if borrowed_terminal is None:
            bridge.require_native(self.owner, deadline=deadline)
        else:
            if (type(borrowed_terminal) is not WindowRef or borrowed_terminal.instance != self.owner
                    or bridge.terminal_custody_record(borrowed_terminal).terminal != borrowed_terminal):
                raise StaleObservation("audio startup needs the exact borrowed terminal custody")
        self._staging_attempted = True
        actor_args = ("/usr/bin/python3", self.directory + "/audio_actor.py", self.directory, self.allocation)
        pulse_args = ("/usr/bin/python3", self.directory + "/private_pulse_server.py", "-n", "--daemonize=no", "--use-pid-file=no",
                      "--disallow-exit", "--exit-idle-time=-1", "--disable-shm=1",
                      "--log-target=stderr", "-L", "module-native-protocol-unix")
        files = {name: Path(__file__).with_name(name).read_text(encoding="utf-8")
                 for name in ("audio_actor.py", "audio_relay.py")}
        for name in ("private_pulse_server.py", "audio_tone.py"):
            files[name] = (Path(__file__).resolve().parents[3] / "scripts" / name).read_text(encoding="utf-8")
        files["actor-launch.py"] = launch_source(actor_args, self.allocation,
            self.controller.owner_path, self.controller.release_path, seconds=deadline.remaining)
        files["pulse-launch.py"] = launch_source(pulse_args, self.allocation,
            self.server.owner_path, self.server.release_path, seconds=deadline.remaining)
        marker = self.directory + "/started"
        files["launch.sh"] = ("python3 " + shlex.quote(self.directory + "/actor-launch.py")
            + " > " + shlex.quote(self.directory + "/actor.log") + " 2>&1 &\n"
            + "printf started > " + shlex.quote(marker + ".pending") + "\n"
            + "mv -- " + shlex.quote(marker + ".pending") + " " + shlex.quote(marker) + "\n")
        payload = base64.b64encode(json.dumps(files).encode()).decode("ascii")
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh("python3 -c " + shlex.quote(STAGE_SOURCES) + " "
                           + shlex.quote(self.directory) + " " + shlex.quote(payload))
        self._launch_attempted = True
        bridge.submit_terminal(WindowRef(self.owner), ". " + shlex.quote(self.directory + "/launch.sh"),
                               marker, deadline=deadline)
        self.controller.await_owner(deadline)
        self.controller.release(deadline)
        while True:
            deadline.check("waiting for the admitted audio actor mailbox")
            value = self.read(deadline)
            if value is not None:
                if value["phase"] != "idle" or value["sequence"] != 0:
                    raise StaleObservation("the new audio actor already consumed another command")
                break
            self._pause(deadline)
        return self.command("INSTALL", deadline)

    def _note_server_log(self, failure, deadline):
        """Best effort: the end of what the fixture's own Pulse server logged,
        beside the command it refused. It never replaces the failure."""

        try:
            with operation_scope(deadline, guest=self.guest):
                logged = self.guest.ssh(
                    "python3 -c " + shlex.quote(SERVER_LOG_COMMAND) + " "
                    + shlex.quote(self.directory + "/pulse.log") + " " + str(SERVER_LOG_TAIL)).stdout
        except Exception as error:
            failure.add_note(f"the fixture's Pulse server log could not be read: {error}")
            return
        failure.add_note("the fixture's Pulse server logged: " + (logged.strip() or "nothing"))

    def _check(self):
        self.owner.check(self.guest)
        if self.detached:
            raise StaleObservation("the audio source belongs to a transferred case")
        if self.retired:
            raise StaleObservation("the audio source is retired")

    def _pause(self, deadline):
        sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                  clock=deadline.clock, deadline=deadline)

    def read(self, deadline):
        self._check()
        publication = self.controller.read_publication(self.directory + "/state.json", deadline)
        value = None
        for raw in publication.records:
            value = None if raw is None else _audio_decode(raw, self.allocation)
            if value is None:
                continue
            expected = self.sequence if self.pending is None else self.pending[0]
            if value["sequence"] < self.sequence or value["sequence"] > expected:
                raise StaleObservation("the audio actor advanced outside this owner's command")
            if self.pending is not None and value["sequence"] == expected and value["command"] != self.pending[1]:
                raise StaleObservation("the audio result belongs to another command")
        if value is None:
            if publication.ended:
                raise RuntimeError("the audio actor ended without any final state")
            return None
        if "INSTALL" in value["consumed"]:
            self._install_possible = True
        if publication.ended and not value["stopped"]:
            raise RuntimeError("the audio actor ended without its final result")
        self._server_possible = (value["server_attempted"] or value["command"] == "INSTALL"
                                 and value["command_state"] == "pending" and value["server"] is None)
        self.last = value
        return value

    def _await(self, deadline):
        while True:
            deadline.check("waiting for the actual finite audio command")
            value = self.read(deadline)
            if value is not None and value["created"] is not None and not self.server.released:
                actual = self.server.await_owner(deadline)
                if value["created"] != actual.__dict__:
                    raise StaleObservation("the audio actor named another held Pulse owner")
                self.server.release(deadline)
            if value is not None and self.pending is not None and value["sequence"] == self.pending[0]:
                if value["command_state"] in {"completed", "failed"}:
                    self.sequence = self.pending[0]
                    self.pending = None
                    if value["command_state"] == "failed":
                        failed = RuntimeError("the owned audio command failed: " + json.dumps(value["failures"]))
                        self._note_server_log(failed, deadline)
                        raise failed
                    return value
            self._pause(deadline)

    def command(self, command, deadline):
        with bounded_wait(MarginKind.JSON_STATE, deadline.remaining, clock=deadline.clock.monotonic) as margin:
            result = self._command(command, deadline)
            margin.matched = True
            return result

    def _command(self, command, deadline):
        self._check()
        if command not in {"INSTALL", "OBSERVE", "SILENCE", "PLAYBACK", "RESTORE", "STOP"}:
            raise ValueError("the finite source does not implement that audio command")
        if self.pending is not None:
            self._await(deadline)
        value = self.read(deadline)
        if (value is None or value["stopped"] or command in value["consumed"]
                or command == "INSTALL" and value["phase"] != "idle"
                or command in {"OBSERVE", "SILENCE", "PLAYBACK"} and value["phase"] != "installed"
                or command == "PLAYBACK" and "SILENCE" not in value["consumed"]):
            raise StaleObservation("the actual audio lifecycle does not admit this command")
        sequence = self.sequence + 1
        if sequence > (1 << 64) - 1:
            raise StaleObservation("the finite audio allocation exhausted its command identities")
        if command == "INSTALL":
            self._server_possible = True
            self._install_possible = True
        request = dict(allocation=self.allocation, sequence=sequence, command=command, seconds=deadline.remaining)
        self.pending = (sequence, command)
        # Consumed before transport: a lost publication reply is followed by
        # reading this exact command, never publishing it again.
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh("python3 -c " + shlex.quote(PUBLISH_COMMAND) + " "
                + shlex.quote(self.directory + "/command-" + str(sequence) + ".json") + " "
                + shlex.quote(json.dumps(request)))
        return self._await(deadline)

    def transfer_record(self, deadline):
        self._check()
        if self.pending is not None:
            raise StaleObservation("an unfinished audio command cannot transfer")
        value = self.read(deadline)
        if (value is None or value["phase"] != "installed" or value["command_state"] != "completed"
                or value["pending_effects"] or value["server"] is None or value["original"] is None
                or len(value["modules"]) != len(_KINDS) or any(row["state"] != "live" for row in value["modules"])):
            raise StaleObservation("the audio source has no complete live fixture to transfer")
        controller = self.controller.transfer_record(deadline)
        created = self.server.transfer_record(deadline) if value["created"] is not None else None
        peer = value["server"]
        record = AudioTransferRecord(self.allocation, self.owner, self.directory, controller,
            PulseServerRecord(peer["pid"], peer["start_ticks"], peer["uid"], value["socket"], created),
            *value["original"], tuple(AudioModuleRecord(row["kind"], row["index"], tuple(row["arguments"]))
                                      for row in value["modules"]), self.sequence, _key=_RECORD_KEY)
        self._offer = record
        return record

    def detach_record(self, record):
        self._check()
        if type(record) is not AudioTransferRecord or record is not self._offer or self.pending is not None:
            raise StaleObservation("audio transfer requires the source's latest exact offer")
        self.controller.detach_record(record.controller)
        if record.server.created is not None:
            self.server.detach_record(record.server.created)
        self.detached = True

    @classmethod
    def bind_record(cls, guest, record, *, deadline):
        if type(record) is not AudioTransferRecord:
            raise TypeError("audio binding requires the sealed producer record")
        record.owner.check(guest)
        controller = OwnedProcessSource.bind_record(guest, record.controller, deadline=deadline)
        if record.server.created is not None:
            server = OwnedProcessSource.bind_record(guest, record.server.created, deadline=deadline)
        else:
            server = OwnedProcessSource(guest, record.owner, record.allocation,
                record.directory + "/pulse-owner-" + record.allocation + ".json",
                record.directory + "/pulse-release-" + record.allocation)
        result = cls(guest, record.owner, record.directory, record.allocation, controller, server)
        result.sequence = record.last_completed_command
        value = result.read(deadline)
        expected_modules = tuple((item.kind, item.index, item.arguments) for item in record.modules)
        actual_modules = () if value is None else tuple(
            (item["kind"], item["index"], tuple(item["arguments"])) for item in value["modules"])
        if (value is None or value["phase"] != "installed" or value["command_state"] != "completed"
                or value["pending_effects"] or value["sequence"] != record.last_completed_command
                or value["original"] != [record.original_sink, record.original_source]
                or actual_modules != expected_modules or any(item["state"] != "live" for item in value["modules"])
                or value["server"] != dict(pid=record.server.pid,
                    start_ticks=record.server.start_ticks, uid=record.server.uid)
                or value["socket"] != record.server.socket_path
                or (value["created"] is None) != (record.server.created is None)
                or value["created"] is not None and value["created"] != record.server.created.process.__dict__):
            raise StaleObservation("the audio resource changed its retained producer, modules or command")
        return result

    def retire(self, deadline):
        # A repeated runner cleanup observes the original retirement result;
        # it cannot allocate another RESTORE or STOP command after a lost reply.
        self.owner.check(self.guest)
        if self.detached:
            raise StaleObservation("the audio source belongs to a transferred case")
        if self._retirement_started:
            if self._retirement_failure is not None:
                raise self._retirement_failure
            if self.retired:
                return
            raise StaleObservation("the audio retirement remains in progress")
        self._retirement_started = True
        if not self._launch_attempted and self.controller.process_owner is None:
            self.resources_ended = True
            self.retired = True
            return
        errors = []
        # Settle the prior command separately. Its failure must not consume the
        # one attempt to restore what that same command actually admitted.
        def settle(bound):
            if not self.controller.released:
                return
            if self.pending is not None:
                self._await(bound)
            else:
                self.read(bound)

        def finish(command, bound):
            # Held exec cannot run the actor or consume INSTALL before release.
            # Cleanup must not release it merely to make business reads legal.
            if not self.controller.released:
                return
            if not self._install_possible and (command == "RESTORE" or self.last is None):
                return
            if self.pending is not None:
                raise RuntimeError("the prior audio command has no terminal receipt; cleanup cannot skip its sequence")
            if self.last is not None and (self.last["stopped"] or command in self.last["consumed"]):
                return
            self.command(command, bound)

        # A created prefix is independently preallocated before INSTALL, even
        # when its actor never produced settings or a successful Pulse reply.
        # Attempt its held owner while the actor still supplies live ancestry.
        def retire_server(bound):
            if self._server_possible or self.server.process_owner is not None:
                retire_source(self.server, "held-server", bound)

        def retire_source(source, label, bound):
            if source.process_owner is None and source.read_owner(bound) is None:
                # Missing publication does not prove that the launch failed.
                # Retain the allocation and its files under outer Guest custody;
                # do not spend other owners' shares awaiting an unknown birth.
                raise RuntimeError("the audio actor retains an unresolved " + label + " allocation")
            source.terminate(bound)

        def observe_resources(bound):
            if not self._install_possible or self.last is not None and self.last["restored"]:
                self.resources_ended = True
            elif self.last is not None and self.last["server"] is not None:
                peer = self.last["server"]
                # Read-only death of a previously connected birth ends its
                # modules. This never grants signal authority over a borrowed
                # server and never changes the actor's published result.
                result, = native_process_status(self.guest,
                    (ProcessIdentity(peer["pid"], peer["start_ticks"]),), deadline=bound)
                self.resources_ended = result.state in {"gone", "replaced"}

        actions = (
            ("pending audio receipt", settle),
            ("audio restoration", lambda bound: finish("RESTORE", bound)),
            ("audio stop", lambda bound: finish("STOP", bound)),
            ("created server retirement", retire_server),
            ("audio resource observation", observe_resources),
            ("audio controller retirement", lambda bound: retire_source(self.controller, "controller", bound)),
        )
        for index, (label, action) in enumerate(actions):
            share = deadline.cap(deadline.remaining / (len(actions) - index), dilate=False)
            try:
                with operation_scope(share, guest=self.guest):
                    share.check(label)
                    action(share)
            except BaseException as error:
                error.add_note(label + " did not complete within its reserved cleanup share")
                error.add_note("last admitted fixture audio state: " + json.dumps(self.last, separators=(",", ":")))
                errors.append(error)
        if not self.resources_ended:
            errors.append(RuntimeError("audio resources were not proved restored or ended; Guest teardown retains custody"))
        self.retired = (self.resources_ended and self.controller.retired
                        and (not self._server_possible and self.server.process_owner is None or self.server.retired))
        if errors:
            first = errors[0]
            for error in errors[1:]:
                first.add_note("another audio retirement obligation failed: " + str(error))
            self._retirement_failure = first
            raise first


READ_STATE = READ_PUBLICATION


PUBLISH_COMMAND = r'''
import json, os, sys
path, encoded = sys.argv[1:]
if len(encoded.encode()) > 65536:
    raise ValueError("the audio command exceeded its bound")
value = json.loads(encoded)
temporary = path + ".pending"
created = False
try:
    with open(temporary, "x", encoding="utf-8") as stream:
        created = True
        json.dump(value, stream, separators=(",", ":"))
    os.chmod(temporary, 0o600)
    os.link(temporary, path)
finally:
    if created:
        os.unlink(temporary)
'''


STAGE_SOURCES = r'''
import base64, json, os, sys
path, encoded = sys.argv[1:]
files = json.loads(base64.b64decode(encoded, validate=True))
if (set(files) != {"audio_actor.py", "audio_relay.py", "actor-launch.py", "pulse-launch.py", "launch.sh", "private_pulse_server.py", "audio_tone.py"}
        or any(type(value) is not str or len(value.encode()) > 65536 for value in files.values())):
    raise ValueError("the finite audio allocation has incomplete or unbounded sources")
os.mkdir(path, 0o700)
for name, text in files.items():
    descriptor = os.open(os.path.join(path, name), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
        stream.write(text)
'''

"""
Finite installed recorder observation and reversible artifact admission; changes only future
recorder/saver launches.
An ambiguous mutation is never replayed, and unresolved recording custody prevents alias
restoration.
"""
from __future__ import annotations

from dataclasses import dataclass
import inspect
import json
import re
import shlex
import uuid

from .operation import StaleObservation, operation_scope
from .scheduling import DelayLane, sleep_for


ALIASES = ("recording-saver", "screen-recorder")
PRODUCTION_RECORDER = "/opt/seeddesk/seeddesk-recorder"
OBSERVED_RECORDER = "/opt/seeddesk/seeddesk-recorder-fault"
_UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")


@dataclass(frozen=True)
class Artifact:
    path: str
    build: str
    device: int
    inode: int
    size: int
    digest: str


def _number(value, *, positive=False):
    return type(value) is int and (1 if positive else 0) <= value <= (1 << 64) - 1


def valid_recording_id(value):
    """Capture and saver counters are zero-based u64s in journal records."""
    return (type(value) is str and re.fullmatch(r"0|[1-9][0-9]{0,19}", value) is not None
            and int(value) <= (1 << 64) - 1)


def _file(value):
    return (type(value) is dict and set(value) == {"device", "inode"}
            and _number(value["device"]) and _number(value["inode"], positive=True))


def _birth(value):
    return (type(value) is dict and set(value) == {"pid", "start_ticks"}
            and _number(value["pid"], positive=True) and _number(value["start_ticks"], positive=True))


def packet_receipt(value, binding, session):
    """Accept only complete first-packet evidence for already pinned objects."""
    if (type(value) is not dict
            or set(value) != {"version", "session", "recorder", "encoder", "video", "stats", "receipt", "result"}
            or type(value["version"]) is not int or value["version"] != 1
            or value["session"] != session
            or not _birth(value["recorder"]) or not _birth(value["encoder"])
            or not all(_file(value[key]) for key in ("video", "stats", "receipt"))
            or any(value[key] != binding[key] for key in ("recorder", "encoder", "video", "stats", "receipt"))):
        raise StaleObservation("encoded progress belongs to different process or descriptor custody")
    result = value["result"]
    if type(result) is not dict or result.get("state") != "encoded" or set(result) != {"state", "packet"}:
        raise RuntimeError("the recorder's packet observation is unavailable")
    packet = result["packet"]
    if (type(packet) is not dict or set(packet) != {"ordinal", "pts", "bytes"}
            or not _number(packet["ordinal"]) or not _number(packet["bytes"], positive=True)
            or type(packet["pts"]) is not int or not -(1 << 63) <= packet["pts"] < (1 << 63)):
        raise RuntimeError("the recorder supplied no complete positive encoded packet")
    return packet


def _artifact_probe(path, seconds):
    import hashlib
    import os
    import stat
    import subprocess
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or not 0 < metadata.st_size <= 256 * 1024 * 1024:
            raise RuntimeError("the admitted recorder artifact is not a regular executable")
        digest = hashlib.sha256()
        remaining = metadata.st_size
        while remaining:
            part = os.read(descriptor, min(65536, remaining))
            if not part:
                raise RuntimeError("the admitted recorder artifact changed while being read")
            digest.update(part)
            remaining -= len(part)
        result = subprocess.run([f"/proc/self/fd/{descriptor}", "--seeddesk-build-id"],
            pass_fds=(descriptor,), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=seconds, check=True)
        build = result.stdout.decode("ascii").strip()
        if not build or len(build) > 256 or any(character.isspace() for character in build):
            raise RuntimeError("the admitted recorder artifact supplied no bounded build identity")
        current = os.stat(path, follow_symlinks=False)
        if (current.st_dev, current.st_ino, current.st_size, current.st_mtime_ns) != (
                metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns):
            raise RuntimeError("the recorder artifact changed while its build was read")
        return dict(path=path, build=build, device=metadata.st_dev, inode=metadata.st_ino,
                    size=metadata.st_size, digest=digest.hexdigest())
    finally:
        os.close(descriptor)


def _capture_probe(root, artifact, pinned):
    import hashlib
    import json
    import os
    import stat

    def text(path, maximum=16384):
        with open(path, "rb") as source:
            value = source.read(maximum + 1)
        if len(value) > maximum:
            raise RuntimeError("the process observation exceeded its bound")
        return value.decode("utf-8")

    def process(pid):
        fields = text(f"/proc/{pid}/stat").rsplit(")", 1)[1].split()
        return dict(pid=pid, start_ticks=int(fields[19])), int(fields[1]), fields[0] not in {"Z", "X", "x"}

    def identity(metadata):
        return dict(device=metadata.st_dev, inode=metadata.st_ino)

    def descriptors(pid):
        result = []
        numbers = os.listdir(f"/proc/{pid}/fd")
        if len(numbers) > 256:
            raise RuntimeError("the recorder descriptor set exceeded its bound")
        for number in numbers:
            path = f"/proc/{pid}/fd/{int(number)}"
            try:
                metadata = os.stat(path)
                result.append((path, os.readlink(path), metadata))
            except (FileNotFoundError, ProcessLookupError):
                continue
        return result

    admitted, _, live = process(root["pid"])
    if admitted != root or not live:
        raise RuntimeError("the capture launch birth was replaced")
    births = {}
    pending = [(root["pid"], None)]
    while pending:
        pid, parent = pending.pop()
        if pid in births or len(births) >= 64:
            raise RuntimeError("the recording descendant observation is ambiguous or oversized")
        try:
            birth, ppid, live = process(pid)
        except (FileNotFoundError, ProcessLookupError):
            if parent is None:
                raise
            continue
        if parent is not None and ppid != parent:
            raise RuntimeError("the recording descendant changed parents during admission")
        births[pid] = birth
        if not live:
            continue
        try:
            tasks = os.listdir(f"/proc/{pid}/task")
        except (FileNotFoundError, ProcessLookupError):
            continue
        if len(tasks) > 256:
            raise RuntimeError("the recording task set exceeded its bound")
        children = set()
        for tid in tasks:
            try:
                children.update(int(child) for child in text(f"/proc/{pid}/task/{int(tid)}/children").split())
            except (FileNotFoundError, ProcessLookupError):
                continue
        pending.extend((child, pid) for child in children)
    recorders = []
    for pid, birth in births.items():
        try:
            descriptor = os.open(f"/proc/{pid}/exe", os.O_RDONLY | os.O_CLOEXEC)
        except (FileNotFoundError, ProcessLookupError):
            continue
        try:
            metadata = os.fstat(descriptor)
            executable = identity(metadata)
            if pinned is not None:
                matches = birth == pinned["recorder"] and executable == pinned["executable"]
            elif stat.S_ISREG(metadata.st_mode) and metadata.st_size == artifact["size"]:
                # Registry replacement leases a private copy. Its bytes match
                # the admitted artifact; its inode deliberately does not.
                digest = hashlib.sha256()
                remaining = metadata.st_size
                while remaining:
                    part = os.read(descriptor, min(65536, remaining))
                    if not part:
                        raise RuntimeError("the recorder executable changed during admission")
                    digest.update(part)
                    remaining -= len(part)
                matches = digest.hexdigest() == artifact["digest"]
            else:
                matches = False
            if matches:
                # Native sound readers run this same executable and inherit the video fd, so check
                # for encoded.json to isolate the recording owner.
                # Source children stay in births for retirement without becoming receipt custodians.
                opened = descriptors(pid)
                if any(stat.S_ISREG(m.st_mode) and name.endswith("encoded.json")
                       for _, name, m in opened):
                    recorders.append((birth, executable))
        finally:
            os.close(descriptor)
    if pinned is not None and not recorders:
        raise RuntimeError("the pinned recorder birth or executable disappeared")
    if len(recorders) > 1:
        raise RuntimeError("the retained capture admitted more than one recorder")
    reply = dict(state="pending", binding=None, receipt=None, births=list(births.values()))
    if recorders:
        recorder, executable = recorders[0]
        opened = descriptors(recorder["pid"])
        receipts = {(m.st_dev, m.st_ino): (path, m) for path, name, m in opened
                    if stat.S_ISREG(m.st_mode) and name.endswith("encoded.json")}
        videos = {(m.st_dev, m.st_ino): m for _, name, m in opened
                  if stat.S_ISREG(m.st_mode) and name.endswith("video.mp4")}
        if len(receipts) > 1 or len(videos) > 1:
            raise RuntimeError("the admitted recorder holds ambiguous observation or video inodes")
        if receipts and videos:
            path, metadata = next(iter(receipts.values()))
            video = identity(next(iter(videos.values())))
            binding = dict(recorder=recorder, executable=executable, receipt=identity(metadata), video=video)
            descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
            try:
                held = os.fstat(descriptor)
                if identity(held) != binding["receipt"] or not stat.S_ISREG(held.st_mode):
                    raise RuntimeError("the actual recorder receipt descriptor changed")
                raw = os.read(descriptor, 1025)
                if len(raw) > 1024:
                    raise RuntimeError("the actual recorder receipt exceeded its bound")
                if raw.endswith(b"\n"):
                    value = json.loads(raw)
                    encoder = value.get("encoder") if isinstance(value, dict) else None
                    stats = value.get("stats") if isinstance(value, dict) else None
                    if (not isinstance(encoder, dict) or encoder != births.get(encoder.get("pid"))
                            or encoder == recorder or not isinstance(stats, dict)):
                        raise RuntimeError("the packet receipt names an unadmitted encoder descendant")
                    encoder_fds = descriptors(encoder["pid"])
                    if not any(stat.S_ISREG(m.st_mode) and identity(m) == video for _, _, m in encoder_fds):
                        raise RuntimeError("the admitted encoder does not hold the recording video inode")
                    for owner, fds, mode in ((recorder, opened, os.O_RDONLY), (encoder, encoder_fds, os.O_WRONLY)):
                        pipes = [fd for fd, _, m in fds if stat.S_ISFIFO(m.st_mode) and identity(m) == stats]
                        modes = []
                        for fd in pipes:
                            number = fd.rsplit("/", 1)[1]
                            flags = next(line.split()[1] for line in text(f"/proc/{owner['pid']}/fdinfo/{number}").splitlines()
                                         if line.startswith("flags:"))
                            modes.append(int(flags, 8) & os.O_ACCMODE)
                        if mode not in modes:
                            raise RuntimeError("the packet receipt is not bound to the recorder reader and encoder writer")
                    binding.update(encoder=encoder, stats=stats)
                    reply.update(state="encoded", receipt=value)
                if identity(os.stat(path)) != binding["receipt"]:
                    raise RuntimeError("the recorder receipt descriptor was replaced during its read")
                reply["binding"] = binding
            finally:
                os.close(descriptor)
        if identity(os.stat(f"/proc/{recorder['pid']}/exe")) != executable:
            raise RuntimeError("the admitted recorder executable changed")
    # These are current, birth-fenced observations, not a claim of tree closure.
    for pid, birth in births.items():
        try:
            current, _, live = process(pid)
        except (FileNotFoundError, ProcessLookupError):
            if pid == root["pid"] or reply["binding"] is not None and any(
                    reply["binding"].get(key, {}).get("pid") == pid for key in ("recorder", "encoder")):
                raise
            continue
        if current != birth:
            raise RuntimeError("a recording process changed during observation")
        if not live and (pid == root["pid"] or reply["binding"] is not None and any(
                reply["binding"].get(key, {}).get("pid") == pid for key in ("recorder", "encoder"))):
            raise RuntimeError("an admitted recording process exited before packet acceptance")
    return reply


def _consent_probe(binding):
    import os
    import time

    pid = binding["recorder"]["pid"]

    def read(name, limit):
        with open(f"/proc/{pid}/{name}", "rb") as source:
            value = source.read(limit + 1)
        if len(value) > limit:
            raise RuntimeError("the recorder consent observation exceeded its bound")
        return value

    def check_birth():
        fields = read("stat", 16384).rsplit(b")", 1)[1].split()
        if int(fields[19]) != binding["recorder"]["start_ticks"] or fields[0] in (b"Z", b"X", b"x"):
            raise RuntimeError("the recorder consent belongs to a replaced or ended birth")

    def image(metadata):
        return dict(device=metadata.st_dev, inode=metadata.st_ino)

    check_birth()
    descriptor = os.open(f"/proc/{pid}/exe", os.O_RDONLY | os.O_CLOEXEC)
    try:
        if image(os.fstat(descriptor)) != binding["executable"]:
            raise RuntimeError("the recorder consent belongs to a replaced executable")
        arguments = read("cmdline", 16384).split(b"\0")
        if len(arguments) != 11 or arguments[-1] or arguments[1] != b"record":
            raise RuntimeError("the admitted process has no exact recording invocation")
        consent = arguments[9]
        if not consent or not consent.isdigit() or len(consent) > 20:
            raise RuntimeError("the recorder consent clock is malformed")
        value = int(consent)
        now = time.monotonic_ns() // 1000
        # Match the recorder's existing consent admission, never accept a clock
        # from another epoch or use process startup as a substitute.
        if not 0 < value <= (1 << 64) - 1 or not 0 <= now - value <= 120_000_000:
            raise RuntimeError("the recorder consent clock is outside its launch interval")
        check_birth()
        if image(os.stat(f"/proc/{pid}/exe")) != binding["executable"]:
            raise RuntimeError("the recorder executable changed during consent observation")
        return value
    finally:
        os.close(descriptor)


def _remote(guest, function, arguments, deadline, *, privileged=False):
    deadline.check("observing installed recorder custody")
    program = inspect.getsource(function) + "\nimport json, sys\nprint(json.dumps(" + function.__name__ + "(*json.loads(sys.argv[1]))))\n"
    with operation_scope(deadline, guest=guest):
        result = guest.ssh(("sudo -n python3" if privileged else "python3") + " -c " + shlex.quote(program) + " "
                           + shlex.quote(json.dumps(arguments, separators=(",", ":"))))
    if len(result.stdout.encode()) > 32 * 1024:
        raise RuntimeError("installed recorder observation exceeded its bound")
    return json.loads(result.stdout)


class RecorderArtifacts:
    """One exact replacement and one pre-reserved restoration, never a retry."""

    def __init__(self, guest):
        self.guest = guest
        self.token = guest.observation_authority.capture()
        self.original = None
        self.observed = None
        self.request = uuid.uuid4().hex + uuid.uuid4().hex
        self.restore_request = uuid.uuid4().hex + uuid.uuid4().hex
        self.activation = None
        self.restoration = None
        self.attempted = False
        self.restore_attempted = False
        self.failure = None

    def _artifact(self, path, deadline):
        value = _remote(self.guest, _artifact_probe, [path, deadline.remaining], deadline)
        if (type(value) is not dict or set(value) != {"path", "build", "device", "inode", "size", "digest"}
                or value["path"] != path or type(value["build"]) is not str
                or not re.fullmatch(r"[A-Za-z0-9_.:+-]{1,256}", value["build"])
                or not _number(value["device"]) or not _number(value["inode"], positive=True)
                or not _number(value["size"], positive=True) or value["size"] > 256 * 1024 * 1024
                or type(value["digest"]) is not str or not re.fullmatch(r"[0-9a-f]{64}", value["digest"])):
            raise RuntimeError("the recorder artifact identity was not admitted")
        return Artifact(**value)

    def _replace(self, artifact, request, deadline):
        arguments = " ".join("--application " + shlex.quote(alias + "=" + artifact.path) for alias in ALIASES)
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh("/opt/seeddesk/seeddeskctl replace-bundled-applications "
                + "--request-id " + request + " --expected-build-id " + shlex.quote(artifact.build)
                + " " + arguments, check=False)
        value = json.loads(result.stdout) if result.returncode == 0 and len(result.stdout) <= 4096 else {}
        keys = {"status", "version", "request_id", "build_id", "applications", "activation_token"}
        if (type(value) is not dict or set(value) != keys or value["status"] != "applications_replaced"
                or type(value["version"]) is not int or value["version"] != 7
                or value["request_id"] != request or value["build_id"] != artifact.build
                or value["applications"] != list(ALIASES) or type(value["activation_token"]) is not str
                or not _UUID.fullmatch(value["activation_token"])):
            raise RuntimeError("the recorder alias replacement has an ambiguous or foreign outcome")
        return value

    def _confirm(self, receipt, deadline):
        arguments = " ".join("--application " + alias for alias in ALIASES)
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh("/opt/seeddesk/seeddeskctl confirm-bundled-applications "
                + "--request-id " + receipt["request_id"] + " --expected-build-id " + shlex.quote(receipt["build_id"])
                + " " + arguments + " --activation-token " + receipt["activation_token"], check=False)
        value = json.loads(result.stdout) if result.returncode == 0 and len(result.stdout) <= 4096 else {}
        if (type(value) is not dict or type(value.get("version")) is not int
                or value != dict(receipt, status="bundled_applications_confirmed")):
            raise RuntimeError("the recorder alias replacement was not confirmed exactly")

    def activate(self, deadline):
        self.token.check()
        if self.attempted or self.restore_attempted:
            raise RuntimeError("the recorder artifact switch is already consumed")
        # Reserve the actual restoration artifact before the first mutation.
        self.original = self._artifact(PRODUCTION_RECORDER, deadline)
        self.observed = self._artifact(OBSERVED_RECORDER, deadline)
        self.attempted = True
        try:
            self.activation = self._replace(self.observed, self.request, deadline)
            self._confirm(self.activation, deadline)
        except BaseException as error:
            self.failure = error
            raise
        return self.observed

    def restore(self, deadline):
        self.token.check()
        if not self.attempted:
            return
        if self.restore_attempted:
            if self.restoration is None:
                raise RuntimeError("recorder artifact restoration remains unresolved; it cannot be replayed")
            return
        self.restore_attempted = True
        if self._artifact(PRODUCTION_RECORDER, deadline) != self.original:
            raise RuntimeError("the retained production recorder artifact was replaced")
        receipt = self._replace(self.original, self.restore_request, deadline)
        self._confirm(receipt, deadline)
        self.restoration = receipt


class InstalledRecordings:
    """
    One pending local recording/save with exact terminal evidence; cleanup may inspect admitted
    resources.
    It never invents a Stop input, signals a sampled tree, or treats unresolved custody as retired.
    """

    def __init__(self, guest, session):
        if type(session) is not str or not _UUID.fullmatch(session):
            raise ValueError("installed recordings require the original broker session")
        self.guest, self.session = guest, session
        self.token = guest.observation_authority.capture()
        self.artifacts = RecorderArtifacts(guest)
        self.artifact = None
        self.active = None
        self.completed = []

    def activate(self, deadline):
        self.token.check()
        self.artifact = self.artifacts.activate(deadline)

    def _events(self):
        from .journal import journal_events, journal_snapshot
        log = journal_snapshot(self.guest)
        return log, {event: journal_events(log, event) for event in (
            "capture_stream_started", "capture_stream_ended", "background_job_started", "background_job_ended")}

    def prepare_capture(self, deadline):
        self.token.check()
        deadline.check("reserving the one installed recording")
        if self.artifact is None or self.active is not None:
            raise RuntimeError("installed recording admission is unavailable or already pending")
        log, events = self._events()
        for kind, application, identity in (("capture_stream", "screen-recorder", "capture"),
                                             ("background_job", "recording-saver", "job")):
            starts = [row for row in events[kind + "_started"]
                      if row.get("application_session") == self.session and row.get("application_id") == application]
            ends = [row for row in events[kind + "_ended"]
                    if row.get("application_session") == self.session and row.get("application_id") == application]
            if any(not any(end.get(identity) == row.get(identity) for end in ends) for row in starts):
                raise RuntimeError("another installed recording or saver still has unresolved custody")
        self.active = dict(baseline=log, starts=len(events["capture_stream_started"]),
                           saves=len(events["background_job_started"]), start=None,
                           binding=None, known=set(), packet=None, end=None)

    def await_encoded(self, started, deadline):
        from .application_operations import ProcessIdentity
        self.token.check()
        if self.active is None or self.active["start"] is not None:
            raise RuntimeError("the recording start has no unique pending reservation")
        self.active["start"] = dict(started)
        if (started.get("application_session") != self.session
                or started.get("application_id") != "screen-recorder"
                or not valid_recording_id(started.get("capture"))
                or any(re.fullmatch(r"[1-9][0-9]*", started.get(key, "")) is None
                       for key in ("launch_pid", "launch_start_ticks"))):
            raise StaleObservation("the installed recording has no admitted launch birth and broker session")
        _, events = self._events()
        if events["capture_stream_started"][self.active["starts"]:] != [started]:
            raise StaleObservation("the pending action did not admit exactly this one recording")
        root = dict(pid=int(started["launch_pid"]), start_ticks=int(started["launch_start_ticks"]))
        self.active["known"].add(ProcessIdentity(**root))
        while True:
            self.token.check()
            deadline.check("waiting for this recorder's actual encoded packet")
            observed = _remote(self.guest, _capture_probe,
                [root, dict(size=self.artifact.size, digest=self.artifact.digest), self.active["binding"]],
                deadline, privileged=True)
            if (type(observed) is not dict or set(observed) != {"state", "binding", "receipt", "births"}
                    or observed["state"] not in {"pending", "encoded"}
                    or type(observed["births"]) is not list or len(observed["births"]) > 64
                    or not all(_birth(birth) for birth in observed["births"]) or root not in observed["births"]):
                raise RuntimeError("the recorder returned an incomplete process observation")
            self.active["known"].update(ProcessIdentity(**birth) for birth in observed["births"])
            binding = observed["binding"]
            if binding is None and self.active["binding"] is not None:
                raise StaleObservation("the pinned recorder descriptor binding disappeared")
            if binding is not None:
                if (type(binding) is not dict
                        or set(binding) not in ({"recorder", "executable", "receipt", "video"},
                                               {"recorder", "executable", "receipt", "video", "encoder", "stats"})
                        or not _file(binding["executable"])
                        or not _birth(binding["recorder"]) or binding["recorder"] not in observed["births"]
                        or not _file(binding["receipt"]) or not _file(binding["video"])
                        or "encoder" in binding and (not _birth(binding["encoder"]) or not _file(binding["stats"])
                            or binding["encoder"] not in observed["births"] or binding["encoder"] == binding["recorder"])):
                    raise RuntimeError("the recorder returned an invalid descriptor binding")
                previous = self.active["binding"]
                if previous is not None and any(binding.get(key) != value for key, value in previous.items()):
                    raise StaleObservation("the recorder or its opened receipt/video inode was replaced")
                self.active["binding"] = binding
            if observed["state"] == "encoded":
                if binding is None or set(binding) != {"recorder", "executable", "receipt", "video", "encoder", "stats"}:
                    raise RuntimeError("an encoded packet has no complete descriptor binding")
                self.active["packet"] = packet_receipt(observed["receipt"], binding, self.session)
                return
            sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                      clock=deadline.clock, deadline=deadline)

    def consent_started_micros(self, started, deadline):
        self.token.check()
        if (self.active is None or self.active["start"] != started
                or self.active["packet"] is None or self.active["binding"] is None):
            raise StaleObservation("the consent clock has no exact admitted recording")
        value = _remote(self.guest, _consent_probe, [self.active["binding"]], deadline, privileged=True)
        if not _number(value, positive=True):
            raise RuntimeError("the recorder returned no valid consent clock")
        return value

    def capture_completed(self, ended, deadline):
        self.token.check()
        deadline.check("accepting this capture's normal writer completion")
        if self.active is None or self.active["packet"] is None:
            raise RuntimeError("capture completion preceded actual encoded readiness")
        started = self.active["start"]
        if (any(ended.get(key) != started[key] for key in ("capture", "application_id", "application_session"))
                or ended.get("outcome") != "completed" or int(ended.get("frames", 0)) <= 0):
            raise StaleObservation("another capture cannot retire this recording")
        self.active["end"] = dict(ended)

    def saved(self, path, deadline):
        from .native_processes import native_process_status
        self.token.check()
        deadline.check("retiring this recording after its saver completed")
        if self.active is None or self.active["end"] is None:
            raise RuntimeError("the saved file has no completed owned capture")
        log, events = self._events()
        starts = [row for row in events["background_job_started"][self.active["saves"]:]
                  if row.get("application_id") == "recording-saver"]
        if (len(starts) != 1 or starts[0].get("application_session") != self.session
                or not valid_recording_id(starts[0].get("job"))):
            raise RuntimeError("the one pending recording has no unique admitted saver job")
        ends = [row for row in events["background_job_ended"]
                if all(row.get(key) == starts[0][key] for key in ("job", "application_id", "application_session"))]
        if len(ends) != 1 or ends[0].get("outcome") != "completed":
            raise RuntimeError("the admitted recording saver did not complete")
        # A generation can start the saver only after consuming this capture's
        # completion. Keep that actual event order inside the one-pending
        # schedule; a historical or concurrent saver cannot supply the result.
        from .journal import journal_events
        capture_position = saver_position = None
        for index, line in enumerate(log.splitlines()):
            if self.active["end"] in journal_events(line, "capture_stream_ended"):
                capture_position = index
            if starts[0] in journal_events(line, "background_job_started"):
                saver_position = index
        if capture_position is None or saver_position is None or capture_position >= saver_position:
            raise RuntimeError("the saver was not admitted after this capture completed")
        while True:
            self.token.check()
            deadline.check("waiting for retained recording births to disappear after normal completion")
            statuses = native_process_status(self.guest, self.active["known"],
                                             deadline=deadline, require_reaped=True)
            if any(status.state not in {"live", "gone", "replaced"} for status in statuses):
                raise RuntimeError("a retained recording process birth could not be observed")
            if all(status.state in {"gone", "replaced"} for status in statuses):
                break
            # A normal saver receipt does not reap the recorder's other
            # retained births. Keep custody while even an original zombie
            # remains, under this same operation deadline and without signals.
            sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                      clock=deadline.clock, deadline=deadline)
        self.completed.append(dict(capture=self.active["start"], saver=ends[0], path=path))
        self.active = None

    def require_retired(self):
        self.token.check()
        if self.active is not None:
            raise RuntimeError("installed recording custody is unresolved; outer Guest teardown must retain it")

    def restore(self, deadline):
        self.require_retired()
        self.artifacts.restore(deadline)

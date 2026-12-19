#!/usr/bin/python3
"""
Runs real OpenPrinting CUPS/IPP executables (not protocol doubles) for sealed printing tests,
holding the receiver's document command until told to succeed or fail.
JSON lines on stdin/stdout are fixture control only, never print traffic.
"""

import ctypes
import hashlib
import http.client
import json
import os
from pathlib import Path
import pwd
import queue
import re
import select
import shlex
import signal
import socket
import struct
import subprocess
import sys
import threading
import time


#: libavahi-client's assertion that can abort the IPP receiver, and how many
#: receivers start before that abort is no longer taken for its bug.
AVAHI_WATCH_GLUE_ABORT = "dbus-watch-glue.c"
SINK_START_ATTEMPTS = 3


def _publish_whole(path, data, encoding="utf-8"):
    """Atomically replace `path` so pollers never see partial writes; duplicates
    `scripts/atomic_file.py` because this script runs standalone beside the headless session.
    """
    path = Path(path)
    staged = path.with_name(f".{path.name}.{os.urandom(6).hex()}.partial")
    with open(staged, "xb") as stream:
        stream.write(data.encode(encoding) if isinstance(data, str) else data)
    os.replace(staged, path)


def remaining(deadline):
    value = deadline - time.monotonic()
    if value <= 0:
        raise TimeoutError("the printing operation's hang guard expired")
    return value


def readonly_file_bind(source, destination):
    """Resolve symlinks in `destination` because bubblewrap refuses symlink bind targets (e.g.
    Fedora authselect's `/etc/nsswitch.conf`; the enclosing read-only root keeps the alias pointing
    there).
    """
    return ["--ro-bind", str(source), str(Path(destination).resolve(strict=True))]


def private_program(source, destination):
    """Copy host binary with mode `0700` owned by the fixture; Fedora's IPP backend is `0744`, which
    an unprivileged userns can read but cannot execute.
    """
    destination = Path(destination)
    _publish_whole(destination, Path(source).read_bytes())
    destination.chmod(0o700)
    return destination


def private_server_bin(source, destination):
    source, destination = Path(source), Path(destination)
    (destination / "backend").mkdir(parents=True, mode=0o700)
    private_program(source / "backend/ipp", destination / "backend/ipp")
    for entry in source.iterdir():
        if entry.name != "backend":
            (destination / entry.name).symlink_to(entry)
    return destination


def line(stream):
    value = stream.readline(1024 * 1024)
    if not value or not value.endswith(b"\n"):
        raise RuntimeError("printing control ended without a complete receipt")
    return json.loads(value)


def send(stream, value):
    stream.write(json.dumps(value, sort_keys=True).encode() + b"\n")
    stream.flush()


def attribute(tag, name, value):
    if isinstance(value, int):
        value = struct.pack(">i", value)
    elif isinstance(value, str):
        value = value.encode()
    name = name.encode()
    return bytes([tag]) + struct.pack(">H", len(name)) + name + struct.pack(">H", len(value)) + value


def decode(body, request):
    if len(body) < 9 or body[4:8] != struct.pack(">I", request):
        raise RuntimeError("IPP response names a different request")
    status = int.from_bytes(body[2:4], "big")
    if status >= 0x400:
        raise RuntimeError(f"IPP refused the observation: {status:#x}")
    groups, current, name = [], None, ""
    offset = 8
    while offset < len(body):
        tag = body[offset]
        offset += 1
        if tag == 3:
            return groups
        if tag < 16:
            current = {}
            groups.append((tag, current))
            continue
        fields = []
        for _ in range(2):
            if offset + 2 > len(body):
                raise RuntimeError("truncated IPP attribute length")
            size = int.from_bytes(body[offset:offset + 2], "big")
            offset += 2
            fields.append(body[offset:offset + size])
            offset += size
            if offset > len(body):
                raise RuntimeError("truncated IPP attribute")
        key, value = fields
        if key:
            name = key.decode()
        if current is None:
            raise RuntimeError("IPP attribute has no group")
        if tag in (0x21, 0x23):
            value = int.from_bytes(value, "big")
        elif tag == 0x22:
            value = value == b"\x01"
        else:
            value = value.decode(errors="replace")
        current.setdefault(name, []).append(value)
    raise RuntimeError("IPP response has no end of attributes")


class UnixHttp(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


class Ipp:
    def __init__(self, endpoint, uri):
        self.endpoint, self.uri, self.serial = endpoint, uri, 0

    def request(self, operation, deadline, extra=()):
        self.serial += 1
        body = struct.pack(">BBHI", 2, 0, operation, self.serial) + b"\x01"
        for tag, key, value in [(0x47, "attributes-charset", "utf-8"),
                                (0x48, "attributes-natural-language", "en"),
                                (0x45, "printer-uri", self.uri), *extra]:
            body += attribute(tag, key, value)
        body += b"\x03"
        connection = (UnixHttp(self.endpoint, remaining(deadline))
                      if isinstance(self.endpoint, str)
                      else http.client.HTTPConnection(*self.endpoint, timeout=remaining(deadline)))
        try:
            connection.request("POST", "/" + self.uri.split("/", 3)[3], body,
                               {"Content-Type": "application/ipp", "Connection": "close"})
            response = connection.getresponse()
            data = response.read(4 * 1024 * 1024 + 1)
            if response.status != 200 or len(data) > 4 * 1024 * 1024:
                raise RuntimeError(f"invalid IPP HTTP response: {response.status}")
            return decode(data, self.serial)
        finally:
            connection.close()

    def jobs(self, deadline):
        return [fields for tag, fields in self.request(0xA, deadline, [
            (0x42, "requesting-user-name", pwd.getpwuid(os.getuid()).pw_name),
            (0x44, "which-jobs", "all"), (0x22, "my-jobs", b"\x00"),
            (0x44, "requested-attributes", "all")]) if tag == 2]


def birth(pid):
    # A PID alone is not an identity. The owner is a subreaper, so descendants
    # cannot escape its ancestry by daemonizing or starting another session.
    stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return {"pid": pid, "start_ticks": int(stat[19])}


def document_command():
    control = Path(os.environ["SEEDDESK_PRINTING_CONTROL"])
    document = Path(sys.argv[-1])
    data = document.read_bytes()
    if not data.startswith(b"%PDF-"):
        raise RuntimeError("the real receiver did not deliver a PDF")
    with socket.socket(socket.AF_UNIX) as peer:
        peer.connect(str(control))
        stream = peer.makefile("rwb", buffering=0)
        send(stream, {"kind": "document", "birth": birth(os.getpid()),
                      "sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data),
                      "path": str(document), "options": {
                          key: value for key, value in os.environ.items()
                          if key.startswith("IPP_") or key == "CONTENT_TYPE"}})
        release = line(stream)
        if release not in ({"finish": "success"}, {"finish": "failure"}):
            raise RuntimeError("invalid document completion decision")
    if release["finish"] == "failure":
        print("ERROR: Explicit fixture document failure.", file=sys.stderr)
        return 1
    print("ATTR: job-impressions=1 job-impressions-completed=1", file=sys.stderr)
    return 0


class Services:
    def __init__(self, root, guard, programs):
        self.root, self.guard = Path(root), guard
        self.programs = programs
        self.children, self.logs, self.events, self.reaped = [], {}, {}, []
        self.documents = {}
        self.listener = None
        self.sink = self.cups = None
        self.queue = "NativeFixture"
        self.socket = self.root / "cups.sock"
        self.env = {"HOME": str(self.root / "home"), "CUPS_SERVER": str(self.socket),
                    "CUPS_SERVERROOT": str(self.root / "conf"), "LC_ALL": "C.UTF-8",
                    "PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "TMPDIR": str(self.root / "tmp")}
        if ctypes.CDLL(None, use_errno=True).prctl(36, 1, 0, 0, 0):
            raise OSError(ctypes.get_errno(), "become printing child subreaper")

    def deadline(self):
        return time.monotonic() + self.guard

    def spawn(self, label, argv):
        process = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.PIPE, env=self.env, start_new_session=True)
        identity = {"pid": process.pid}
        self.children.append((label, process, identity))
        identity.update(birth(process.pid))
        events = queue.Queue()
        self.events[label] = events
        # Each process keeps its own lines: a receiver started again must not
        # collect the late lines of the one it replaced.
        logs = self.logs[label] = []

        def drain():
            with process.stderr, (self.root / (label + ".log")).open("ab") as logfile:
                for raw in iter(process.stderr.readline, b""):
                    logfile.write(raw)
                    logfile.flush()
                    text = raw.decode(errors="replace").rstrip()
                    logs.append(text)
                    if len(logs) > 2048:
                        del logs[0]
                    events.put(text)
            events.put(None)

        threading.Thread(target=drain, daemon=True).start()
        return process, events

    def logged(self, events, text, deadline):
        while True:
            try:
                value = events.get(timeout=remaining(deadline))
            except queue.Empty as error:
                raise TimeoutError(f"printing service did not publish {text}") from error
            if value is None:
                # EOF remains observable after a failed readiness wait. The
                # receiver's abort classifier must be able to drain to that
                # same end without waiting for output that cannot arrive.
                events.put(None)
                raise RuntimeError(f"printing service exited before {text}: {self.logs}")
            if text in value:
                return value

    def run(self, args, deadline):
        child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, env=self.env, start_new_session=True)
        identity = {"pid": child.pid}
        self.children.append((args[0], child, identity))
        identity.update(birth(child.pid))
        stdout, stderr = child.communicate(timeout=remaining(deadline))
        if child.returncode:
            raise RuntimeError(f"{args[0]} failed: {stderr.decode(errors='replace')}")
        return stdout.decode()

    def start(self):
        deadline = self.deadline()
        if [name for _, name in socket.if_nameindex()] != ["lo"]:
            raise RuntimeError("real printing services require the seal's private loopback-only network")
        self.root.mkdir(mode=0o700)
        for name in ("home", "conf", "spool", "cache", "state", "tmp", "sink"):
            (self.root / name).mkdir(mode=0o700)
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(self.root / "document.sock"))
        self.listener.listen()
        self.env["SEEDDESK_PRINTING_CONTROL"] = str(self.root / "document.sock")
        # This build of ippeveprinter initializes libavahi even with `-r off`.
        # Own that prerequisite too, with publication disabled. This is not a
        # substitute for discovery on a machine's advertised interfaces.
        address = "unix:path=" + str(self.root / "bus.sock")
        self.env["DBUS_SYSTEM_BUS_ADDRESS"] = address
        bus = self.root / "bus.conf"
        _publish_whole(bus, '<busconfig><type>system</type><listen>' + address
                       + '</listen><policy context="default"><allow user="*"/>'
                       + '<allow own="*"/><allow send_destination="*"/>'
                       + '<allow receive_sender="*"/></policy></busconfig>')
        _, events = self.spawn("bus", ["/usr/bin/dbus-daemon", "--nofork", "--nopidfile",
                                       "--print-address=2", "--config-file=" + str(bus)])
        self.logged(events, address, deadline)
        Path("/run/avahi-daemon").mkdir(mode=0o700)
        avahi = self.root / "avahi.conf"
        _publish_whole(avahi, "[server]\nhost-name=seeddesk-native-printing\nuse-ipv4=yes\n"
                         "use-ipv6=no\nallow-interfaces=lo\nenable-dbus=yes\n"
                         "[wide-area]\nenable-wide-area=no\n[publish]\n"
                         "disable-publishing=yes\npublish-addresses=no\npublish-hinfo=no\n"
                         "publish-workstation=no\n[reflector]\nenable-reflector=no\n")
        # Avahi insists on its named account's runtime ownership, including
        # with --no-drop-root. A child mount namespace supplies that one name
        # at the already mapped test uid; host NSS and account files stay read-only.
        passwd = self.root / "avahi-passwd"
        _publish_whole(passwd, f"avahi:x:{os.getuid()}:{os.getgid()}:Fixture:/:/usr/sbin/nologin\n")
        group = self.root / "avahi-group"
        _publish_whole(group, f"avahi:x:{os.getgid()}:\n")
        nsswitch = self.root / "avahi-nsswitch.conf"
        _publish_whole(nsswitch, "passwd: files\ngroup: files\nhosts: files\n")
        hosts = self.root / "avahi-hosts"
        _publish_whole(hosts, "127.0.0.1 localhost seeddesk-native-printing\n"
                         "::1 localhost seeddesk-native-printing\n")
        (self.root / "avahi-config").mkdir()
        _, events = self.spawn("avahi", ["/usr/bin/bwrap", "--unshare-user", "--die-with-parent",
            "--ro-bind", "/", "/", "--bind", "/run/avahi-daemon", "/run/avahi-daemon",
            *readonly_file_bind(passwd, "/etc/passwd"),
            *readonly_file_bind(group, "/etc/group"),
            *readonly_file_bind(nsswitch, "/etc/nsswitch.conf"),
            *readonly_file_bind(hosts, "/etc/hosts"),
            "--ro-bind", str(self.root / "avahi-config"), "/etc/avahi",
            self.programs["avahi"], "--no-drop-root", "--no-chroot", "--no-rlimits",
            "--no-proc-title", "-f", str(avahi)])
        self.logged(events, "Server startup complete.", deadline)
        callback = self.root / "consume"
        _publish_whole(callback, "#!/bin/sh\nexec /usr/bin/python3 -I -B "
                            + shlex.quote(str(Path(__file__).resolve())) + ' document "$@"\n')
        callback.chmod(0o700)
        self.start_sink(callback, deadline)
        user = pwd.getpwuid(os.getuid()).pw_name
        server_bin = private_server_bin(self.programs["cups_server_bin"], self.root / "server-bin")
        files = self.root / "cups-files.conf"
        _publish_whole(files, "\n".join([
            f"ServerRoot {self.root / 'conf'}", f"StateDir {self.root / 'state'}",
            f"RequestRoot {self.root / 'spool'}", f"CacheDir {self.root / 'cache'}",
            f"TempDir {self.root / 'tmp'}", f"ServerKeychain {self.root / 'conf/ssl'}",
            f"Printcap {self.root / 'state/printcap'}", f"ServerBin {server_bin}",
            "DataDir /usr/share/cups", "ErrorLog stderr", "AccessLog /dev/null", "PageLog /dev/null",
            f"User {user}", f"Group {os.getgid()}", "SystemGroup root", "FileDevice No",
            "LogFilePerm 0600", "ConfigFilePerm 0600", "PeerCred on", ""]))
        config = self.root / "cupsd.conf"
        _publish_whole(config, "\n".join([
            f"Listen {self.socket}", "ServerName localhost", "LogLevel debug", "Browsing No",
            "WebInterface No", "DefaultAuthType None", "PreserveJobFiles Yes", "PreserveJobHistory Yes",
            "ErrorPolicy abort-job", "<Location />", "Order allow,deny", "Allow all", "</Location>",
            "<Policy default>", "<Limit All>", "Order allow,deny", "Allow all", "</Limit>", "</Policy>", ""]))
        # Stage a private copy of `cupsd`: host `/usr/sbin/cupsd`'s AppArmor profile rejects signals
        # from the `seeddesk-userns` sandbox, preventing stop/reap.
        # Running our own copy keeps it under fixture confinement (like the passthrough PPD below).
        cupsd = private_program(self.programs["cupsd"], self.root / "cupsd")
        _, events = self.spawn("cups", [str(cupsd), "-f", "-c", str(config), "-s", str(files)])
        self.logged(events, "Resuming new connection processing...", deadline)
        self.cups = Ipp(str(self.socket), f"ipp://localhost/printers/{self.queue}")
        # Only this private scheduler sees the queue administration. Installed
        # cups-pk-helper authorization and Avahi remain machine witnesses.
        self.run([self.programs["lpadmin"], "-p", self.queue, "-E", "-v", self.sink.uri,
                  "-m", "everywhere", "-o", "printer-error-policy=abort-job"], deadline)
        # Strip `*cupsFilter:`/`*cupsFilter2:` to keep queried capabilities without document
        # conversion: AppArmor filter transitions fail under `no_new_privileges`.
        # Qualifies scheduling/IPP/PDF delivery only, not the installed driver/filter pipeline.
        generated = (self.root / "conf/ppd" / (self.queue + ".ppd")).read_text()
        passthrough = self.root / "pdf-passthrough.ppd"
        _publish_whole(passthrough, "\n".join(text for text in generated.splitlines()
                                        if not text.startswith(("*cupsFilter:", "*cupsFilter2:")))
                               + '\n*cupsFilter2: "application/pdf application/pdf 0 -"\n')
        self.run([self.programs["lpadmin"], "-p", self.queue, "-P", str(passthrough)], deadline)
        self.run([self.programs["lpadmin"], "-d", self.queue], deadline)
        printer = [value for tag, value in self.cups.request(0xB, deadline) if tag == 4]
        if len(printer) != 1 or printer[0].get("device-uri") != [self.sink.uri]:
            raise RuntimeError("the scheduler queue does not name its allocated receiver")
        if self.cups.jobs(deadline) or self.sink.jobs(deadline):
            raise RuntimeError("a fresh printing allocation already contains jobs")
        return {"socket": str(self.socket), "home": str(self.root / "home"), "user": user,
                "queue": self.queue, "receiver": self.sink.uri, "driver": "pdf-passthrough",
                "children": [dict(identity, label=label) for label, _, identity in self.children
                             if label in ("cups", "sink", "avahi", "bus")]}

    def start_sink(self, callback, deadline):
        """
        Start IPP receiver, retrying up to `SINK_START_ATTEMPTS` (3) if `libavahi-client` aborts on
        an unexpected D-Bus watch-glue dispatch status on its first request.
        Safe because a fresh receiver holds no job; any other failure or a third abort still fails.
        """

        for attempt in range(1, SINK_START_ATTEMPTS + 1):
            # Port zero asks the receiver to choose and report its actual listener.
            process, events = self.spawn("sink", [self.programs["ippeveprinter"], "-r", "off",
                "-p", "0", "-2", "-s", "20,10", "-f", "application/pdf", "-k", "-v",
                "-d", str(self.root / "sink"), "-c", str(callback), "SeedDesk Native Fixture"])
            try:
                listening = self.logged(events, "Listening on port ", deadline)
                port = int(listening.split("Listening on port ")[1].split(".")[0])
                self.logged(events, "printer-uuid=", deadline)
                self.sink = Ipp(("localhost", port), f"ipp://localhost:{port}/ipp/print")
                printer = [value for tag, value in self.sink.request(0xB, deadline) if tag == 4]
            except (OSError, RuntimeError):
                if attempt == SINK_START_ATTEMPTS or not self.avahi_aborted(process, events, deadline):
                    raise
                # The aborted receiver is reaped; it is no child to report.
                self.children = [child for child in self.children if child[1] is not process]
                continue
            if len(printer) != 1 or "application/pdf" not in printer[0].get("document-format-supported", []):
                raise RuntimeError("the allocated IPP receiver did not publish PDF readiness")
            return

    def avahi_aborted(self, process, events, deadline):
        """Check whether receiver hit `libavahi-client`'s watch-glue assertion; drains output to EOF
        after `wait()` because the assertion line may arrive after reaping.
        """

        try:
            process.wait(timeout=remaining(deadline))
            lines = []
            while (text := events.get(timeout=remaining(deadline))) is not None:
                lines.append(text)
        except (subprocess.TimeoutExpired, queue.Empty, TimeoutError):
            return False
        return process.returncode == -signal.SIGABRT and any(
            AVAHI_WATCH_GLUE_ABORT in text for text in lines + self.logs.get("sink", []))

    def receive_document(self, deadline):
        self.listener.settimeout(remaining(deadline))
        peer, _ = self.listener.accept()
        peer.settimeout(remaining(deadline))
        stream = peer.makefile("rwb", buffering=0)
        receipt = line(stream)
        job = int(receipt["options"]["IPP_JOB_ID"])
        if job in self.documents:
            raise RuntimeError("the receiver invoked a document twice")
        # The socket belongs to this receiver callback; keep it until a chosen
        # terminal result, independently of how quickly a test observes it.
        peer.settimeout(None)
        self.documents[job] = (receipt, peer, stream, None)
        info = self.run(["/usr/bin/pdfinfo", receipt["path"]], deadline)
        receipt["pages"] = int(next(text.split(":", 1)[1] for text in info.splitlines() if text.startswith("Pages:")))
        receipt["sink_job"] = job
        receipt["queue"] = self.queue
        receipt["receiver"] = self.sink.uri
        return receipt

    def inventory(self, deadline):
        return {"scheduler": self.cups.jobs(deadline), "sink": self.sink.jobs(deadline)}

    def finish(self, job, outcome):
        receipt, peer, stream, released = self.documents[job]
        if released or outcome not in ("success", "failure"):
            raise RuntimeError("the document has no unused completion decision")
        send(stream, {"finish": outcome})
        stream.close()
        peer.close()
        self.documents[job] = (receipt, peer, stream, outcome)
        return {"released": job, "outcome": outcome}

    def completed(self, scheduler, sink, deadline):
        receipt, _, _, released = self.documents[sink]
        if not released:
            raise RuntimeError("a held document cannot be complete")
        # This log is emitted after waitpid by the real receiver. The IPP
        # attributes below, not the log, decide the terminal job outcome.
        self.logged(self.events["sink"], f"[Job {sink}] Processing time was ", deadline)
        # CUPS's main poll can race its monitor on receiver abort and log `Job completed.` instead
        # of `Job canceled at printer.`.
        # Accept either local terminal log and bind the real outcome to the exact IPP state below.
        while True:
            value = self.logged(self.events["cups"], f"[Job {scheduler}] ", deadline)
            terminal = re.fullmatch(
                rf"[A-Z] \[[^\]\r\n]+\] \[Job {scheduler}\] (Job completed\.|Job canceled at printer\.)",
                value)
            if terminal:
                scheduler_state = 9 if terminal[1] == "Job completed." else 7
                break
        if released == "success" and scheduler_state != 9:
            raise RuntimeError("a successful receiver's scheduler job was not completed")
        inventory = self.inventory(deadline)
        if len(inventory["scheduler"]) != len(self.documents) or len(inventory["sink"]) != len(self.documents):
            raise RuntimeError("a print was lost or delivered more than once")
        for side, number, uri, state in (
                ("scheduler", scheduler, self.cups.uri, scheduler_state),
                ("sink", sink, self.sink.uri, 9 if released == "success" else 8)):
            jobs = [job for job in inventory[side] if job.get("job-id") == [number]]
            if len(jobs) != 1 or jobs[0].get("job-state") != [state]:
                raise RuntimeError(f"the exact {side} job does not match its terminal receipt: {jobs}")
            if jobs[0].get("job-printer-uri") != [uri]:
                raise RuntimeError(f"the {side} job belongs to a different destination")
        source = (self.root / "spool" / f"d{scheduler:05}-001").read_bytes()
        if hashlib.sha256(source).hexdigest() != receipt["sha256"]:
            raise RuntimeError("the passthrough receiver document differs from the scheduler's exact job")
        if Path(f"/proc/{receipt['birth']['pid']}").exists():
            try:
                if birth(receipt["birth"]["pid"]) == receipt["birth"]:
                    raise RuntimeError("the receiver's document command was not reaped")
            except FileNotFoundError:
                pass
        return dict(inventory, document=receipt, callback_reaped=True)

    def close(self):
        # Cleanup uses a new hang guard even after an operation exhausted its
        # own. Closing held callbacks first also permits ordinary daemon exit.
        deadline = self.deadline()
        for _, peer, stream, _ in self.documents.values():
            stream.close()
            peer.close()
        if self.listener:
            self.listener.close()
        for label, process, identity in reversed(self.children):
            if process.poll() is None:
                process.terminate()
            try:
                status = process.wait(timeout=remaining(deadline))
            except subprocess.TimeoutExpired:
                process.kill()
                status = process.wait(timeout=remaining(self.deadline()))
            self.reaped.append(dict(identity, label=label, status=status))
        # cupsd normally reaps its backends. Subreaper adoption makes even a
        # backend that detached or outlived a failed daemon ours to retire.
        while True:
            children = Path(f"/proc/self/task/{os.getpid()}/children").read_text().split()
            for value in children:
                pid = int(value)
                try:
                    descriptor = os.pidfd_open(pid)
                except ProcessLookupError:
                    continue
                try:
                    identity = birth(pid)
                    signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                    if not select.select([descriptor], [], [], remaining(deadline))[0]:
                        raise TimeoutError("a printing descendant did not retire")
                    _, status = os.waitpid(pid, 0)
                    self.reaped.append(dict(identity, label="adopted", status=status))
                finally:
                    os.close(descriptor)
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return {"reaped": self.reaped, "children_remaining": 0}
            if pid:
                self.reaped.append({"pid": pid, "label": "exited", "status": status})
            remaining(deadline)


def main():
    if sys.argv[1] == "document":
        return document_command()
    service = Services(sys.argv[1], float(sys.argv[2]), json.loads(sys.argv[3]))
    sequence = 0
    stopped = False
    try:
        send(sys.stdout.buffer, {"sequence": sequence, "result": service.start()})
        for raw in sys.stdin.buffer:
            request = json.loads(raw)
            if request["sequence"] != sequence + 1:
                raise RuntimeError("printing control request is stale or duplicated")
            sequence = request["sequence"]
            command = request["command"]
            deadline = service.deadline()
            if command == "document":
                result = service.receive_document(deadline)
            elif command == "inventory":
                result = service.inventory(deadline)
            elif command == "finish":
                result = service.finish(request["job"], request["outcome"])
            elif command == "completed":
                result = service.completed(request["scheduler"], request["sink"], deadline)
            elif command == "stop":
                result = service.close()
                stopped = True
            elif command == "crash":
                # Deliberate abrupt owner death: its outer custodian must
                # retire daemons and the held callback without this finally.
                os._exit(71)
            else:
                raise RuntimeError(f"unknown printing fixture command: {command}")
            send(sys.stdout.buffer, {"sequence": sequence, "result": result})
            if stopped:
                return 0
    except BaseException as error:
        send(sys.stdout.buffer, {"sequence": sequence, "error": str(error), "logs": service.logs})
        return 1
    finally:
        if not stopped:
            service.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

"""
Allocation-bound observations of the network-locations service using inherited host-dilated
deadlines (never literal socket timeouts) and never reading the Askpass secret `Running.token`.
Reads guest fs and mount namespace once per call with retained parent identities to prove transfers
and mounts by exact bytes and inodes rather than acknowledgements.
"""
from __future__ import annotations

from dataclasses import dataclass, field
import hashlib
import json
import shlex

from .operation import Deadline, ObservationToken, StaleObservation, operation_scope
from .sshfs_fixtures import SshfsConnection, SshfsConnectionState, SshfsEffect


# The large transfer the fault checks interrupt; a partial copy is anything
# shorter than the whole sparse source.
LARGE_BYTES = 512 * 1024 * 1024

# Use the caller's inherited host-dilated deadline instead of a fixed 5s timeout: under
# parallel-guest load, slow save replies exceeded fixed timeouts and were misread as a broken
# service.
SERVICE_CLIENT = r'''
import json, math, socket, struct, sys, time
request = json.loads(sys.argv[1])
seconds = request['seconds']
if type(seconds) not in (int, float) or not math.isfinite(seconds) or not 0 < seconds <= 960:
    raise RuntimeError('invalid inherited service reply allowance')
deadline = time.monotonic() + seconds
def remaining():
    value = deadline - time.monotonic()
    if value <= 0:
        raise TimeoutError('the network-locations service reply window expired')
    return value
s = socket.socket(socket.AF_UNIX)
s.settimeout(remaining())
s.connect('/run/user/%d/seeddesk-network-locations' % __import__('os').getuid())
body = json.dumps(request['operation']).encode()
s.sendall(struct.pack('<I', len(body)) + body)
def read(n):
    out = b''
    while len(out) < n:
        s.settimeout(remaining())
        part = s.recv(n - len(out))
        if not part:
            raise RuntimeError('the network-locations service closed early')
        out += part
    return out
size, = struct.unpack('<I', read(4))
if not 0 < size <= 8388608:
    raise RuntimeError('the network-locations service returned an invalid length')
print(read(size).decode())
'''


# Read guest paths inside the allocation, checking parents before/after and treating a rename
# between lstat and open as "changing".
# Destinations longer than one page are reported by size; source preservation streams the full
# all-zero fixture.
READ_FILES = r'''
import hashlib, json, os, stat, sys
request = json.loads(sys.argv[1])
root = request['root']
def node(path, *, follow=False, scan_zero=False):
    try:
        before = os.lstat(path)
    except FileNotFoundError:
        return {'kind': 'missing'}
    identity = [before.st_dev, before.st_ino]
    if stat.S_ISLNK(before.st_mode) and not follow:
        try:
            target = os.readlink(path)
            after = os.lstat(path)
        except FileNotFoundError:
            return {'kind': 'changing'}
        if [after.st_dev, after.st_ino] != identity or not stat.S_ISLNK(after.st_mode):
            return {'kind': 'changing'}
        return {'kind': 'link', 'identity': identity, 'target': target}
    if not stat.S_ISREG(before.st_mode):
        return {'kind': 'other', 'identity': identity}
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError:
        return {'kind': 'changing'}
    try:
        opened = os.fstat(descriptor)
        if not stat.S_ISREG(opened.st_mode):
            return {'kind': 'changing'}
        if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
            return {'kind': 'changing'}
        if scan_zero:
            nonzero = False
            read_bytes = 0
            while True:
                chunk = os.read(descriptor, 1024 * 1024)
                if not chunk:
                    break
                read_bytes += len(chunk)
                if chunk.count(0) != len(chunk):
                    nonzero = True
                    break
            after = os.fstat(descriptor)
            current = os.lstat(path)
            if ((opened.st_size, opened.st_mtime_ns, opened.st_ctime_ns)
                    != (after.st_size, after.st_mtime_ns, after.st_ctime_ns)
                    or [current.st_dev, current.st_ino] != identity):
                return {'kind': 'changing'}
            return {'kind': 'file', 'identity': identity, 'size': after.st_size,
                    'data': None, 'all_zero': not nonzero and read_bytes == after.st_size}
        data = os.read(descriptor, 4097)
        after = os.fstat(descriptor)
        if (opened.st_size, opened.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
            return {'kind': 'changing'}
        if len(data) > 4096:
            return {'kind': 'file', 'identity': identity, 'size': after.st_size, 'data': None}
        return {'kind': 'file', 'identity': identity, 'size': after.st_size,
                'data': data.decode('utf-8', 'surrogateescape'),
                'sha256': hashlib.sha256(data).hexdigest()}
    finally:
        os.close(descriptor)
answer = {'schema': 1, 'nodes': {name: node(path, scan_zero=name in request.get('zero_scan', [])) for name, path in request['paths'].items()},
          'flags': {name: os.path.exists(path) for name, path in request.get('flags', {}).items()}}
print(json.dumps(answer, separators=(',', ':')))
'''


@dataclass
class SshfsSource:

    guest: object
    session: object
    token: ObservationToken = field(init=False)
    #: The wrong host key the changed-host check plants; set by the owner after setup.
    wrong_host_key: str | None = None
    #: The last filesystem sample each effect read, kept for the failure
    #: diagnostics: an effect that never matched is explained by what it saw.
    last_samples: dict = field(default_factory=dict, init=False)
    #: Server path of the hidden partial file (``.<name>.seeddesk-partial``)
    #: the held transfer wrote in the projects folder; the fixture records it.
    partial: str | None = field(default=None, init=False)

    def __post_init__(self):
        self.token = self.guest.observation_authority.capture()

    def _client_request(self, operation: dict, deadline: Deadline) -> dict:
        self.token.check()
        with operation_scope(deadline, guest=self.guest) as bound:
            bound.check("dispatching the network-locations request")
            request = {"operation": operation, "seconds": max(0.5, bound.remaining)}
            # Preserve the client's exit status rather than a trailing `cat`'s: when the service is
            # still starting, the client must fail so callers wait instead of parsing error text as
            # a reply.
            answer = self.guest.ssh(
                "python3 -c " + shlex.quote(SERVICE_CLIENT) + " "
                + shlex.quote(json.dumps(request, separators=(",", ":")))
                + " < /dev/null > " + shlex.quote(self.session.root + "/client-out")
                + " 2>&1; status=$?; cat " + shlex.quote(self.session.root + "/client-out")
                + "; exit $status",
                check=False)
            bound.check("accepting the network-locations reply")
            self.token.check()
        if answer.returncode != 0:
            raise RuntimeError("the owned network-locations client failed: " + answer.stdout.strip())
        try:
            value = json.loads(answer.stdout)
        except json.JSONDecodeError:
            raise RuntimeError("the network-locations service returned no JSON reply: "
                               + answer.stdout.strip()[:512]) from None
        if type(value) is not dict:
            raise RuntimeError("the network-locations service returned no object reply")
        return value

    def call(self, operation: str, deadline: Deadline, **values) -> dict:
        return self._client_request({"operation": operation, **values}, deadline)

    def _connections(self, deadline: Deadline) -> list[dict]:
        reply = self.call("list", deadline)
        connections = reply.get("connections")
        if type(connections) is not list:
            raise RuntimeError("the service list reply omitted its connections")
        for connection in connections:
            if (type(connection) is not dict or type(connection.get("location")) is not dict
                    or type(connection["location"].get("id")) is not str
                    or type(connection.get("state")) is not str):
                raise RuntimeError("the service list reply has an invalid connection record")
            # The Askpass token is never observed. A question is public identity.
            if "location" in connection and "token" in connection.get("location", {}):
                raise RuntimeError("a service connection unexpectedly published a secret token")
        return connections

    def connections(self, deadline: Deadline) -> list[dict]:
        return self._connections(deadline)

    def view(self, location_id: str, deadline: Deadline) -> dict | None:
        for connection in self._connections(deadline):
            if connection["location"]["id"] == location_id:
                return connection
        return None

    def named(self, name: str, deadline: Deadline) -> dict | None:
        found = [connection for connection in self._connections(deadline)
                 if connection["location"].get("name") == name]
        if len(found) > 1:
            raise RuntimeError("the service lists more than one location named " + repr(name))
        return found[0] if found else None

    def hosts(self, deadline: Deadline) -> tuple[str, ...]:
        reply = self.call("hosts", deadline)
        hosts = reply.get("hosts")
        if type(hosts) is not list or any(type(host) is not str for host in hosts):
            raise RuntimeError("the service hosts reply is not a list of aliases")
        return tuple(hosts)

    def read_files(self, paths: dict, deadline: Deadline, *, flags: dict | None = None,
                   zero_scan: tuple[str, ...] = ()) -> dict:
        self.token.check()
        request = {"root": self.session.root, "paths": paths, "flags": flags or {},
                   "zero_scan": zero_scan}
        with operation_scope(deadline, guest=self.guest):
            answer = self.guest.ssh("python3 -c " + shlex.quote(READ_FILES) + " "
                                    + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(answer.stdout)
        if (type(value) is not dict or value.get("schema") != 1
                or type(value.get("nodes")) is not dict or type(value.get("flags")) is not dict):
            raise RuntimeError("the SSHFS source returned an unsupported filesystem record")
        for record in value["nodes"].values():
            if type(record) is not dict or record.get("kind") not in {
                    "missing", "changing", "file", "link", "other"}:
                raise RuntimeError("the SSHFS source returned an invalid filesystem node")
        self.token.check()
        return value

    def matches(self, effect: SshfsEffect, deadline: Deadline) -> bool | None:
        """Return True/False for allocation-bound effect completion, or None when a node was
        changing (unknown, never False) so callers wait instead of failing on a spurious mismatch.
        """
        if type(effect) is not SshfsEffect:
            raise TypeError("SSHFS effects use the declared finite effect type")
        root = self.session.root
        projects = self.session.projects
        logs = self.session.logs

        def read(paths, **extra):
            value = self.read_files(paths, deadline, **extra)
            self.last_samples[effect.name] = {"nodes": value["nodes"], "flags": value["flags"]}
            return value

        def settled(*records):
            return all(record["kind"] != "changing" for record in records)

        def text(record, expected):
            return record["kind"] == "file" and record["data"] == expected

        def held_partial():
            if self.partial is None:
                raise RuntimeError("no hidden partial file of the transfer was recorded")
            return self.partial

        if effect is SshfsEffect.MATCH_EXECUTED:
            return read({}, flags={"match": root + "/match-executed"})["flags"]["match"]
        if effect is SshfsEffect.UI_COPY:
            value = read({"copied": projects + "/copied.txt", "link": projects + "/link"})["nodes"]
            copied, link = value["copied"], value["link"]
            if not settled(copied, link):
                return None
            return text(copied, "from-ui") and link["kind"] == "link" and link["target"] == "copied.txt"
        if effect is SshfsEffect.COPY_CONFLICT:
            value = read({"copy": projects + "/copied (copy).txt",
                          "original": projects + "/copied.txt"})["nodes"]
            copy, original = value["copy"], value["original"]
            if not settled(copy, original):
                return None
            # The guest hashes the same bounded sample retained as evidence.
            # Its size must match too: a short read of a longer file must never
            # certify only a prefix as the complete conflict copy.
            payload = b"from-ui"
            return (copy["kind"] == "file" and copy["size"] == len(payload)
                    and copy.get("sha256") == hashlib.sha256(payload).hexdigest()
                    and text(original, "from-ui"))
        if effect is SshfsEffect.RAW_NAME_KEPT:
            # The name is one raw 0xFF byte; the JSON carries its escaped spelling.
            raw = read({"raw": projects + "/raw-\udcff"})["nodes"]["raw"]
            return None if not settled(raw) else text(raw, "raw")
        if effect is SshfsEffect.TERMINAL_WROTE_THROUGH:
            created = read({"created": projects + "/created"})["nodes"]["created"]
            return None if not settled(created) else text(created, "from-terminal")
        if effect in {SshfsEffect.TRASH_REFUSED, SshfsEffect.RENAME_REFUSED,
                      SshfsEffect.SAME_FILESYSTEM_MOVE_REFUSED, SshfsEffect.CROSS_FILESYSTEM_MOVE_REFUSED}:
            absent = {SshfsEffect.TRASH_REFUSED: None,
                      SshfsEffect.RENAME_REFUSED: projects + "/renamed.txt",
                      SshfsEffect.SAME_FILESYSTEM_MOVE_REFUSED: projects + "/rename-target/copied.txt",
                      SshfsEffect.CROSS_FILESYSTEM_MOVE_REFUSED: self.session.move_target + "/copied.txt"}[effect]
            value = read({"original": projects + "/copied.txt"},
                         flags={} if absent is None else {"moved": absent})
            original = value["nodes"]["original"]
            if not settled(original):
                return None
            return text(original, "from-ui") and not value["flags"].get("moved", False)
        if effect is SshfsEffect.DRAG_REFUSED:
            value = read({"source": self.session.copy_source + "/drag-source.txt"},
                         flags={"moved": projects + "/drag-source.txt"})
            source = value["nodes"]["source"]
            if not settled(source):
                return None
            return text(source, "drag-original") and not value["flags"]["moved"]
        if effect is SshfsEffect.NOTEPAD_SAVED:
            saved = read({"saved": projects + "/notepad.txt"})["nodes"]["saved"]
            return None if not settled(saved) else text(saved, "Saved from Notepad")
        if effect is SshfsEffect.HOST_KEY_RECORDED:
            known = read({"known": root + "/unknown-hosts"})["nodes"]["known"]
            if not settled(known):
                return None
            return known["kind"] == "file" and known["data"] is not None and "ssh-ed25519" in known["data"]
        if effect is SshfsEffect.CHANGED_KEY_EVIDENCE_KEPT:
            if not self.wrong_host_key:
                raise RuntimeError("the changed-key evidence needs the planted wrong host key")
            wrong = read({"wrong": root + "/wrong-known-hosts"})["nodes"]["wrong"]
            if not settled(wrong):
                return None
            return wrong["kind"] == "file" and wrong["data"] is not None and self.wrong_host_key in wrong["data"]
        if effect is SshfsEffect.PARTIAL_RETAINED:
            partial = read({"partial": held_partial()})["nodes"]["partial"]
            if not settled(partial):
                return None
            return partial["kind"] == "file" and 0 < partial["size"] < LARGE_BYTES
        if effect is SshfsEffect.PARTIAL_REMOVED:
            partial = read({"partial": held_partial()})["nodes"]["partial"]
            return None if not settled(partial) else partial["kind"] == "missing"
        if effect is SshfsEffect.SOURCE_UNCHANGED:
            source = read({"source": self.session.large_source + "/large.bin"}, zero_scan=("source",))["nodes"]["source"]
            if not settled(source):
                return None
            return (source["kind"] == "file" and source["size"] == LARGE_BYTES
                    and source.get("all_zero") is True)
        if effect is SshfsEffect.FULL_DISK_UNTOUCHED:
            landed = read({}, flags={"landed": self.session.full + "/large.bin",
                                     "partial": self.session.full + "/.large.bin.seeddesk-partial"})["flags"]
            return not landed["landed"] and not landed["partial"]
        if effect is SshfsEffect.DENIED_UNTOUCHED:
            return not read({}, flags={"landed": self.session.denied + "/large.bin"})["flags"]["landed"]
        if effect is SshfsEffect.READ_ONLY_KEPT:
            return not read({}, flags={"refused": logs + "/refused"})["flags"]["refused"]
        if effect is SshfsEffect.READ_ONLY_COPY_ABSENT:
            return not read({}, flags={"landed": logs + "/large.bin"})["flags"]["landed"]
        if effect is SshfsEffect.NOTE_KEPT:
            note = read({"note": projects + "/note"})["nodes"]["note"]
            return None if not settled(note) else text(note, "original")
        if effect is SshfsEffect.OLD_HANDLE_INVALIDATED:
            result = read({"result": root + "/handle-result.json"})["nodes"]["result"]
            if not settled(result):
                return None
            if result["kind"] != "file" or not result["data"]:
                return False
            try:
                value = json.loads(result["data"])
            except ValueError:
                return False
            return type(value) is dict and type(value.get("errno")) is int
        raise TypeError("this effect requires the backend's specialised observation")


def parse_state(text: object) -> SshfsConnectionState:
    for state in SshfsConnectionState:
        if state.value == text:
            return state
    raise RuntimeError("the service published an unsupported connection state: " + repr(text))


def connection_of(view: dict) -> SshfsConnection:
    location = view["location"]
    local_path = view.get("local_path")
    return SshfsConnection(location["id"], location.get("name", ""),
                           local_path if type(local_path) is str and local_path else None)

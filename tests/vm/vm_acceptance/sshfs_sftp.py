"""
Transparent SFTP relay over real OpenSSH sftp-server (never invents results): serializes packets and
holds the 2nd WRITE to the 1st write-capable OPEN of `.<name>[.<n>].seeddesk-partial` in an armed
folder after the 1st WRITE succeeds.
Receipts bind relay, server, handle, request, and opened name so stale markers or other connections
cannot trigger the fault.
"""
from __future__ import annotations

import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import struct
import subprocess
import sys
import time


def same_receipt(actual, expected):
    """Compare finite receipt values without Python's bool/int/float aliases."""
    if type(actual) is not type(expected):
        return False
    if type(expected) is dict:
        return (actual.keys() == expected.keys()
                and all(same_receipt(actual[key], value) for key, value in expected.items()))
    if type(expected) in (list, tuple):
        return (len(actual) == len(expected)
                and all(same_receipt(left, right) for left, right in zip(actual, expected)))
    return type(expected) in (str, int, bool, type(None)) and actual == expected


def birth(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return {"pid": pid, "birth": int(fields[19])}


class Pin:
    """A live birth verified on both sides of acquiring its kernel handle."""

    def __init__(self, identity):
        self.identity = identity
        if birth(identity["pid"]) != identity:
            raise RuntimeError("SSHFS process birth changed")
        self.fd = os.pidfd_open(identity["pid"])
        try:
            if birth(identity["pid"]) != identity:
                raise RuntimeError("SSHFS process birth changed while pinning")
        except BaseException:
            self.close()
            raise

    def close(self):
        os.close(self.fd)

    def send(self, number):
        try:
            signal.pidfd_send_signal(self.fd, number)
        except ProcessLookupError:
            pass

    def exited(self):
        return bool(select.select([self.fd], [], [], 0)[0])


def enter_namespace(identity):
    """Join a retained namespace descriptor, never a later numeric PID lookup."""
    if birth(identity["pid"]) != identity:
        raise RuntimeError("the pre-existing terminal is not the retained process birth")
    descriptor = os.open(f"/proc/{identity['pid']}/ns/mnt", os.O_RDONLY)
    try:
        if birth(identity["pid"]) != identity:
            raise RuntimeError("the retained terminal changed during namespace entry")
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.setns(descriptor, 0) != 0:
            raise OSError(ctypes.get_errno(), "the retained namespace could not be entered")
    finally:
        os.close(descriptor)


def helper_processes(location, *, kill=False, proc=Path("/proc")):
    """Pin the complete matching set before any deliberate helper kill."""
    marker = ("SEEDDESK_SSH_LOCATION=" + location).encode()
    pins = []

    def matches(entry):
        return (Path(os.readlink(entry / "exe")).name == "sshfs"
                and marker in (entry / "environ").read_bytes().split(b"\0"))

    def acquire(entry):
        identity = birth(int(entry.name))
        if not matches(entry):
            return None
        pin = Pin(identity)
        try:
            if not matches(entry) or birth(identity["pid"]) != identity:
                raise RuntimeError("the matching SSHFS helper changed during admission")
        except BaseException:
            pin.close()
            raise
        return pin

    try:
        for entry in proc.iterdir():
            if not entry.name.isdigit():
                continue
            try:
                pin = acquire(entry)
            except OSError as error:
                if error.errno in (errno.ENOENT, errno.ESRCH):
                    continue
                raise
            if pin is not None:
                pins.append(pin)
        if kill:
            if len(pins) != 1:
                raise RuntimeError(f"expected exactly one SSHFS helper for the location, found {len(pins)}")
            # ESRCH is not successful deliberate fault consumption. The
            # caller retains uncertainty and must never replay this mutation.
            signal.pidfd_send_signal(pins[0].fd, signal.SIGKILL)
        return [pin.identity for pin in pins]
    finally:
        for pin in pins:
            pin.close()


def listener_ready(identity, port):
    """Prove the owned process holds the loopback listening socket, without connecting."""
    if birth(identity["pid"]) != identity:
        raise RuntimeError("the listener was replaced before readiness")
    sockets = set()
    for descriptor in Path(f"/proc/{identity['pid']}/fd").iterdir():
        try:
            sockets.add(os.readlink(descriptor))
        except FileNotFoundError:
            pass
    address = f"0100007F:{port:04X}"
    for line in Path("/proc/net/tcp").read_text().splitlines()[1:]:
        fields = line.split()
        if fields[1] == address and fields[3] == "0A" and f"socket:[{fields[9]}]" in sockets:
            if birth(identity["pid"]) != identity:
                raise RuntimeError("the listener changed during readiness")
            return True
    return False


def unix_listener_ready(identity, path):
    if birth(identity["pid"]) != identity:
        raise RuntimeError("the SSH agent changed before readiness")
    sockets = set()
    for descriptor in Path(f"/proc/{identity['pid']}/fd").iterdir():
        try:
            sockets.add(os.readlink(descriptor))
        except FileNotFoundError:
            pass
    # Linux /proc/net/unix lists all host sockets as raw bytes; abstract sockets from other programs
    # (e.g. 0xf7) fail UTF-8 decoding.
    # Use os.fsdecode on raw bytes so non-UTF-8 names cannot match `path` or abort the scan.
    for row in os.fsdecode(Path("/proc/net/unix").read_bytes()).splitlines()[1:]:
        fields = row.split()
        if (len(fields) == 8 and fields[7] == path and fields[3] == "00010000"
                and f"socket:[{fields[6]}]" in sockets):
            if birth(identity["pid"]) != identity:
                raise RuntimeError("the SSH agent changed during readiness")
            return True
    return False


def cgroup(pid):
    rows = Path(f"/proc/{pid}/cgroup").read_text().splitlines()
    groups = [row[3:] for row in rows if row.startswith("0::")]
    if len(groups) != 1:
        raise RuntimeError("the SSHFS fixture requires one unified process group")
    return groups[0]


def serve_listener(root, port, scope, seconds, announce, *, sshd, sftp_server):
    """The already admitted unit owns the listener before it can fork or listen."""
    if cgroup(os.getpid()) != scope["cgroup"]:
        raise RuntimeError("the SSHFS listener is outside its admitted unit")
    config = root / f"sshd-{port}.conf"
    subsystem = "Subsystem sftp " + " ".join(shlex.quote(value) for value in (
        "/usr/bin/python3", str(root / "sftp-relay.py"), "relay", str(root),
        json.dumps(scope, separators=(",", ":")).encode().hex(), sftp_server))
    config.write_text((root / f"sshd-{port}.template").read_text() + subsystem + "\n")  # atomic-write: exempt written before sshd, which reads it, starts
    command = [sshd, "-D", "-f", str(config), "-E", str(root / f"sshd-{port}.log")]
    with (root / f"sshd-{port}.startup.log").open("ab") as log:
        child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
    try:
        identity = birth(child.pid)
        if cgroup(child.pid) != scope["cgroup"]:
            raise RuntimeError("the SSHFS listener escaped its admitted unit")
        expires = time.monotonic() + seconds
        while not listener_ready(identity, port):
            if child.poll() is not None:
                raise RuntimeError("the owned SSH listener exited before readiness")
            if time.monotonic() >= expires:
                raise TimeoutError("the owned SSH listener never listened")
            time.sleep(.01)
        announce({"listener": identity, "port": port, "scope": scope})
        raise RuntimeError("the owned SSH listener ended: " + str(child.wait()))
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()


def retired(identity):
    try:
        return birth(identity["pid"]) != identity
    except (FileNotFoundError, ProcessLookupError):
        return True


def stop_server(pin, child, expires):
    """A direct parent's kernel stop receipt, with the original birth pinned."""
    pin.send(signal.SIGSTOP)
    while True:
        result = os.waitid(os.P_PIDFD, pin.fd, os.WSTOPPED | os.WNOHANG | os.WNOWAIT)
        if result is not None and result.si_code == os.CLD_STOPPED and result.si_status == signal.SIGSTOP:
            return
        if child.poll() is not None:
            raise RuntimeError("the real SFTP server ended before its stop receipt")
        if time.monotonic() >= expires:
            raise TimeoutError("the real SFTP server did not acknowledge its stop")
        time.sleep(.01)


def publish(path, value):
    temporary = path.with_name(path.name + f".{os.getpid()}.tmp")
    temporary.write_text(json.dumps(value, separators=(",", ":")))  # atomic-write: exempt staged sibling; os.replace publishes it whole
    temporary.replace(path)


def violation(root, allocation, owner, reason, request=None):
    path = root / ("transfer-" + allocation + ".violation.json")
    try:
        with path.open("x") as stream:
            value = {"allocation": allocation, "owner": owner, "reason": reason}
            if request is not None:
                value["request"] = request
            json.dump(value, stream)
    except FileExistsError:
        pass


def read_packet(stream):
    def exact(count, *, eof=False):
        value = bytearray()
        while len(value) < count:
            part = stream.read(count - len(value))
            if not part:
                if eof and not value:
                    return None
                raise RuntimeError("truncated SFTP packet")
            value.extend(part)
        return bytes(value)
    prefix = exact(4, eof=True)
    if prefix is None:
        return None
    size, = struct.unpack(">I", prefix)
    if not 1 <= size <= 1024 * 1024:
        raise RuntimeError("invalid SFTP packet length")
    return exact(size)


def write_packet(stream, body):
    stream.write(struct.pack(">I", len(body)) + body)
    stream.flush()


def string_at(body, offset):
    if len(body) < offset + 4:
        raise RuntimeError("truncated SFTP string length")
    size, = struct.unpack_from(">I", body, offset)
    end = offset + 4 + size
    if end > len(body):
        raise RuntimeError("truncated SFTP string")
    return body[offset + 4:end], end


def request_id(body):
    if len(body) < 5:
        raise RuntimeError("truncated SFTP request identity")
    return struct.unpack_from(">I", body, 1)[0]


def open_flags(packet, offset):
    if len(packet) < offset + 8:
        raise RuntimeError("truncated SFTP OPEN flags or attributes")
    flags, attributes = struct.unpack_from(">II", packet, offset)
    if flags & ~0x3f or not flags & 3:
        raise RuntimeError("invalid SFTP OPEN access flags")
    if attributes & ~0x8000000f:
        raise RuntimeError("invalid SFTP OPEN attribute flags")
    offset += 8
    for flag, size in ((1, 8), (2, 8), (4, 4), (8, 8)):
        if attributes & flag:
            offset += size
    if len(packet) < offset:
        raise RuntimeError("truncated SFTP OPEN attributes")
    if attributes & 0x80000000:
        if len(packet) < offset + 4:
            raise RuntimeError("truncated SFTP OPEN extended attribute count")
        count, = struct.unpack_from(">I", packet, offset)
        offset += 4
        if count > (len(packet) - offset) // 8:
            raise RuntimeError("truncated SFTP OPEN extended attributes")
        for _ in range(count):
            _, offset = string_at(packet, offset)
            _, offset = string_at(packet, offset)
    if offset != len(packet):
        raise RuntimeError("invalid SFTP OPEN payload")
    return flags


def successful_status(body, identity):
    return (len(body) >= 9 and body[0] == 101
            and request_id(body) == identity and struct.unpack_from(">I", body, 5)[0] == 0)


def hidden_partial(stage, name):
    return re.fullmatch(re.escape(stage) + r"/\.[^/\n]+\.seeddesk-partial", name) is not None


def relay(root, command, scope, incoming=None, outgoing=None):
    incoming = sys.stdin.buffer if incoming is None else incoming
    outgoing = sys.stdout.buffer if outgoing is None else outgoing
    child = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    target = None
    record = None
    record_path = None
    armed_allocation = None
    observed_allocation = None
    failure_allocation = None
    request = None
    handles = {}
    owner = None
    server_pin = None
    expires = None
    try:
        owner, server = birth(os.getpid()), birth(child.pid)
        server_pin = Pin(server)
        if cgroup(owner["pid"]) != scope["cgroup"] or cgroup(server["pid"]) != scope["cgroup"]:
            raise RuntimeError("the real SFTP relay or server left its owned unit")
        while (packet := read_packet(incoming)) is not None:
            kind = packet[0]
            identity = None if kind == 1 else request_id(packet)
            failure_allocation = armed_allocation or observed_allocation
            request = {"kind": kind, "id": identity, "pflags": None,
                       "phase": "unclaimed" if record is None else
                           "closed" if record["closed"] else "held" if record["held"] is not None else "open"}
            arm = None
            claiming = False
            if kind == 3:
                name, offset = string_at(packet, 5)
                try:
                    arm = json.loads((root / "transfer-arm.json").read_text())
                except FileNotFoundError:
                    pass
                if arm is not None and not hidden_partial(arm["stage"], os.fsdecode(name)):
                    arm = None
                if arm is not None:
                    observed_allocation = failure_allocation = arm["allocation"]
                    if arm["scope"] != scope:
                        # Evidence only; READ alone may use another listener
                        # without acquiring the original mutation allocation.
                        for label, value in (("listener_scope", scope), ("armed_scope", arm["scope"])):
                            request[label] = {
                                key: value.get(key) if isinstance(value, dict)
                                and type(value.get(key)) is str and len(value[key]) <= 256 else None
                                for key in ("unit", "invocation", "cgroup")}
                if len(packet) >= offset + 4:
                    request["pflags"], = struct.unpack_from(">I", packet, offset)
                flags = open_flags(packet, offset)
                # Only READ alone is non-mutating. CREATE/TRUNCATE/APPEND and
                # every write-capable OPEN must spend the one original claim.
                claiming = arm is not None and flags != 1
                if claiming:
                    if arm["scope"] != scope:
                        raise RuntimeError("the armed transfer was opened by another listener allocation")
                    armed_allocation = arm["allocation"]
                    expires = arm["expires"]
                    record_path = root / ("transfer-" + armed_allocation + ".json")
                    claim = root / ("transfer-" + armed_allocation + ".claim.json")
                    try:
                        with claim.open("x") as stream:
                            json.dump({"allocation": armed_allocation, "owner": owner, "scope": scope,
                                       "open_request": identity}, stream)
                    except FileExistsError:
                        request["claim_exists"] = True
                        violation(root, armed_allocation, owner, "the armed path was reopened", request)
                        raise RuntimeError("an armed transfer was reopened or replayed")
            handle = string_at(packet, 5)[0] if kind in (4, 6) else None
            opened = handles.get(handle)
            if opened is not None and opened[0] is not None:
                failure_allocation = opened[0]
            if kind == 6:
                if opened is not None and opened[1] == 1:
                    raise RuntimeError("a read-only SFTP handle was written")
                if handle == target and record["closed"] and (opened is None or opened[0] == record["allocation"]):
                    raise RuntimeError("the closed transfer handle was written again")
                if opened is None:
                    raise RuntimeError("a foreign SFTP handle was written")
            writing = (target is not None and kind == 6 and handle == target
                       and opened[0] == record["allocation"])
            if writing:
                if record["closed"]:
                    raise RuntimeError("the closed transfer handle was written again")
                _, offset = string_at(packet, 5)
                position, = struct.unpack_from(">Q", packet, offset)
                data, end = string_at(packet, offset + 8)
                if end != len(packet):
                    raise RuntimeError("invalid SFTP WRITE payload")
                if not data or position != record["completed_bytes"]:
                    raise RuntimeError("the armed transfer repeated or skipped a write offset")
                admitted = {"request": identity, "offset": position, "length": len(data),
                            "sha256": hashlib.sha256(data).hexdigest()}
                if record["completed_writes"] == 1:
                    stop_server(server_pin, child, expires)
                    record["held"] = admitted
                    record["server_stopped"] = True
                    publish(record_path, record)
                    release = root / ("transfer-" + record["allocation"] + ".release")
                    while True:
                        try:
                            answer = json.loads(release.read_text())
                        except FileNotFoundError:
                            time.sleep(.01)
                            continue
                        expected = {"allocation": record["allocation"], "owner": owner,
                                    "handle": record["handle"], "request": identity}
                        if not same_receipt(answer, expected):
                            raise RuntimeError("release does not name the held SFTP write")
                        break
                    server_pin.send(signal.SIGCONT)
                    record["held"] = None
                    record["server_stopped"] = False
                record["forwarded_writes"] += 1
                publish(record_path, record)
            write_packet(child.stdin, packet)
            reply = read_packet(child.stdout)
            if reply is None:
                raise RuntimeError("the real SFTP server ended before replying")
            if kind != 1 and request_id(reply) != identity:
                raise RuntimeError("the real SFTP reply names another request")
            if kind == 3 and reply[0] == 102:
                returned, end = string_at(reply, 5)
                if end != len(reply) or returned in handles:
                    raise RuntimeError("the real SFTP server reused a live handle or malformed its reply")
                handles[returned] = (None if arm is None else arm["allocation"], flags)
            if claiming and reply[0] == 102:
                target = returned
                record = {"allocation": arm["allocation"], "owner": owner, "server": server,
                          "scope": scope, "open_request": identity, "path": os.fsdecode(name),
                          "handle": target.hex(), "held": None,
                          "server_stopped": False, "last_write": None,
                          "forwarded_writes": 0, "completed_writes": 0, "completed_bytes": 0,
                          "closed": False, "close_request": None}
                publish(record_path, record)
            if writing:
                if not successful_status(reply, identity):
                    raise RuntimeError("an admitted fixture WRITE did not succeed")
                record["completed_writes"] += 1
                record["completed_bytes"] += len(data)
                record["last_write"] = admitted
                publish(record_path, record)
            if (target is not None and kind == 4 and handle == target and opened is not None
                    and opened[0] == record["allocation"] and opened[1] != 1):
                if not successful_status(reply, identity):
                    raise RuntimeError("the transfer handle did not close successfully")
                record["closed"] = True
                record["close_request"] = identity
                publish(record_path, record)
            if kind == 4 and successful_status(reply, identity):
                handles.pop(handle, None)
            write_packet(outgoing, reply)
    except BaseException as error:
        if failure_allocation is not None:
            violation(root, failure_allocation, owner, str(error), request)
        raise
    finally:
        # Direct-child reaping complements the already admitted unit's custody
        # of the full SSH tree, including abrupt relay/listener death.
        if child.poll() is None:
            child.kill()
        child.wait()
        if server_pin is not None:
            server_pin.close()
        child.stdin.close()
        child.stdout.close()


def digest(path, length=None):
    with path.open("rb") as stream:
        before = os.fstat(stream.fileno())
        remaining = before.st_size if length is None else length
        if not 0 <= remaining <= before.st_size:
            raise RuntimeError("the admitted transfer exceeds its source")
        size = remaining
        value = hashlib.sha256()
        while remaining:
            data = stream.read(min(remaining, 1024 * 1024))
            if not data:
                raise RuntimeError("the transfer source ended before its admitted prefix")
            value.update(data)
            remaining -= len(data)
        after = os.fstat(stream.fileno())
    if (before.st_ino, before.st_size, before.st_mtime_ns) != (after.st_ino, after.st_size, after.st_mtime_ns):
        raise RuntimeError("the retired transfer changed during its digest")
    return {"size": size, "sha256": value.hexdigest()}


def hold_handle(root, path, announce):
    # These are diagnostic identities, never authority to close or retire a
    # process. The enclosing admitted probe still owns this entire lifetime.
    identity = {}
    for name, pid in (("holder", os.getpid()), ("parent", os.getppid())):
        try:
            identity[name] = birth(pid)
        except OSError:
            identity[name] = None
    allocation = os.environ.get("SEEDDESK_VM_PROBE_ALLOCATION", "")
    if len(allocation) != 32 or any(value not in "0123456789abcdef" for value in allocation):
        allocation = None
    evidence = {"kind": "sshfs_handle_failure", "schema": 1,
                "allocation": allocation, **identity, "read": None,
                "close": "not_attempted", "publication": "not_attempted"}

    def failed(error):
        number = getattr(error, "errno", None)
        return {"error": type(error).__name__[:64],
                "errno": number if type(number) is int and 0 <= number <= 2147483647 else None}

    descriptor = None
    first = None
    read_error = None
    phase = "open"
    try:
        descriptor = os.open(path, os.O_RDONLY)
        opened = os.fstat(descriptor)
        evidence["descriptor"] = {"device": opened.st_dev, "inode": opened.st_ino}
        phase = "announce_open"
        announce({"opened": path})
        phase = "wait"
        while not (root / "handle-read").exists():
            time.sleep(.05)
        phase = "read"
        try:
            result = {"bytes": os.pread(descriptor, 32, 0).decode()}
        except OSError as error:
            read_error = error
            result = {"errno": error.errno}
        evidence["read"] = result
    except BaseException as error:
        if phase == "read":
            evidence["read"] = failed(error)
        first = (phase, error)
    finally:
        if descriptor is not None:
            try:
                # A failed close is uncertain, not permission to retry a
                # numeric descriptor which may already have been reused.
                os.close(descriptor)
                evidence["close"] = "returned"
            except BaseException as error:
                evidence["close"] = failed(error)
                if isinstance(error, OSError) and type(error.errno) is int and error.errno == errno.EIO:
                    # This payload is single-threaded after the owner's fork;
                    # the guardian has a separate descriptor table. Check this
                    # exact number before any open/publication can reuse it.
                    try:
                        os.fstat(descriptor)
                        evidence["close_check"] = "present"
                    except BaseException as check:
                        evidence["close_check"] = ("absent" if isinstance(check, OSError)
                            and type(check.errno) is int and check.errno == errno.EBADF else failed(check))
                if evidence.get("close_check") != "absent":
                    first = first or (("read", read_error) if read_error is not None else ("close", error))
    if first is None:
        phase = "publish"
        try:
            publish(root / "handle-result.json", result)
            evidence["publication"] = "returned"
            phase = "announce_closed"
            announce({"closed": path, "result": result})
        except BaseException as error:
            evidence["publication" if phase == "publish" else phase] = failed(error)
            first = ("read", read_error) if read_error is not None else (phase, error)
    if first is not None or "close_check" in evidence:
        evidence["primary"] = ({"phase": first[0], **failed(first[1])} if first is not None else None)
        if first is None:
            evidence["kind"] = "sshfs_handle_close"
        # Retain both outcomes without letting close/publication or this
        # optional record replace the original read error. No failure record
        # is a successful closed/result acknowledgement.
        try:
            encoded = json.dumps(evidence, ensure_ascii=True, separators=(",", ":"))
            if len(encoded) <= 4096:
                sys.stderr.write(encoded + "\n")
                sys.stderr.flush()
        except Exception:
            pass
        if first is not None:
            raise first[1].with_traceback(first[1].__traceback__)


def arm(root, request, seconds):
    if request["fault"] not in ("stop", "kill"):
        raise RuntimeError("unknown SSHFS transfer fault")
    if type(request.get("stage")) is not str or not request["stage"].startswith("/"):
        raise RuntimeError("the SSHFS transfer arm names no absolute destination folder")
    request = {**request, "expires": time.monotonic() + seconds}
    publish(root / "transfer-arm.json", request)


def resume(root, allocation):
    record = json.loads((root / ("transfer-" + allocation + ".json")).read_text())
    if (record["allocation"] != allocation or not record["server_stopped"]
            or record["held"] is None or record["closed"]):
        raise RuntimeError("no exact stopped write can be released")
    publish(root / ("transfer-" + allocation + ".release"),
            {"allocation": allocation, "owner": record["owner"], "handle": record["handle"],
             "request": record["held"]["request"]})


if __name__ == "__main__":
    mode, root = sys.argv[1], Path(sys.argv[2])
    if mode == "relay":
        relay(root, sys.argv[4:], json.loads(bytes.fromhex(sys.argv[3])))
    elif mode == "digest":
        print(json.dumps(digest(root, int(sys.argv[3]) if len(sys.argv) > 3 else None)))
    elif mode == "arm":
        arm(root, json.loads(sys.argv[3]), float(sys.argv[4]))
    elif mode == "resume":
        resume(root, sys.argv[3])
    else:
        raise RuntimeError("unknown SSHFS fixture operation")

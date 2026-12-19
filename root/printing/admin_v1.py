#!/usr/bin/python3 -I
"""Fixed, PolicyKit-authorized administration of one verified local scheduler.

It uses the scheduler's ordinary CUPS operations. No subprocesses,
configuration, plugins, environment-selected endpoints or reconnections are
used. The installed executable is the only entry point; the pure protocol
functions can also be imported by controlled fixtures.
"""

from __future__ import annotations

from collections import namedtuple
import ipaddress
import os
import pwd
import re
import socket
import stat
import struct
import sys
import time


INSTALLED_PATH = "/usr/lib/seeddesk/printing-admin-v1"
PREFIX = "seeddesk-printing-admin-v1"
# The request format callers send; another format is refused, never guessed.
REQUEST_VERSION = "2"
LIMIT = 128 * 1024
DETAIL_LIMIT = 4096
REQUEST_SECONDS = 15
CREDENTIALS = struct.Struct("3i")
# Room for the sender's credentials and for descriptors a peer might push,
# so any such descriptor is received and closed rather than kept.
ANCILLARY = socket.CMSG_SPACE(CREDENTIALS.size) + socket.CMSG_SPACE(64 * 4)
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\Z")
DECIMAL = re.compile(r"(?:0|[1-9][0-9]*)\Z")
PRINTER_ID_LIMIT = (1 << 31) - 1
NAME = re.compile(r"[A-Za-z0-9_.][A-Za-z0-9_.-]{0,126}\Z")
# `identity` is the decimal printer-id a deletion expects, or empty to create.
Request = namedtuple("Request", "operation endpoint scheduler name identity address")
Scheduler = namedtuple("Scheduler", "boot pid started device inode")
Receipt = namedtuple("Receipt", "status identity detail", defaults=("-", ""))
Response = namedtuple("Response", "status groups")


class Refusal(Exception):
    def __init__(self, status, detail):
        super().__init__(detail)
        self.status = status
        self.detail = detail


def normal_path(path):
    if (not path.startswith("/") or len(os.fsencode(path)) >= 108
            or any(part in ("", ".", "..") for part in path.split("/")[1:])
            or any(ord(char) < 32 or ord(char) == 127 for char in path)):
        raise Refusal("refused", "The selected local printing endpoint is invalid.")
    return path.split("/")[1:]


def positive_number(value, maximum=(1 << 64) - 1, minimum=1):
    if len(value) > 20 or not DECIMAL.fullmatch(value) or not minimum <= int(value) <= maximum:
        raise Refusal("refused", "The selected printing service identity is invalid.")
    return int(value)


def valid_address(address):
    if not 0 < len(address) <= 1024 or any(
            ord(char) <= 32 or ord(char) >= 127 or char in "@?#%\\\"'" for char in address):
        return False
    prefix = next((prefix for prefix in ("ipp://", "ipps://") if address.startswith(prefix)), None)
    if prefix is None or "/" not in address[len(prefix):]:
        return False
    authority, resource = address[len(prefix):].split("/", 1)
    if not authority or not resource or any(part in (".", "..") for part in resource.split("/")):
        return False
    if authority.startswith("["):
        host, separator, tail = authority[1:].partition("]")
        if not separator or (tail and not tail.startswith(":")):
            return False
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            return False
        port = tail[1:]
    else:
        host, separator, port = authority.partition(":")
        if not re.fullmatch(r"[A-Za-z0-9.-]+", host):
            return False
    return not port or (bool(re.fullmatch(r"[0-9]+", port)) and 0 < int(port) <= 65535)


def parse_request(arguments):
    if len(arguments) != 7 or arguments[0] != REQUEST_VERSION:
        raise Refusal("unsupported", "This printer administration request needs a supported helper version.")
    _, operation, endpoint, scheduler, name, identity, address = arguments
    return make_request(operation, endpoint, scheduler, name, identity, address)


def make_request(operation, endpoint, scheduler, name, identity, address):
    if operation not in ("create", "delete"):
        raise Refusal("unsupported", "This printer administration operation is not supported.")
    normal_path(endpoint)
    parts = scheduler.split(":")
    if len(parts) != 5 or not UUID.fullmatch(parts[0]):
        raise Refusal("refused", "The selected printing service identity is invalid.")
    selected = Scheduler(parts[0], positive_number(parts[1], (1 << 31) - 1),
                         positive_number(parts[2]), positive_number(parts[3], minimum=0), positive_number(parts[4]))
    if selected.pid <= 1 or not NAME.fullmatch(name) or name in (".", ".."):
        raise Refusal("refused", "The printer administration request is invalid.")
    if operation == "create":
        if identity or not valid_address(address):
            raise Refusal("refused", "Use a valid printer name and an ipp:// or ipps:// address without a password.")
    elif (len(identity) > 10 or not DECIMAL.fullmatch(identity)
          or not 0 < int(identity) <= PRINTER_ID_LIMIT or address):
        raise Refusal("refused", "The selected printer identity is invalid.")
    return Request(operation, endpoint, selected, name, identity, address)


def protected(info, directory=False):
    if info.st_uid != 0 or info.st_mode & 0o022 or (directory and not stat.S_ISDIR(info.st_mode)):
        raise Refusal("refused", "The printing service path is not protected by the system administrator.")


def protected_parent(path, socket_path=False):
    # Open every component relative to the preceding directory descriptor.
    # No symlink, writable ancestor or process working directory is trusted.
    if socket_path:
        parts = normal_path(path)
    else:
        parts = path.split("/")[1:]
        if not path.startswith("/") or any(part in ("", ".", "..") for part in parts):
            raise Refusal("refused", "The printing service executable path is invalid.")
    descriptor = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        protected(os.fstat(descriptor), directory=True)
        for part in parts[:-1]:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                            dir_fd=descriptor)
            try:
                protected(os.fstat(child), directory=True)
            except BaseException:
                os.close(child)
                raise
            os.close(descriptor)
            descriptor = child
        return descriptor, parts[-1]
    except BaseException:
        os.close(descriptor)
        raise


def socket_identity(path):
    parent, leaf = protected_parent(path, socket_path=True)
    try:
        info = os.stat(leaf, dir_fd=parent, follow_symlinks=False)
        # A CUPS socket may deliberately be writable by ordinary accounts.
        # Its containing directories and owner still protect its identity.
        if info.st_uid != 0 or not stat.S_ISSOCK(info.st_mode):
            raise Refusal("refused", "The selected printing endpoint is not a system-owned local socket.")
        return info.st_dev, info.st_ino
    finally:
        os.close(parent)


def process_start(pid):
    with open(f"/proc/{pid}/stat", "rb") as source:
        value = source.read(8193)
    if len(value) > 8192 or b") " not in value:
        raise Refusal("gone", "The selected printing service is no longer available.")
    fields = value.rsplit(b") ", 1)[1].split()
    if len(fields) <= 19:
        raise Refusal("gone", "The selected printing service is no longer available.")
    return positive_number(fields[19].decode("ascii"))


def validate_executable(pid):
    process_executable = f"/proc/{pid}/exe"
    path = os.readlink(process_executable)
    if path.rsplit("/", 1)[-1] != "cupsd":
        raise Refusal("refused", "The selected printing endpoint does not belong to a supported printing service.")
    parent, leaf = protected_parent(path)
    try:
        descriptor = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            info = os.fstat(descriptor)
            protected(info)
            if not stat.S_ISREG(info.st_mode) or not info.st_mode & 0o111:
                raise Refusal("refused", "The printing service executable is not protected.")
            live = os.stat(process_executable)
            if (info.st_dev, info.st_ino) != (live.st_dev, live.st_ino):
                raise Refusal("gone", "The selected printing service changed before the request could be sent.")
        finally:
            os.close(descriptor)
    finally:
        os.close(parent)


def authorize_caller():
    # pkexec supplies PKEXEC_UID after the fixed executable's action has been
    # authorized. It is not accepted as authority without root credentials.
    if os.getuid() != 0 or os.geteuid() != 0:
        raise Refusal("unauthorized", "Administrator authorization is required to change this printer.")
    value = os.environ.get("PKEXEC_UID", "")
    if not DECIMAL.fullmatch(value) or not 0 < int(value) < (1 << 32) - 1:
        raise Refusal("unauthorized", "This request does not identify an authorized account.")
    try:
        caller = pwd.getpwuid(int(value))
    except KeyError:
        raise Refusal("unauthorized", "The authorized account is no longer available.") from None
    if caller.pw_uid != int(value):
        raise Refusal("unauthorized", "The authorized account is no longer available.")
    if __file__ != INSTALLED_PATH or sys.argv[0] != INSTALLED_PATH:
        raise Refusal("unauthorized", "Printer administration must use the installed system helper.")
    parent, leaf = protected_parent(INSTALLED_PATH)
    try:
        descriptor = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            info = os.fstat(descriptor)
            protected(info)
            if not stat.S_ISREG(info.st_mode) or not info.st_mode & 0o111:
                raise Refusal("unauthorized", "The installed printer administration helper is not protected.")
        finally:
            os.close(descriptor)
    finally:
        os.close(parent)


def scheduler_unchanged(request):
    """The selected scheduler process still runs the protected cupsd and owns the endpoint."""
    expected = request.scheduler
    try:
        with open("/proc/sys/kernel/random/boot_id", "r", encoding="ascii") as source:
            boot = source.read(64).strip()
        if boot != expected.boot or process_start(expected.pid) != expected.started:
            raise Refusal("gone", "The selected printing service changed while authorization was pending.")
        validate_executable(expected.pid)
        if (process_start(expected.pid) != expected.started
                or socket_identity(request.endpoint) != (expected.device, expected.inode)):
            raise Refusal("gone", "The selected printing service changed before the request could be sent.")
    except OSError:
        raise Refusal("gone", "The selected printing service is no longer available.") from None


def connect_verified(request):
    deadline = time.monotonic() + REQUEST_SECONDS
    expected = request.scheduler
    if socket_identity(request.endpoint) != (expected.device, expected.inode):
        raise Refusal("gone", "The selected printing service changed while authorization was pending.")
    stream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("printer administration request timed out")
        stream.settimeout(remaining)
        stream.connect(request.endpoint)
        # The kernel attaches every writer's own process to the data it sends
        # here once this is set, before anything is sent. The listener's
        # credentials name whoever called listen(), which is pid 1 when
        # systemd activates the socket, so they never identify the scheduler.
        stream.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
        pid, uid, _ = CREDENTIALS.unpack(stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, CREDENTIALS.size))
        if uid != 0 or pid not in (expected.pid, 1) or stream.getpeername() != request.endpoint:
            raise Refusal("gone", "The selected printing service changed while authorization was pending.")
        scheduler_unchanged(request)
        # Every response byte must come from the selected scheduler process.
        return Transport(stream, deadline=deadline, sender=(expected.pid, 0),
                         verify=lambda: scheduler_unchanged(request))
    except BaseException:
        stream.close()
        raise


def attribute(tag, name, value):
    encoded_name = name.encode("ascii")
    if isinstance(value, str):
        value = value.encode("utf-8")
    if len(encoded_name) > 255 or len(value) > 4096:
        raise ValueError("IPP attribute exceeds its limit")
    return bytes([tag]) + struct.pack(">H", len(encoded_name)) + encoded_name + struct.pack(">H", len(value)) + value


def encode(operation, serial, operation_attributes, printer_attributes=()):
    body = struct.pack(">BBHI", 2, 0, operation, serial) + b"\x01"
    body += attribute(0x47, "attributes-charset", "utf-8")
    body += attribute(0x48, "attributes-natural-language", "en")
    body += attribute(0x42, "requesting-user-name", "root")
    body += b"".join(operation_attributes)
    if printer_attributes:
        body += b"\x04" + b"".join(printer_attributes)
    return body + b"\x03"


def decode(body, serial):
    if (len(body) < 9 or len(body) > LIMIT or body[0] not in (1, 2)
            or struct.unpack_from(">I", body, 4)[0] != serial):
        raise ValueError("invalid IPP response header")
    groups = []
    cursor = 8
    last = None
    count = 0
    while cursor < len(body):
        tag = body[cursor]
        cursor += 1
        if tag == 3:
            if cursor != len(body):
                raise ValueError("unexpected IPP response data")
            return Response(struct.unpack_from(">H", body, 2)[0], groups)
        if tag < 0x10:
            if tag not in (1, 2, 4, 5) or len(groups) >= 1024:
                raise ValueError("invalid IPP response group")
            groups.append((tag, {}))
            last = None
            continue
        count += 1
        if count > 8192 or not groups:
            raise ValueError("too many IPP attributes")
        fields = []
        for _ in range(2):
            if cursor + 2 > len(body):
                raise ValueError("short IPP response field")
            length = struct.unpack_from(">H", body, cursor)[0]
            cursor += 2
            if cursor + length > len(body) or length > 4096:
                raise ValueError("invalid IPP response field")
            fields.append(body[cursor:cursor + length])
            cursor += length
        raw_name, value = fields
        group = groups[-1][1]
        if raw_name:
            last = raw_name.decode("ascii")
            if len(raw_name) > 255 or last in group:
                raise ValueError("duplicate IPP attribute")
            group[last] = (tag, [])
        if last is None or group[last][0] != tag or len(group[last][1]) >= 1024:
            raise ValueError("invalid IPP attribute continuation")
        group[last][1].append(value)
    raise ValueError("unterminated IPP response")


def single(response, group_tag, name, tag):
    values = [group[name] for kind, group in response.groups if kind == group_tag and name in group]
    if len(values) != 1 or values[0][0] != tag or len(values[0][1]) != 1:
        return None
    return values[0][1][0]


def printer_id(response):
    """The scheduler's printer-id for the one queue a response describes."""
    value = single(response, 4, "printer-id", 0x21)
    if value is None or len(value) != 4:
        return None
    number = struct.unpack(">i", value)[0]
    return number if number > 0 else None


def check_response(response, creating=False):
    status = response.status
    if 0 <= status <= 0xff:
        return
    def refuse(kind, fallback):
        detail = single(response, 1, "status-message", 0x41)
        if detail is not None:
            try:
                message = detail.decode("utf-8").strip()
            except UnicodeDecodeError:
                message = ""
            if message:
                fallback += " " + message
        raise Refusal(kind, fallback)

    # CUPS answers client-error-not-possible when a class already has the name.
    if status == 0x404 and creating:
        refuse("collision", "A printer with this name already exists. Choose another name.")
    if status in (0x401, 0x402, 0x403):
        refuse("unauthorized", "The printing service did not authorize this change.")
    if status in (0x406, 0x407):
        refuse("gone", "The selected printer is no longer available.")
    if status in (0x40a, 0x40b, 0x410, 0x501):
        refuse("unsupported", "The selected printing service does not support this administration request.")
    refuse("refused", "The printing service refused this change.")


def received_sender(ancillary, flags):
    """The (pid, uid) the kernel attached to one read, refusing anything else.

    Descriptors pushed alongside are closed before refusing."""
    credentials = []
    unexpected = False
    for level, kind, value in ancillary:
        if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
            for descriptor in struct.unpack(f"{len(value) // 4}i", value[:len(value) - len(value) % 4]):
                os.close(descriptor)
            unexpected = True
        elif level == socket.SOL_SOCKET and kind == socket.SCM_CREDENTIALS and len(value) == CREDENTIALS.size:
            credentials.append(CREDENTIALS.unpack(value))
        else:
            unexpected = True
    if unexpected or flags & socket.MSG_CTRUNC or len(credentials) != 1:
        raise ValueError("printing service response lacks one sender credential")
    pid, uid, _ = credentials[0]
    return pid, uid


class Transport:
    """One retained stream; request injection does not bypass production validation.

    `sender` is the (pid, uid) that must have written every response byte;
    `verify` rechecks the selected scheduler before each mutation."""

    def __init__(self, stream, clock=time.monotonic, deadline=None, *, sender, verify=lambda: None):
        if sender[0] <= 1:
            raise Refusal("refused", "The selected printing service identity is invalid.")
        self.stream = stream
        self.clock = clock
        self.deadline = clock() + REQUEST_SECONDS if deadline is None else deadline
        self.serial = 0
        self.reusable = True
        self.sender = tuple(sender)
        self.verify = verify
        self.confirmed = False

    def close(self):
        self.stream.close()

    def remaining(self, deadline):
        remaining = deadline - self.clock()
        if remaining <= 0:
            raise TimeoutError("printer administration request timed out")
        self.stream.settimeout(remaining)

    def exact(self, count, deadline):
        result = bytearray()
        while len(result) < count:
            self.remaining(deadline)
            data, ancillary, flags, _ = self.stream.recvmsg(min(count - len(result), 16384), ANCILLARY,
                                                            socket.MSG_CMSG_CLOEXEC)
            if not data:
                raise ValueError("short printing service response")
            # The kernel never joins different writers' bytes in one read.
            if received_sender(ancillary, flags) != self.sender:
                raise ValueError("printing service response came from another process")
            result.extend(data)
        return bytes(result)

    def line(self, maximum, deadline):
        result = bytearray()
        while not result.endswith(b"\r\n"):
            if len(result) >= maximum:
                raise ValueError("printing service response line exceeds limit")
            result.extend(self.exact(1, deadline))
        return bytes(result[:-2])

    def read_http(self, deadline):
        total = 0
        lines = []
        while True:
            line = self.line(16384 - total, deadline)
            total += len(line) + 2
            if not line:
                break
            lines.append(line)
        if not lines:
            raise ValueError("missing HTTP response")
        status = lines[0].split(b" ", 2)
        if len(status) < 2 or status[0] not in (b"HTTP/1.0", b"HTTP/1.1"):
            raise ValueError("invalid HTTP response")
        if status[1] in (b"401", b"403"):
            raise Refusal("unauthorized", "The printing service did not authorize this change.")
        if status[1] == b"404":
            raise Refusal("gone", "The selected printer is no longer available.")
        if status[1] in (b"413", b"415"):
            raise Refusal("unsupported", "The printing service does not support this administration request.")
        if status[1] == b"400":
            raise Refusal("refused", "The printing service refused this request.")
        if status[1] != b"200":
            raise ValueError("unexpected HTTP response")
        headers = {}
        for line in lines[1:]:
            name, separator, value = line.partition(b":")
            name = name.lower()
            if not separator or name in headers or not re.fullmatch(rb"[a-z0-9-]+", name):
                raise ValueError("invalid or duplicate HTTP response header")
            headers[name] = value.strip().lower()
        if headers.get(b"content-type", b"").split(b";", 1)[0] != b"application/ipp":
            raise ValueError("unexpected printing service response type")
        connection = {part.strip() for part in headers.get(b"connection", b"").split(b",")}
        self.reusable = b"close" not in connection and (status[0] == b"HTTP/1.1" or b"keep-alive" in connection)
        length = headers.get(b"content-length")
        transfer = headers.get(b"transfer-encoding")
        if length is not None and transfer is None:
            if not re.fullmatch(rb"[0-9]{1,10}", length) or int(length) > LIMIT:
                raise ValueError("printing service response exceeds limit")
            return self.exact(int(length), deadline)
        if length is not None or transfer != b"chunked":
            raise ValueError("unbounded printing service response")
        body = bytearray()
        while True:
            size = self.line(32, deadline)
            if not re.fullmatch(rb"[0-9a-fA-F]{1,8}", size):
                raise ValueError("invalid HTTP response chunk")
            count = int(size, 16)
            if count > LIMIT - len(body):
                raise ValueError("printing service response exceeds limit")
            if count == 0:
                if self.line(2, deadline):
                    raise ValueError("unexpected HTTP response trailer")
                return bytes(body)
            body.extend(self.exact(count, deadline))
            if self.exact(2, deadline) != b"\r\n":
                raise ValueError("invalid HTTP response chunk boundary")

    def request(self, operation, path, operation_attributes, printer_attributes=(), mutation=False):
        if not self.reusable:
            raise Refusal("refused", "The selected printing service closed the authorized connection.")
        if mutation:
            # Nothing mutates before a complete response from the selected
            # scheduler, and the scheduler is rechecked just before writing.
            if not self.confirmed:
                raise Refusal("refused", "The selected printing service was not confirmed before the change.")
            self.verify()
        self.serial += 1
        body = encode(operation, self.serial, operation_attributes, printer_attributes)
        header = (f"POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: PeerCred root\r\n"
                  f"Content-Type: application/ipp\r\nContent-Length: {len(body)}\r\n"
                  "Connection: keep-alive\r\n\r\n").encode("ascii")
        deadline = self.deadline
        try:
            self.remaining(deadline)
            # Any failed or partial mutating write is uncertain, and is never
            # retried even if the service might not have received the body.
            self.stream.sendall(header + body)
            response = decode(self.read_http(deadline), self.serial)
            self.confirmed = True
            return response
        except Refusal:
            raise
        except (OSError, ValueError, UnicodeError, struct.error):
            self.reusable = False
            raise Refusal("uncertain" if mutation else "refused",
                          "The printing service did not confirm the change. Refresh the printers before trying again."
                          if mutation else "The selected printing service could not be read.") from None


def execute(request, transport):
    """Run against an already verified transport; fixtures may inject request()."""
    printer_uri = attribute(0x45, "printer-uri", f"ipp://localhost/printers/{request.name}")
    wanted = attribute(0x44, "requested-attributes", "printer-id")
    identity = request.identity
    created = False
    try:
        # Read the queue on the connection the change will use, so the change
        # follows a complete reply from the verified scheduler.
        current = transport.request(0xb, "/", [printer_uri, wanted])
        if request.operation == "create":
            # CUPS's Add-Modify changes a queue that already has the name, so
            # creation goes ahead only when no printer or class has it now.
            # Only a privileged program could take the name in the moment
            # before the change arrives, and it could change that queue anyway.
            if current.status != 0x406:
                check_response(current)
                raise Refusal("collision", "A printer with this name already exists. Choose another name.")
            # Enabled and accepting jobs in the same request, as `lpadmin -E`
            # asks; a new CUPS queue is permanent unless asked otherwise.
            response = transport.request(0x4003, "/admin/", [printer_uri], [
                attribute(0x45, "device-uri", request.address),
                attribute(0x42, "ppd-name", "everywhere"),
                attribute(0x23, "printer-state", struct.pack(">i", 3)),
                attribute(0x22, "printer-is-accepting-jobs", b"\x01")], mutation=True)
            check_response(response, creating=True)
            created = True
            response = transport.request(0xb, "/", [printer_uri, wanted])
            check_response(response)
            number = printer_id(response)
            if number is None:
                return Receipt("created-incomplete", "-",
                               "The printer was created, but its identity was not confirmed. Refresh the printers before continuing.")
            return Receipt("ok", str(number), "")
        check_response(current)
        if str(printer_id(current)) != identity:
            raise Refusal("gone", "The selected printer changed while authorization was pending. Refresh the printers.")
        check_response(transport.request(0x4004, "/admin/", [printer_uri], mutation=True))
        return Receipt("ok", identity, "")
    except Refusal as error:
        if created:
            return Receipt("created-incomplete", "-",
                           "The printer was created, but setup did not finish. " + error.detail)
        return Receipt(error.status, identity or "-", error.detail)


def format_receipt(receipt):
    detail = "".join(char if char >= " " and char != "\x7f" else " " for char in receipt.detail)
    detail = detail.encode("utf-8")[:DETAIL_LIMIT].decode("utf-8", errors="ignore")
    return f"{PREFIX}\t{receipt.status}\t{receipt.identity}\n{detail}"


def main(arguments):
    transport = None
    try:
        authorize_caller()
        request = parse_request(arguments)
        transport = connect_verified(request)
        receipt = execute(request, transport)
    except Refusal as error:
        receipt = Receipt(error.status, "-", error.detail)
    except (OSError, ValueError, UnicodeError, struct.error):
        receipt = Receipt("refused", "-", "The selected printing service could not be verified.")
    finally:
        if transport is not None:
            transport.close()
    sys.stdout.write(format_receipt(receipt))
    # A complete protocol receipt is successful transport, including refusal.
    # pkexec/exec failures occur outside this helper and retain their exit code.
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

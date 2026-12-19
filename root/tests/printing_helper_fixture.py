"""Controlled Python fixtures invoked by the independent root component tests.

Connections, credentials, endpoints and clocks are deterministic doubles,
except one private socket in a temporary directory whose inherited listener and
forked writers show the kernel's actual sender credentials. These tests neither
authorize nor contact a service.
"""

from contextlib import ExitStack
import io
import os
from pathlib import Path
import signal
import socket
import stat
import struct
import tempfile
from types import SimpleNamespace
from unittest.mock import patch


BOOT = "01234567-89ab-cdef-0123-456789abcdef"
IDENTITY = "17"
REPLACEMENT = "18"
SCHEDULER = f"{BOOT}:42:123:0:456"
SENDER = (42, 0)
ENDPOINT = "/run/cups/cups.sock"


class FakeTransport:
    def __init__(self, helper, responses):
        self.helper = helper
        self.responses = list(responses)
        self.calls = []

    def request(self, operation, path, operation_attributes, printer_attributes=(), mutation=False):
        self.calls.append((operation, path, operation_attributes, printer_attributes, mutation))
        assert self.responses, "an unexpected request would replay a mutation"
        response = self.responses.pop(0)
        if isinstance(response, Exception):
            raise response
        return response


def credentials(pid=42, uid=0):
    return [(socket.SOL_SOCKET, socket.SCM_CREDENTIALS, struct.pack("3i", pid, uid, uid))]


class ScriptedStream:
    """Replies in small reads; `ancillary(offset)` gives each read's control data and flags."""

    def __init__(self, response=b"", fail_write=None, ancillary=lambda offset: (credentials(), 0)):
        self.response = bytearray(response)
        self.writes = []
        self.timeouts = []
        self.fail_write = fail_write
        self.closed = False
        self.ancillary = ancillary
        self.offset = 0

    def settimeout(self, value):
        self.timeouts.append(value)

    def sendall(self, value):
        self.writes.append(value)
        if len(self.writes) == self.fail_write:
            raise BrokenPipeError("fixture partial write")

    def recvmsg(self, maximum, ancillary_size, flags=0):
        # Split bodies as well as headers without involving thread schedules.
        assert ancillary_size >= socket.CMSG_SPACE(12) and flags & socket.MSG_CMSG_CLOEXEC
        count = min(maximum, len(self.response), 7)
        result = bytes(self.response[:count])
        del self.response[:count]
        if not result:
            return b"", [], 0, None
        ancillary, message_flags = self.ancillary(self.offset)
        self.offset += count
        return result, ancillary, message_flags, None

    def close(self):
        self.closed = True


def response(helper, status=0, printer_id=None, detail=None):
    operation = {}
    if detail is not None:
        operation["status-message"] = (0x41, [detail.encode("utf-8")])
    groups = [(1, operation)]
    if printer_id is not None:
        groups.append((4, {"printer-id": (0x21, [struct.pack(">i", int(printer_id))])}))
    return helper.Response(status, groups)


def absent(helper):
    """CUPS's answer for a name no printer or class has."""
    return response(helper, 0x406, detail="The printer or class does not exist.")


def request(helper, operation="create", identity=""):
    return helper.make_request(operation, ENDPOINT, SCHEDULER, "Office", identity,
                               "ipp://printer.local/ipp/print" if operation == "create" else "")


def sent(helper, call):
    operation, _, op_attrs, printer_attrs, _ = call
    return helper.decode(helper.encode(operation, 1, op_attrs, printer_attrs), 1)


def wire(helper, value, serial):
    body = struct.pack(">BBHI", 2, 0, value.status, serial)
    for kind, group in value.groups:
        body += bytes([kind])
        for name, (tag, values) in group.items():
            for index, item in enumerate(values):
                body += helper.attribute(tag, name if index == 0 else "", item)
    return body + b"\x03"


def http(body, connection="keep-alive"):
    return (f"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\n"
            f"Content-Length: {len(body)}\r\nConnection: {connection}\r\n\r\n").encode("ascii") + body


def expect_refusal(helper, status, action):
    try:
        action()
    except helper.Refusal as error:
        assert error.status == status, (error.status, status)
    else:
        raise AssertionError("the fixture expected a refusal")


def check_create(helper):
    transport = FakeTransport(helper, [absent(helper), response(helper), response(helper, printer_id=IDENTITY)])
    result = helper.execute(request(helper), transport)
    assert result == helper.Receipt("ok", IDENTITY, "")
    assert [call[0] for call in transport.calls] == [0xb, 0x4003, 0xb]
    assert [call[1] for call in transport.calls] == ["/", "/admin/", "/"]
    # Only the creation itself is a mutation, after a complete reply.
    assert [call[4] for call in transport.calls] == [False, True, False]
    for call in (transport.calls[0], transport.calls[2]):
        query = sent(helper, call)
        assert helper.single(query, 1, "printer-uri", 0x45) == b"ipp://localhost/printers/Office"
        assert helper.single(query, 1, "requested-attributes", 0x44) == b"printer-id"
    create = sent(helper, transport.calls[1])
    assert helper.single(create, 1, "printer-uri", 0x45) == b"ipp://localhost/printers/Office"
    assert helper.single(create, 4, "ppd-name", 0x42) == b"everywhere"
    assert helper.single(create, 4, "device-uri", 0x45) == b"ipp://printer.local/ipp/print"
    # Enabled and accepting jobs in the one request, as `lpadmin -E` asks.
    assert helper.single(create, 4, "printer-state", 0x23) == struct.pack(">i", 3)
    assert helper.single(create, 4, "printer-is-accepting-jobs", 0x22) == b"\x01"
    # A permanent queue, and nothing an ordinary scheduler would not know.
    assert all("printer-is-temporary" not in group for _, group in create.groups)
    assert not any(name.startswith("seeddesk-") for _, group in create.groups for name in group)


def check_collision_and_replacement(helper):
    # Any queue that has the name now is left alone; nothing is sent to change it.
    transport = FakeTransport(helper, [response(helper, printer_id=REPLACEMENT)])
    result = helper.execute(request(helper), transport)
    assert result.status == "collision" and result.identity == "-"
    assert len(transport.calls) == 1 and not transport.calls[0][4]
    # CUPS refuses a printer named like an existing class as not possible.
    transport = FakeTransport(helper, [absent(helper), response(
        helper, 0x404, detail='A class named "Office" already exists.')])
    result = helper.execute(request(helper), transport)
    assert result.status == "collision" and "already exists." in result.detail
    assert [call[0] for call in transport.calls] == [0xb, 0x4003]
    # A read the scheduler refuses ends the request before any change.
    transport = FakeTransport(helper, [response(helper, 0x403, detail="Forbidden.")])
    result = helper.execute(request(helper), transport)
    assert result.status == "unauthorized" and len(transport.calls) == 1
    # Deletion reaches only the queue the person chose.
    transport = FakeTransport(helper, [response(helper, printer_id=IDENTITY), response(helper)])
    assert helper.execute(request(helper, "delete", IDENTITY), transport) == helper.Receipt("ok", IDENTITY, "")
    assert [call[0] for call in transport.calls] == [0xb, 0x4004]
    assert [call[4] for call in transport.calls] == [False, True]
    deletion = sent(helper, transport.calls[1])
    assert helper.single(deletion, 1, "printer-uri", 0x45) == b"ipp://localhost/printers/Office"
    for current in (response(helper, printer_id=REPLACEMENT), response(helper)):
        transport = FakeTransport(helper, [current])
        result = helper.execute(request(helper, "delete", IDENTITY), transport)
        assert result.status == "gone" and "Refresh the printers." in result.detail
        assert len(transport.calls) == 1 and not transport.calls[0][4]
    transport = FakeTransport(helper, [absent(helper)])
    assert helper.execute(request(helper, "delete", IDENTITY), transport).status == "gone"
    transport = FakeTransport(helper, [response(helper, printer_id=IDENTITY), response(
        helper, 0x406, detail="The printer or class does not exist.")])
    assert helper.execute(request(helper, "delete", IDENTITY), transport).status == "gone"


def check_partial_creation(helper):
    # Once the scheduler confirmed the creation, every later failure says so.
    for followup in (absent(helper), response(helper),
                     helper.Refusal("refused", "The selected printing service could not be read.")):
        transport = FakeTransport(helper, [absent(helper), response(helper), followup])
        result = helper.execute(request(helper), transport)
        assert result.status == "created-incomplete" and result.identity == "-"
        assert len(transport.calls) == 3
    # A lost reply to the creation itself is uncertain, and never replayed.
    transport = FakeTransport(helper, [absent(helper), helper.Refusal("uncertain", "The reply was lost.")])
    assert helper.execute(request(helper), transport).status == "uncertain"
    assert len(transport.calls) == 2


def check_creation_errors(helper):
    # client-error-not-possible is 0x0404 in CUPS; 0x0405 is a timeout and
    # never means a collision.
    for status, expected in ((0x405, "refused"), (0x500, "refused"), (0x403, "unauthorized"),
                             (0x501, "unsupported")):
        transport = FakeTransport(helper, [absent(helper), response(helper, status, detail="Scheduler said no.")])
        result = helper.execute(request(helper), transport)
        assert result.status == expected and result.identity == "-", (status, result)
        assert "Scheduler said no." in result.detail and len(transport.calls) == 2


def check_lost_replies_and_deadline(helper):
    negotiation = http(wire(helper, absent(helper), 1))
    for fail_write in (None, 2):
        stream = ScriptedStream(negotiation, fail_write=fail_write)
        transport = helper.Transport(stream, clock=lambda: 0, sender=SENDER)
        result = helper.execute(request(helper), transport)
        assert result.status == "uncertain" and len(stream.writes) == 2
    # A stepped clock expires the single operation budget after negotiation.
    now = [0]
    stream = ScriptedStream(negotiation)
    transport = helper.Transport(stream, clock=lambda: now[0], sender=SENDER)
    transport.request(0x4002, "/", [])
    now[0] = helper.REQUEST_SECONDS + 1
    expect_refusal(helper, "uncertain", lambda: transport.request(0x4003, "/admin/", [], mutation=True))
    assert len(stream.writes) == 1
    # A peer which requests closure must not be reconnected for the mutation.
    stream = ScriptedStream(http(wire(helper, absent(helper), 1), connection="close"))
    result = helper.execute(request(helper), helper.Transport(stream, clock=lambda: 0, sender=SENDER))
    assert result.status == "refused" and len(stream.writes) == 1


def read_request(connection):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = connection.recv(65536)
        if not chunk:
            raise EOFError("the request ended early")
        data += chunk
    header, body = data.split(b"\r\n\r\n", 1)
    length = int(next(line.split(b":", 1)[1] for line in header.split(b"\r\n")
                      if line.lower().startswith(b"content-length:")))
    while len(body) < length:
        chunk = connection.recv(65536)
        if not chunk:
            raise EOFError("the request ended early")
        body += chunk


def served(helper, writers):
    """One real exchange: this process listens as systemd would, a forked child
    inherits the listener, accepts and replies; with two writers a grandchild
    writes the first bytes of the reply."""
    with tempfile.TemporaryDirectory() as temporary:
        path = str(Path(temporary) / "scheduler.sock")
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        child = None
        requested = False
        try:
            listener.bind(path)
            listener.listen(1)
            child = os.fork()
            if child == 0:
                code = 1
                try:
                    connection, _ = listener.accept()
                    read_request(connection)
                    reply = http(wire(helper, response(helper), 1))
                    if writers == 2:
                        grandchild = os.fork()
                        if grandchild == 0:
                            try:
                                connection.sendall(reply[:10])
                            finally:
                                os._exit(0)
                        os.waitpid(grandchild, 0)
                        reply = reply[10:]
                    connection.sendall(reply)
                    code = 0
                except BaseException:
                    pass
                finally:
                    os._exit(code)
            client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                client.connect(path)
                client.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
                # The listener's credentials name this process, not the writer.
                listening = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
                assert listening == os.getpid() != child
                transport = helper.Transport(client, clock=lambda: 0, sender=(child, os.getuid()))
                # Once a request was sent, the child finishes on its own:
                # it replies, or reads the closed connection's end.
                requested = True
                return transport.request(0x4002, "/", [])
            finally:
                client.close()
        finally:
            listener.close()
            if child:
                if not requested:
                    os.kill(child, signal.SIGKILL)
                _, status = os.waitpid(child, 0)
                assert not requested or writers == 2 or os.waitstatus_to_exitcode(status) == 0


def check_sender_credentials(helper):
    negotiation = http(wire(helper, absent(helper), 1))
    # The kernel's sender credentials identify the forked writer behind an
    # inherited listener, and a second writer on the connection refuses.
    assert served(helper, 1).status == 0
    expect_refusal(helper, "refused", lambda: served(helper, 2))
    read, write = os.pipe()
    os.close(write)
    rights = [(socket.SOL_SOCKET, socket.SCM_RIGHTS, struct.pack("i", read))]
    for ancillary, flags in (([], 0), (credentials() * 2, 0),
                             ([(socket.SOL_SOCKET, socket.SCM_CREDENTIALS, b"short")], 0),
                             ([(socket.IPPROTO_IP, 1, b"x")] + credentials(), 0),
                             (credentials(), socket.MSG_CTRUNC), (credentials() + rights, 0),
                             (credentials(43), 0), (credentials(42, 1000), 0), (credentials(0), 0)):
        stream = ScriptedStream(negotiation, ancillary=lambda offset, ancillary=ancillary, flags=flags: (ancillary, flags))
        transport = helper.Transport(stream, clock=lambda: 0, sender=SENDER)
        expect_refusal(helper, "refused", lambda: transport.request(0x4002, "/", []))
    try:
        os.fstat(read)
    except OSError:
        pass
    else:
        raise AssertionError("a descriptor pushed with a response must be closed")
    # Another sender in the negotiation refuses before anything mutates.
    stream = ScriptedStream(negotiation, ancillary=lambda offset: (credentials(43), 0))
    result = helper.execute(request(helper), helper.Transport(stream, clock=lambda: 0, sender=SENDER))
    assert result.status == "refused" and len(stream.writes) == 1
    # A change of sender after a mutation was written is uncertain, never replayed.
    created = http(wire(helper, response(helper), 2))
    stream = ScriptedStream(negotiation + created, ancillary=lambda offset: (
        credentials(42 if offset < len(negotiation) else 43), 0))
    result = helper.execute(request(helper), helper.Transport(stream, clock=lambda: 0, sender=SENDER))
    assert result.status == "uncertain" and len(stream.writes) == 2
    # Nothing mutates before a confirmed response, or after a failed recheck.
    stream = ScriptedStream(created)
    transport = helper.Transport(stream, clock=lambda: 0, sender=SENDER)
    expect_refusal(helper, "refused", lambda: transport.request(0x4003, "/admin/", [], mutation=True))
    assert stream.writes == []

    def replaced():
        raise helper.Refusal("gone", "The selected printing service was replaced.")

    stream = ScriptedStream(negotiation + created)
    result = helper.execute(request(helper), helper.Transport(stream, clock=lambda: 0, sender=SENDER, verify=replaced))
    assert result.status == "gone" and len(stream.writes) == 1
    expect_refusal(helper, "refused", lambda: helper.Transport(ScriptedStream(), sender=(1, 0)))


def check_http_framing_and_receipt(helper):
    body = wire(helper, response(helper), 1)
    chunked = (b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\n\r\n"
               + f"{len(body):x}\r\n".encode("ascii") + body + b"\r\n0\r\n\r\n")
    stream = ScriptedStream(chunked)
    assert helper.Transport(stream, clock=lambda: 0, sender=SENDER).request(0x4002, "/", []).status == 0
    bad = b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: 999999\r\n\r\n"
    stream = ScriptedStream(http(body) + bad)
    transport = helper.Transport(stream, clock=lambda: 0, sender=SENDER)
    transport.request(0x4002, "/", [])
    expect_refusal(helper, "uncertain", lambda: transport.request(0x4003, "/admin/", [], mutation=True))
    assert len(stream.writes) == 2
    error = response(helper, 0x403, detail="Scheduler policy: access denied.\n" + "é" * 4096)
    try:
        helper.check_response(error)
    except helper.Refusal as refusal:
        text = helper.format_receipt(helper.Receipt(refusal.status, "-", refusal.detail))
        header, detail = text.split("\n", 1)
        assert header == helper.PREFIX + "\tunauthorized\t-"
        assert "Scheduler policy: access denied." in detail
        assert "\n" not in detail and len(detail.encode("utf-8")) <= helper.DETAIL_LIMIT
    else:
        raise AssertionError("a policy refusal must preserve its receipt")


def check_request_validation(helper):
    assert request(helper).scheduler.device == 0
    assert helper.parse_request(["2", "create", ENDPOINT, SCHEDULER, "Office", "",
                                 "ipp://printer.local/ipp/print"]).name == "Office"
    assert helper.parse_request(["2", "delete", ENDPOINT, SCHEDULER, "Office", IDENTITY, ""]).identity == IDENTITY
    # Another request format, including the earlier one, is never guessed at.
    for arguments in ([], ["2"], ["2", "create", ENDPOINT, SCHEDULER, "Office", ""],
                      ["1", "create", ENDPOINT, SCHEDULER, "Office", "", "ipp://printer.local/ipp/print"],
                      ["2", "enable", ENDPOINT, SCHEDULER, "Office", IDENTITY, ""],
                      ["2", "accept", ENDPOINT, SCHEDULER, "Office", IDENTITY, ""]):
        expect_refusal(helper, "unsupported", lambda arguments=arguments: helper.parse_request(arguments))
    for identity in ("", "0", "017", "+17", "-1", "2147483648", "17 ", "12345678-9abc-def0-1234-56789abcdef0"):
        expect_refusal(helper, "refused", lambda identity=identity: helper.make_request(
            "delete", ENDPOINT, SCHEDULER, "Office", identity, ""))
    expect_refusal(helper, "refused", lambda: helper.make_request(
        "create", ENDPOINT, SCHEDULER, "Office", IDENTITY, "ipp://printer.local/ipp/print"))
    for endpoint in ("relative", "/run//cups.sock", "/run/../cups.sock", "/run/./cups.sock", "/run/cups/", "/run/\x00cups"):
        expect_refusal(helper, "refused", lambda endpoint=endpoint: helper.make_request(
            "delete", endpoint, SCHEDULER, "Office", IDENTITY, ""))
    for address in ("file:///etc/passwd", "ipp://user:pass@printer.local/ipp/print", "ipp://printer.local/../print",
                    "ipp://printer.local/", "ipp://printer.local:0/print", "ipp://printer.local/print\r\nInjected: yes"):
        assert not helper.valid_address(address), address
    for address in ("ipp://printer.local/ipp/print", "ipps://[2001:db8::1]:443/ipp/print"):
        assert helper.valid_address(address), address


def check_caller_and_protected_paths(helper):
    expect_refusal(helper, "refused", lambda: helper.protected(SimpleNamespace(st_uid=1000, st_mode=0o755)))
    expect_refusal(helper, "refused", lambda: helper.protected(SimpleNamespace(st_uid=0, st_mode=0o775)))
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper.os, "getuid", return_value=1000))
        stack.enter_context(patch.object(helper.os, "geteuid", return_value=1000))
        expect_refusal(helper, "unauthorized", helper.authorize_caller)
    for caller in ("", "0", "-1", "+1000", "4294967295"):
        with ExitStack() as stack:
            stack.enter_context(patch.object(helper.os, "getuid", return_value=0))
            stack.enter_context(patch.object(helper.os, "geteuid", return_value=0))
            stack.enter_context(patch.dict(helper.os.environ, {"PKEXEC_UID": caller}, clear=True))
            expect_refusal(helper, "unauthorized", helper.authorize_caller)
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper.os, "getuid", return_value=0))
        stack.enter_context(patch.object(helper.os, "geteuid", return_value=0))
        stack.enter_context(patch.dict(helper.os.environ, {"PKEXEC_UID": "1000"}, clear=True))
        stack.enter_context(patch.object(helper.pwd, "getpwuid", return_value=SimpleNamespace(pw_uid=1000)))
        stack.enter_context(patch.object(helper, "__file__", helper.INSTALLED_PATH))
        stack.enter_context(patch.object(helper.sys, "argv", [helper.INSTALLED_PATH]))
        stack.enter_context(patch.object(helper, "protected_parent", return_value=(10, "printing-admin-v1")))
        stack.enter_context(patch.object(helper.os, "open", return_value=11))
        stack.enter_context(patch.object(helper.os, "close"))
        stack.enter_context(patch.object(helper.os, "fstat", return_value=SimpleNamespace(st_uid=0, st_mode=stat.S_IFREG | 0o755)))
        helper.authorize_caller()
        with patch.object(helper.pwd, "getpwuid", side_effect=KeyError):
            expect_refusal(helper, "unauthorized", helper.authorize_caller)
        with patch.object(helper.pwd, "getpwuid", return_value=SimpleNamespace(pw_uid=1001)):
            expect_refusal(helper, "unauthorized", helper.authorize_caller)
        with patch.object(helper, "__file__", "/tmp/printing-admin-v1"):
            expect_refusal(helper, "unauthorized", helper.authorize_caller)


def check_endpoint_identity(helper):
    selected = request(helper)
    options = []
    stream = SimpleNamespace(settimeout=lambda _: None, connect=lambda _: None,
                             setsockopt=lambda *value: options.append(value),
                             getsockopt=lambda *_: struct.pack("3i", 42, 0, 0),
                             getpeername=lambda: ENDPOINT, close=lambda: None)
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper, "socket_identity", return_value=(0, 456)))
        stack.enter_context(patch.object(helper.socket, "socket", return_value=stream))
        stack.enter_context(patch.object(helper, "open", side_effect=lambda *_args, **_kwargs: io.StringIO(BOOT + "\n"), create=True))
        stack.enter_context(patch.object(helper, "process_start", return_value=123))
        stack.enter_context(patch.object(helper, "validate_executable"))
        stack.enter_context(patch.object(helper.time, "monotonic", return_value=0))
        transport = helper.connect_verified(selected)
        assert transport.stream is stream and transport.sender == SENDER
        assert options == [(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)]
        # A socket systemd listens on reports pid 1 as its peer; the sender
        # credentials of every response then identify the scheduler.
        with patch.object(stream, "getsockopt", return_value=struct.pack("3i", 1, 0, 0)):
            assert helper.connect_verified(selected).sender == SENDER
        for peer in ((43, 0, 0), (2, 0, 0), (42, 1000, 1000), (1, 1000, 1000)):
            with patch.object(stream, "getsockopt", return_value=struct.pack("3i", *peer)):
                expect_refusal(helper, "gone", lambda: helper.connect_verified(selected))
        # The same checks run again just before each mutation.
        with patch.object(helper, "process_start", return_value=124):
            expect_refusal(helper, "gone", transport.verify)
        with patch.object(helper, "validate_executable", side_effect=helper.Refusal("gone", "Replaced.")):
            expect_refusal(helper, "gone", transport.verify)
        with patch.object(helper, "process_start", return_value=124):
            expect_refusal(helper, "gone", lambda: helper.connect_verified(selected))
        with patch.object(helper, "socket_identity", side_effect=[(0, 456), (0, 457)]):
            expect_refusal(helper, "gone", lambda: helper.connect_verified(selected))
        with patch.object(stream, "getpeername", return_value="/run/other/cups.sock"):
            expect_refusal(helper, "gone", lambda: helper.connect_verified(selected))


def check_no_follow_objects(helper):
    directory = SimpleNamespace(st_uid=0, st_mode=stat.S_IFDIR | 0o755)
    with ExitStack() as stack:
        opened = stack.enter_context(patch.object(helper.os, "open", side_effect=[10, 11, 12]))
        stack.enter_context(patch.object(helper.os, "fstat", return_value=directory))
        closed = stack.enter_context(patch.object(helper.os, "close"))
        assert helper.protected_parent(ENDPOINT, socket_path=True) == (12, "cups.sock")
        assert [call.args[0] for call in opened.call_args_list] == ["/", "run", "cups"]
        for call, parent in zip(opened.call_args_list[1:], (10, 11)):
            assert call.args[1] & helper.os.O_NOFOLLOW
            assert call.args[1] & helper.os.O_DIRECTORY
            assert call.kwargs["dir_fd"] == parent
        assert [call.args[0] for call in closed.call_args_list] == [10, 11]
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper.os, "open", side_effect=[10, 11]))
        stack.enter_context(patch.object(helper.os, "fstat", side_effect=[directory, SimpleNamespace(
            st_uid=0, st_mode=stat.S_IFDIR | 0o775)]))
        closed = stack.enter_context(patch.object(helper.os, "close"))
        expect_refusal(helper, "refused", lambda: helper.protected_parent(ENDPOINT, socket_path=True))
        assert [call.args[0] for call in closed.call_args_list] == [11, 10]
    with ExitStack() as stack:
        opened = stack.enter_context(patch.object(helper.os, "open", side_effect=[10, OSError("fixture symlink refusal")]))
        stack.enter_context(patch.object(helper.os, "fstat", return_value=directory))
        closed = stack.enter_context(patch.object(helper.os, "close"))
        try:
            helper.protected_parent(ENDPOINT, socket_path=True)
        except OSError:
            pass
        else:
            raise AssertionError("a no-follow directory open must propagate refusal")
        assert opened.call_args.args[1] & helper.os.O_NOFOLLOW
        closed.assert_called_once_with(10)
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper, "protected_parent", return_value=(10, "cups.sock")))
        info = stack.enter_context(patch.object(helper.os, "stat", return_value=SimpleNamespace(
            st_uid=0, st_mode=stat.S_IFLNK | 0o777)))
        closed = stack.enter_context(patch.object(helper.os, "close"))
        expect_refusal(helper, "refused", lambda: helper.socket_identity(ENDPOINT))
        assert info.call_args.kwargs["follow_symlinks"] is False
        closed.assert_called_once_with(10)
    with ExitStack() as stack:
        stack.enter_context(patch.object(helper.os, "readlink", return_value="/usr/sbin/cupsd"))
        stack.enter_context(patch.object(helper, "protected_parent", return_value=(10, "cupsd")))
        opened = stack.enter_context(patch.object(helper.os, "open", return_value=11))
        stack.enter_context(patch.object(helper.os, "close"))
        stack.enter_context(patch.object(helper.os, "fstat", return_value=SimpleNamespace(
            st_uid=0, st_mode=stat.S_IFREG | 0o755, st_dev=1, st_ino=2)))
        stack.enter_context(patch.object(helper.os, "stat", return_value=SimpleNamespace(st_dev=1, st_ino=2)))
        helper.validate_executable(42)
        assert opened.call_args.args[1] & helper.os.O_NOFOLLOW
        with patch.object(helper.os, "stat", return_value=SimpleNamespace(st_dev=1, st_ino=3)):
            expect_refusal(helper, "gone", lambda: helper.validate_executable(42))
        with patch.object(helper.os, "readlink", return_value="/usr/bin/other-service"):
            expect_refusal(helper, "refused", lambda: helper.validate_executable(42))


def check_main_protocol_receipts(helper):
    output = io.StringIO()
    with patch.object(helper, "authorize_caller", side_effect=helper.Refusal("unauthorized", "Authorization was denied.")):
        with patch.object(helper.sys, "stdout", output):
            assert helper.main([]) == 0
    assert output.getvalue() == helper.PREFIX + "\tunauthorized\t-\nAuthorization was denied."


def run(helper):
    checks = (check_create, check_collision_and_replacement,
              check_partial_creation, check_creation_errors,
              check_lost_replies_and_deadline, check_sender_credentials,
              check_http_framing_and_receipt, check_request_validation,
              check_caller_and_protected_paths, check_endpoint_identity,
              check_no_follow_objects, check_main_protocol_receipts)
    for check in checks:
        check(helper)
    return len(checks)

"""Socket activation and bounded dispatch of fixed installed operations."""
from __future__ import annotations

import array
import errno
import importlib
import os
from pathlib import Path
import socket
import struct
import sys
import threading
import time

from .core import (FAILED, HEADER, NOT_YOURS, SERVICES, Deadline, Operation, Refused,
                   accept_client, account_uid, activated_listener, close_stream, decode,
                   dispatch_request, peer_credentials, peer_pidfd, prepare_request, receive,
                   take_handoff, try_refuse)

WORKERS = 16
# An unprivileged operation service exits after this long without a request;
# its socket starts it again for the next one.
IDLE_SECONDS = 60
# Reuse one fresh sample across bursts while giving a 1 Hz consumer a fresh
# sample on every tick without running a background polling loop when idle.
SAMPLE_FRESH_SECONDS = 0.9


class SamplerCache:
    """On-demand coalesced sample cache shared across worker threads.

    Idle services perform no background sampling. Concurrent requests share a
    single in-flight scan, and bursts within `fresh_seconds` reuse the cached
    document so repeated requests cannot multiply kernel scans.
    """

    def __init__(self, samplers, *, fresh_seconds: float = SAMPLE_FRESH_SECONDS,
                 clock=time.monotonic):
        self._samplers = dict(samplers)
        self._fresh_seconds = fresh_seconds
        self._clock = clock
        self._condition = threading.Condition()
        self._entries: dict[int, tuple[float, bytes]] = {}
        self._generations: dict[int, int] = {}
        self._in_flight: set[int] = set()

    def __getitem__(self, code: int) -> bytes:
        return self.read(code)

    def read(self, code: int, deadline: Deadline | None = None) -> bytes:
        operation = self._samplers[code]
        with self._condition:
            while True:
                now = self._clock()
                entry = self._entries.get(code)
                if entry is not None and now - entry[0] < self._fresh_seconds:
                    return entry[1]
                if code not in self._in_flight:
                    self._in_flight.add(code)
                    started = now
                    break
                wait_generation = self._generations.get(code, 0)
                if deadline is None:
                    self._condition.wait()
                else:
                    self._condition.wait(timeout=deadline.remaining())
                if self._generations.get(code, 0) != wait_generation and code in self._entries:
                    return self._entries[code][1]
        document: bytes | None = None
        try:
            document = operation.sample()
        except (OSError, ValueError, IndexError):
            document = operation.unavailable()
        finally:
            with self._condition:
                self._in_flight.discard(code)
                if document is not None:
                    self._entries[code] = (started, document)
                    self._generations[code] = self._generations.get(code, 0) + 1
                self._condition.notify_all()
        return document


def load_operations():
    result = {}
    directory = Path(__file__).resolve().parent / "operations"
    for path in sorted(directory.iterdir()):
        if (not path.is_dir() or not path.name.isidentifier() or path.name.startswith("_")
                or not (path / "__init__.py").is_file()):
            continue
        module = importlib.import_module(f"{__package__}.operations.{path.name}")
        operation = module.OPERATION
        if (not isinstance(operation, Operation) or type(operation.code) is not int
                or not 1 <= operation.code <= 255 or operation.code in result
                or not callable(operation.handle) or not operation.descriptors
                or (operation.prepare is not None and not callable(operation.prepare))
                or 'stream' in getattr(getattr(operation.handle, '__code__', None), 'co_names', ())
                or any(type(count) is not int or not 0 <= count <= 4 for count in operation.descriptors)
                or (operation.sample is None) != (operation.unavailable is None)
                or operation.service not in SERVICES
                or (operation.service != "control" and (operation.prepare is not None
                                                        or operation.peer_identity))
                or type(operation.seconds) not in (int, float) or not 0 < operation.seconds <= 15):
            raise ValueError("invalid or duplicate packaged operation")
        result[operation.code] = operation
    if not result:
        raise ValueError("no packaged operations")
    return result


def send(stream, contents, deadline):
    deadline.arm(stream)
    stream.sendall(contents)


def delegate(stream, operation, nice, start, fds, service, deadline):
    """Hand an authenticated connection to the operation's own service.

    That service answers the client directly on the same connection, which
    still reports the root listener as its peer to the client.
    """
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as handoff:
            deadline.arm(handoff)
            handoff.connect(SERVICES[service])
            if peer_credentials(handoff)[1] != 0:
                raise Refused(FAILED)
            header = HEADER.pack(b"SDV1", operation, nice, start)
            descriptors = array.array("i", [stream.fileno(), *fds])
            # Once any byte is sent the descriptors travelled with it, and the
            # receiving service owns the reply, refusing a short header itself.
            handoff.sendmsg([header], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, descriptors.tobytes())])
    except OSError as error:
        # An absent or stopped service is a failure, never a gone target.
        print(f"SeedDesk privileged service could not reach its {service} service: {error}", file=sys.stderr)
        raise Refused(FAILED) from error


def answer(stream, uid, credentials, cached, mutation, workers, deadline, operations,
           service="control", received=None):
    dispatch_request(stream, uid, credentials, cached, mutation, workers, deadline, operations,
                     send_reply=lambda st, result, payload, _out, dl: send(st, bytes([result]) + payload, dl),
                     service=service, received=received, on_delegate=delegate,
                     read_request=receive, read_peer_pidfd=peer_pidfd, prepare=prepare_request)


def accept_one(listener, uid, cached, mutation, workers, stop, operations):
    accept_client(listener, uid, workers, stop, answer,
                  lambda stream, credentials, deadline: (
                      stream, uid, credentials, cached, mutation, workers, deadline, operations),
                  accept_error="SeedDesk privileged service could not accept a request",
                  refuse_error="SeedDesk privileged service refused a request",
                  reraise_emfile=True, read_credentials=peer_credentials)


def accept_handoff(listener, uid, cached, mutation, workers, stop, operations, service):
    """Accept one connection the root control service handed over.

    Answer False when no handoff arrived within the idle period.
    """
    try:
        handoff, _ = listener.accept()
    except socket.timeout:
        return False
    except OSError as error:
        print(f"SeedDesk {service} service could not accept a handoff: {error}", file=sys.stderr)
        if error.errno == errno.EMFILE:
            raise
        stop.wait(0.05)
        return True
    deadline = Deadline()
    stream = None
    fds = []
    claimed = False
    try:
        if peer_credentials(handoff)[1] != 0:
            return True
        stream, data, fds = take_handoff(handoff, deadline)
        credentials = peer_credentials(stream)
        if credentials[1] not in (0, uid) or credentials[0] <= 1:
            stream.setblocking(False)
            stream.send(bytes([NOT_YOURS]))
            return True
        received = decode(data, fds, operations)
        if not workers.acquire(blocking=False):
            stream.setblocking(False)
            stream.send(bytes([FAILED]))
            return True
        claimed = True
        worker = threading.Thread(target=answer,
                                  args=(stream, uid, credentials, cached, mutation, workers, deadline, operations),
                                  kwargs=dict(service=service, received=received), daemon=True)
        worker.start()
    except (Refused, OSError, ValueError, RuntimeError, struct.error) as error:
        if isinstance(error, Refused) and stream is not None:
            try_refuse(stream, error.outcome)
        else:
            print(f"SeedDesk {service} service refused a handoff: {error}", file=sys.stderr)
        if claimed:
            workers.release()
    else:
        # The worker owns the connection, its descriptors and the slot.
        stream, fds = None, []
    finally:
        for fd in fds:
            os.close(fd)
        if stream is not None:
            close_stream(stream)
        handoff.close()
    return True


def quiescent(workers):
    """Claim every worker slot when none is in use; a busy service keeps running."""
    claimed = 0
    while claimed < WORKERS and workers.acquire(blocking=False):
        claimed += 1
    if claimed == WORKERS:
        return True
    for _ in range(claimed):
        workers.release()
    return False


def serve(arguments=None) -> None:
    arguments = sys.argv[1:] if arguments is None else arguments
    service = arguments[0] if arguments else "control"
    if len(arguments) > 1 or service not in SERVICES:
        raise ValueError("unknown privileged service")
    uid = account_uid()
    listener = activated_listener(SERVICES[service], missing_error="service requires its packaged systemd socket",
                                  endpoint_error="unexpected listening endpoint")
    operations = load_operations()
    if service != "control":
        # Only the control service routes; this one refuses others' operations.
        operations = {code: operation for code, operation in operations.items() if operation.service == service}
    samplers = {code: operation for code, operation in operations.items()
                if operation.sample is not None and operation.service == service}
    cached = SamplerCache(samplers)
    stop = threading.Event()
    workers = threading.BoundedSemaphore(WORKERS)
    mutation = threading.Lock()
    if service == "control":
        while not stop.is_set():
            accept_one(listener, uid, cached, mutation, workers, stop, operations)
        return
    listener.settimeout(IDLE_SECONDS)
    while True:
        if not accept_handoff(listener, uid, cached, mutation, workers, stop, operations, service) and quiescent(workers):
            stop.set()
            return

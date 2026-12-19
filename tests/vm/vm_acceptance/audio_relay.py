"""Allocation-local pactl relay (stdlib-only, staged into guest); protocol encoding stays in pactl
and no command or socket is exposed to ordinary scenario code. Each pactl child gets one checked
upstream connection.
"""
from __future__ import annotations

import array
from contextlib import contextmanager
from dataclasses import dataclass
from typing import Callable
import math
import os
from pathlib import Path
import select
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time


MAX_BUFFER = 65536
MAX_OUTPUT = 262144
ERROR_TAIL = 2000
INCOMPLETE = "pactl did not return a complete successful reply"
PACTL_EXECUTABLE = "/usr/bin/pactl"
# Linux asm-generic socket ABI; older Python headers may omit the name.
# A kernel that lacks this option refuses before any upstream command byte.
SO_PEERPIDFD = getattr(socket, "SO_PEERPIDFD", 77)


@dataclass(frozen=True)
class PulsePeer:
    pid: int
    start_ticks: int
    uid: int


@dataclass(frozen=True)
class PactlReply:
    peer: PulsePeer
    stdout: str
    stderr: str


class RelayUncertain(RuntimeError):
    """Actor retains command, peer, and admitted modules after refusal; forwarded records a possibly
    effective upstream send so a lost ack never permits replay.
    """

    def __init__(self, message, *, peer=None, forwarded=False):
        super().__init__(message)
        self.peer = peer
        self.forwarded = forwarded


def _birth(pid, *, unreaped_child=False):
    """Return a live process's start time. Zombies are accepted only for the caller's unreaped
    child, whose PID cannot be reused yet, so fast-exiting clients remain identifiable.
    """
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    if fields[0] in {"X", "x"} or (fields[0] == "Z" and not unreaped_child):
        raise ProcessLookupError("the connected process already exited")
    return int(fields[19])


def _credentials(stream):
    return struct.unpack("3i", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED,
                                                struct.calcsize("3i")))


def incomplete_reply(verb, status, forwarded, buffers, errors):
    """Return the single refusal reason for an exited pactl child, or None if complete and
    successful; buffers holds Pulse->pactl unread bytes then pactl->Pulse unsent bytes, and errors
    is pactl stderr.
    """

    if status != 0:
        errors.seek(0)
        said = errors.read(MAX_OUTPUT + 1).decode("utf-8", "replace").strip()
        ended = f"was killed by signal {-status}" if status < 0 else f"exited with status {status}"
        return (f"{INCOMPLETE}: pactl {verb} {ended}"
                + (f" and said: {said[-ERROR_TAIL:]}" if said else " and said nothing"))
    if not forwarded:
        return f"{INCOMPLETE}: pactl {verb} exited before it sent the Pulse server anything"
    if any(buffers):
        return (f"{INCOMPLETE}: pactl {verb} exited with {len(buffers[1])} of its bytes not yet "
                f"forwarded to the Pulse server and {len(buffers[0])} of the server's bytes not yet read")
    return None


def _peer_live(handle):
    poller = select.poll()
    poller.register(handle, select.POLLIN | select.POLLHUP | select.POLLERR)
    if poller.poll(0):
        raise RelayUncertain("the connected Pulse process ended before admission")


@contextmanager
def _upstream_peer(stream, expected):
    # The descriptor comes from this connection's retained struct pid. Opening
    # a pidfd by the numeric SO_PEERCRED PID would reintroduce PID reuse here.
    try:
        handle = stream.getsockopt(socket.SOL_SOCKET, SO_PEERPIDFD)
    except OSError as error:
        raise RelayUncertain("the Pulse stream cannot prove its connected process lifetime") from error
    try:
        _peer_live(handle)
        pid, uid, _ = _credentials(stream)
        if pid <= 0 or uid != os.getuid():
            raise RelayUncertain("the Pulse stream belongs to another user")
        peer = PulsePeer(pid, _birth(pid), uid)
        _peer_live(handle)
        if expected is not None and peer != expected:
            raise RelayUncertain("the Pulse stream belongs to a replacement server", peer=peer)
        yield peer, handle
    finally:
        os.close(handle)


def _receive(stream, limit, credentials):
    """Refuse ancillary transport before forwarding any byte from that read."""
    data, ancillary, flags, _ = stream.recvmsg(limit, socket.CMSG_SPACE(256 * 4))
    refused = bool(flags & (socket.MSG_CTRUNC | socket.MSG_TRUNC))
    for level, kind, value in ancillary:
        if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
            handles = array.array("i")
            handles.frombytes(value[:len(value) - len(value) % handles.itemsize])
            for handle in handles:
                os.close(handle)
            refused = True
        elif level == socket.SOL_SOCKET and kind == socket.SCM_CREDENTIALS:
            refused |= len(value) != struct.calcsize("3i") or struct.unpack("3i", value) != credentials
        else:
            refused = True
    if refused:
        raise RelayUncertain("the Pulse stream requires unsupported ancillary transport")
    return data


@dataclass(frozen=True)
class AudioClock:
    """Clock abstraction for actor/relay: in a guest, budgets bound real waits; in host tests,
    budgets run on the test clock while real process/socket waits end by event only so slow machines
    never cause false timeouts.
    """

    monotonic: Callable[[], float]
    sleep: Callable[[float], None]
    real: bool = True

    def real_wait(self, seconds: float) -> float | None:
        return seconds if self.real else None


#: The guest's clock, read through this module's `time` as before.
REAL_CLOCK = AudioClock(lambda: time.monotonic(), lambda seconds: time.sleep(seconds))


class PactlRelay:
    """One real client process per command; no reconnect or command replay."""

    def __init__(self, directory, socket_path, *, clock: AudioClock = REAL_CLOCK):
        self.directory = Path(directory)
        self.socket_path = socket_path
        self.clock = clock
        if not self.directory.is_dir() or not Path(socket_path).is_absolute():
            raise ValueError("the audio relay requires its staged allocation and exact Unix socket")
        self.configuration = self.directory / "pulse-client.conf"
        with self.configuration.open("x") as stream:
            stream.write("autospawn = no\nenable-shm = no\n")
        self.configuration.chmod(0o600)
        self.pending_child = None

    def retire_child(self, *, seconds):
        """Retain a child whose exit was not observed inside the original command."""
        if type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0:
            raise ValueError("audio child retirement requires its remaining cleanup budget")
        child = self.pending_child
        if child is not None:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=self.clock.real_wait(seconds))
            self.pending_child = None

    def run(self, arguments, *, expected: PulsePeer | None, seconds: float) -> PactlReply:
        if (type(arguments) is not tuple or not arguments
                or any(type(value) is not str or "\x00" in value for value in arguments)
                or sum(len(value.encode()) for value in arguments) > 4096
                or type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0):
            raise ValueError("pactl requires bounded arguments and a finite command budget")
        if expected is None and arguments != ("info",):
            raise ValueError("only a read-only info reply can admit the first Pulse server")
        if expected is not None and type(expected) is not PulsePeer:
            raise TypeError("audio mutation requires the retained connected server birth")
        if self.pending_child is not None:
            raise RelayUncertain("a prior pactl child still owns its unfinished retirement")
        clock = self.clock
        end = clock.monotonic() + seconds
        # Child cancellation/reaping consumes reserved time from this command,
        # rather than borrowing another command's deadline after a failure.
        active_end = end - min(1.0, seconds / 4)
        def active_time():
            remaining = active_end - clock.monotonic()
            if remaining <= 0:
                raise RelayUncertain("pactl did not complete within its owned command budget")
            return remaining
        # Short: the socket below it must fit a Unix socket path's 107 bytes
        # also where the allocation lies deep below a server's job scratch.
        with tempfile.TemporaryDirectory(prefix="c", dir=self.directory) as directory:
            root = Path(directory)
            path = root / "native"
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener, \
                    (root / "stdout").open("w+b") as stdout, (root / "stderr").open("w+b") as stderr:  # atomic-write: exempt captures a child's output, read after it exits
                listener.bind(str(path))
                listener.listen(1)
                environment = dict(os.environ, PULSE_SERVER="unix:" + str(path),
                                   PULSE_CLIENTCONFIG=str(self.configuration), LC_ALL="C", LANG="C")
                parent = os.getpid()
                thread = threading.get_native_id()
                child = subprocess.Popen((sys.executable, "-c", PACTL_CHILD,
                    str(parent), str(_birth(parent)), str(thread), str(_birth(thread)),
                    PACTL_EXECUTABLE, *arguments), env=environment,
                    stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr)
                self.pending_child = child
                peer = None
                forwarded = False
                try:
                    child_birth = _birth(child.pid, unreaped_child=True)
                    # The child connecting, or ending first, which refuses at once. Its pid
                    # names it alone: a direct child keeps its pid until this relay reaps
                    # it, so the number cannot be reused between Popen and this open.
                    ended = os.pidfd_open(child.pid)  # pidfd pin: exempt the relay's own unreaped child
                    try:
                        ready = select.select([listener, ended], [], [], clock.real_wait(active_time()))[0]
                    finally:
                        os.close(ended)
                    if listener not in ready:
                        raise RelayUncertain("pactl ended before it connected" if ready else
                                             "pactl did not complete within its owned command budget")
                    listener.settimeout(clock.real_wait(active_time()))
                    with listener.accept()[0] as downstream:
                        child_credentials = _credentials(downstream)
                        if (child_credentials != (child.pid, os.getuid(), os.getgid())
                                or _birth(child.pid, unreaped_child=True) != child_birth):
                            raise RelayUncertain("the relay connection is not its owned pactl child")
                        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as upstream:
                            upstream.settimeout(clock.real_wait(active_time()))
                            upstream.connect(self.socket_path)
                            # No downstream read or forward precedes inspection
                            # of the actual stream carrying this command.
                            with _upstream_peer(upstream, expected) as (peer, peer_handle):
                                peer_credentials = _credentials(upstream)
                                downstream.setblocking(False)
                                upstream.setblocking(False)
                                streams = (downstream, upstream)
                                buffers = [bytearray(), bytearray()]
                                ended = [False, False]
                                closed_write = [False, False]
                                first = True
                                while True:
                                    if clock.monotonic() >= active_end:
                                        raise RelayUncertain("pactl did not complete within its owned command budget")
                                    if any(os.fstat(stream.fileno()).st_size > MAX_OUTPUT for stream in (stdout, stderr)):
                                        raise RelayUncertain("pactl exceeded its bounded reply")
                                    status = child.poll()
                                    if status is not None:
                                        refusal = incomplete_reply(arguments[0], status, forwarded, buffers, stderr)
                                        if refusal is not None:
                                            raise RelayUncertain(refusal)
                                        _peer_live(peer_handle)
                                        stdout.seek(0)
                                        stderr.seek(0)
                                        output = stdout.read(MAX_OUTPUT + 1)
                                        errors = stderr.read(MAX_OUTPUT + 1)
                                        # The child may have appended and exited after the
                                        # preceding fstat. Bound the final bytes themselves.
                                        if len(output) > MAX_OUTPUT or len(errors) > MAX_OUTPUT:
                                            raise RelayUncertain("pactl exceeded its bounded final reply")
                                        active_time()
                                        _peer_live(peer_handle)
                                        return PactlReply(peer, output.decode("utf-8"), errors.decode("utf-8"))
                                    readers = [stream for index, stream in enumerate(streams)
                                               if not ended[index] and len(buffers[1 - index]) < MAX_BUFFER]
                                    writers = [stream for index, stream in enumerate(streams) if buffers[index]]
                                    ready, writable, _ = select.select(readers, writers, [],
                                        min(.05, max(0.0, active_end - clock.monotonic())))
                                    for index, stream in enumerate(streams):
                                        if stream in ready:
                                            credentials = child_credentials if index == 0 else peer_credentials
                                            data = _receive(stream, MAX_BUFFER - len(buffers[1 - index]), credentials)
                                            if data:
                                                buffers[1 - index].extend(data)
                                            else:
                                                ended[index] = True
                                        if stream in writable and buffers[index]:
                                            if index == 1:
                                                forwarded = True
                                            if index == 1 and first:
                                                count = stream.sendmsg([buffers[index]], [(socket.SOL_SOCKET,
                                                    socket.SCM_CREDENTIALS,
                                                    struct.pack("3i", os.getpid(), os.getuid(), os.getgid()))])
                                            else:
                                                count = stream.send(buffers[index])
                                            if count <= 0:
                                                raise RelayUncertain("the connected Pulse stream stopped accepting bytes")
                                            if index == 1:
                                                first = False
                                            del buffers[index][:count]
                                        if ended[1 - index] and not buffers[index] and not closed_write[index]:
                                            stream.shutdown(socket.SHUT_WR)
                                            closed_write[index] = True
                except Exception as error:
                    if isinstance(error, RelayUncertain):
                        error.peer = peer or error.peer
                        error.forwarded |= forwarded
                        raise
                    raise RelayUncertain(str(error), peer=peer, forwarded=forwarded) from error
                finally:
                    failure = sys.exc_info()[1]
                    try:
                        if child.poll() is None:
                            child.kill()
                            remaining = end - clock.monotonic()
                            if remaining <= 0:
                                raise TimeoutError("pactl retirement exhausted its reserved command budget")
                            child.wait(timeout=clock.real_wait(remaining))
                        self.pending_child = None
                    except BaseException as cleanup:
                        if failure is None:
                            raise
                        failure.add_note("the owned pactl child also needs retirement: " + str(cleanup))


# Direct client launched by the actor's active command thread (ordinary actor uses one main thread):
# Linux ties PDEATHSIG to the creating thread, not the whole process, so launcher-thread exit also
# refuses this client without claiming descendants.
PACTL_CHILD = r'''
import ctypes, errno, os, signal, stat, sys
parent, birth, thread, thread_birth = map(int, sys.argv[1:5])
def current(path):
    with open(path) as stream:
        fields = stream.read().rsplit(")", 1)[1].split()
    if fields[0] in {"Z", "X", "x"}:
        raise ProcessLookupError("the audio launcher already ended")
    return int(fields[19])
def check_parent():
    if (os.getppid() != parent or current(f"/proc/{parent}/stat") != birth
            or current(f"/proc/{parent}/task/{thread}/stat") != thread_birth):
        raise ProcessLookupError("the audio client lost its exact launching actor and thread")
check_parent()
# Privileged exec clears PDEATHSIG. The finite pactl client must be an
# ordinary executable, and no unsupported xattr inspection is treated as proof.
metadata = os.stat(sys.argv[5])
if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & (stat.S_ISUID | stat.S_ISGID):
    raise RuntimeError("the audio client cannot preserve its parent-death signal across privileged exec")
try:
    capabilities = os.getxattr(sys.argv[5], "security.capability")
except OSError as error:
    if error.errno != errno.ENODATA:
        raise
else:
    raise RuntimeError("the audio client has executable capabilities")
libc = ctypes.CDLL(None, use_errno=True)
libc.prctl.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
libc.prctl.restype = ctypes.c_int
if libc.prctl(1, signal.SIGKILL, 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), "the audio client cannot retain parent-death retirement")
# Cover parent exit before prctl as well as while the wrapper was starting.
check_parent()
os.execv(sys.argv[5], sys.argv[5:])
'''

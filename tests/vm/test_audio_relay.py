"""Real Unix/child contracts for the byte relay; Pulse parsing is guest-qualified."""
from contextlib import contextmanager
import array
import errno
import json
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

from vm_acceptance import audio_relay
import atomic_file


CLIENT = r'''
import os, socket
from pathlib import Path
assert Path(os.environ["PULSE_CLIENTCONFIG"]).read_text() == "autospawn = no\nenable-shm = no\n"
with Path(os.environ["PULSE_CLIENTCONFIG"]).with_name("pactl-starts").open("a") as started:
    started.write(str(os.getpid()) + "\n")
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.settimeout(10)
    stream.connect(os.environ["PULSE_SERVER"].removeprefix("unix:"))
    stream.sendall(b"payload" * 30000)
    answer = bytearray()
    while len(answer) < 2:
        part = stream.recv(2 - len(answer))
        if not part:
            raise RuntimeError("the controlled upstream ended its reply early")
        answer.extend(part)
    if answer != b"ok":
        raise RuntimeError("the controlled upstream did not complete")
print("complete")
'''


PAYLOAD = b"payload" * 30000


def _write_python_script(path: Path, source: str) -> Path:
    atomic_file.write_text(path, "#!" + sys.executable + "\n" + source)
    path.chmod(0o700)
    return path


@contextmanager
def relay_world(*, ancillary=False, eof=False, client_source=CLIENT):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        client = _write_python_script(root / "pactl", client_source)
        staged = root / "relay"
        staged.mkdir()
        upstream = root / "upstream"
        relay = audio_relay.PactlRelay(staged, str(upstream))
        data = bytearray()
        failures = []
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(upstream))
            listener.listen(1)
            listener.settimeout(10)
            def server():
                try:
                    with listener.accept()[0] as stream:
                        stream.settimeout(10)
                        while len(data) < len(PAYLOAD):
                            value = stream.recv(2048)
                            if not value:
                                return
                            data.extend(value)
                            if eof:
                                return
                        if ancillary:
                            with (root / "descriptor").open("w+b") as descriptor:  # atomic-write: exempt a descriptor handed over SCM_RIGHTS, never opened by name
                                stream.sendmsg([b"ok"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                    array.array("i", [descriptor.fileno()]))])
                        else:
                            stream.sendall(b"ok")
                except BaseException as error:
                    failures.append(error)
            thread = threading.Thread(target=server)
            thread.start()
            try:
                with mock.patch.object(audio_relay, "PACTL_EXECUTABLE", str(client)):
                    yield relay, data, failures
            finally:
                try:
                    relay.retire_child(seconds=5)
                finally:
                    # The relay can reject its peer before the server accepts
                    # the queued connection. Let that thread observe EOF and
                    # finish before the surrounding context closes its socket.
                    thread.join(timeout=12)
                    if thread.is_alive():
                        raise AssertionError("the real Unix fixture left its server thread running")


@contextmanager
def connected_server():
    """The real child creates the listener, so its birth owns SO_PEERPIDFD."""
    with tempfile.TemporaryDirectory() as directory:
        path = str(Path(directory) / "native")
        source = r'''import socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
    listener.bind(sys.argv[1])
    listener.listen(1)
    sys.stdout.buffer.write(b"R")
    sys.stdout.buffer.flush()
    with listener.accept()[0]:
        sys.stdout.buffer.write(b"C")
        sys.stdout.buffer.flush()
        sys.stdin.buffer.read(1)
'''
        child = subprocess.Popen((sys.executable, "-c", source, path),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        def announced(expected):
            if not select.select([child.stdout], [], [], 10)[0] or os.read(child.stdout.fileno(), 1) != expected:
                raise AssertionError("the owned Unix server did not reach its declared boundary")
        try:
            announced(b"R")
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
                stream.connect(path)
                announced(b"C")
                yield stream, child
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=5)
            for pipe in (child.stdin, child.stdout, child.stderr):
                pipe.close()


class FragmentedSocket:
    """Keep actual Unix sockets but force the endpoint to accept partial writes."""

    def __init__(self, stream, counts):
        self.stream = stream
        self.counts = counts

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def __enter__(self):
        self.stream.__enter__()
        return self

    def __exit__(self, *args):
        return self.stream.__exit__(*args)

    def accept(self):
        stream, address = self.stream.accept()
        return FragmentedSocket(stream, self.counts), address

    def send(self, data):
        count = self.stream.send(data[:23])
        self.counts.append((len(data), count))
        return count

    def sendmsg(self, buffers, ancillary):
        data = b"".join(buffers)
        count = self.stream.sendmsg([data[:23]], ancillary)
        self.counts.append((len(data), count))
        return count


class FragmentedTransport:
    def __init__(self, counts):
        self.counts = counts

    def __getattr__(self, name):
        return getattr(socket, name)

    def socket(self, *args, **kwargs):
        return FragmentedSocket(socket.socket(*args, **kwargs), self.counts)


REFUSING_CLIENT = r'''
import os, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.settimeout(10)
    stream.connect(os.environ["PULSE_SERVER"].removeprefix("unix:"))
    stream.sendall(b"request")
sys.stderr.write("Failure: No such entity\n")
sys.exit(1)
'''


class AudioRelayContracts(unittest.TestCase):
    @contextmanager
    def _relay_world(self, **kwargs):
        with relay_world(**kwargs) as (relay, data, failures):
            yield relay, data
            self.assertIsNone(relay.pending_child)
        self.assertEqual(failures, [])

    @contextmanager
    def _assert_fds_unchanged(self):
        before = set(os.listdir("/proc/self/fd"))
        yield
        self.assertEqual(set(os.listdir("/proc/self/fd")), before)

    def _assert_started_once(self, relay):
        self.assertEqual(len(relay.configuration.with_name("pactl-starts").read_text().splitlines()), 1)

    def test_each_refused_exit_names_the_one_condition_that_held(self):
        import io

        def refusal(status, forwarded, buffers, said=b""):
            return audio_relay.incomplete_reply("unload-module", status, forwarded, buffers, io.BytesIO(said))

        self.assertIsNone(refusal(0, True, [bytearray(), bytearray()]))
        for reason, expected in (
            (refusal(1, True, [bytearray(), bytearray()], b"Failure: No such entity\n"),
             "pactl unload-module exited with status 1 and said: Failure: No such entity"),
            (refusal(-9, False, [bytearray(), bytearray()]),
             "pactl unload-module was killed by signal 9 and said nothing"),
            (refusal(0, False, [bytearray(), bytearray()]),
             "pactl unload-module exited before it sent the Pulse server anything"),
            (refusal(0, True, [bytearray(b"ab"), bytearray(b"xyz")]),
             "pactl unload-module exited with 3 of its bytes not yet forwarded to the Pulse server "
             "and 2 of the server's bytes not yet read"),
        ):
            with self.subTest(expected=expected):
                self.assertEqual(reason, f"{audio_relay.INCOMPLETE}: {expected}")
        long = refusal(1, True, [bytearray(), bytearray()], b"x" * 10000 + b"the end")
        self.assertTrue(long.endswith("the end"))
        self.assertLess(len(long), audio_relay.ERROR_TAIL + 200, "the error output is carried bounded")

    def test_a_refusing_pactl_is_reported_with_its_status_and_what_it_said(self):
        with self._relay_world(client_source=REFUSING_CLIENT) as (relay, _data):
            with self.assertRaisesRegex(audio_relay.RelayUncertain,
                                        "pactl info exited with status 1 and said: Failure: No such entity"):
                relay.run(("info",), expected=None, seconds=10)

    def test_a_client_that_exits_right_after_sending_is_still_the_owned_child(self):
        # Met by the flake hunt: the refusing client had already
        # exited when the relay checked who connected, and its zombie was
        # taken for a process that was gone. Hold the check until it is one.
        real = audio_relay._credentials
        calls = []

        def once_the_client_exited(stream):
            credentials = real(stream)
            calls.append(credentials)
            if len(calls) == 1:
                # Its pidfd reads ready once it has exited; nobody reaps it while this check holds.
                exited = os.pidfd_open(credentials[0])
                try:
                    select.select([exited], [], [])
                finally:
                    os.close(exited)
                stat = Path(f"/proc/{credentials[0]}/stat")
                self.assertEqual(stat.read_text().rsplit(")", 1)[1].split()[0], "Z", "the refusing client was reaped early")
            return credentials

        with mock.patch.object(audio_relay, "_credentials", once_the_client_exited), \
                self._relay_world(client_source=REFUSING_CLIENT) as (relay, _data):
            with self.assertRaisesRegex(audio_relay.RelayUncertain,
                                        "pactl info exited with status 1 and said: Failure: No such entity"):
                relay.run(("info",), expected=None, seconds=120)

    def test_descriptor_transport_is_refused_and_every_received_descriptor_is_closed(self):
        expected = (os.getpid(), os.getuid(), os.getgid())
        for count in (1, 253):
            with self.subTest(count=count), tempfile.TemporaryFile() as descriptor:
                sender, receiver = socket.socketpair()
                with sender, receiver:
                    receiver.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
                    with self._assert_fds_unchanged():
                        sender.sendmsg([b"never forwarded"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                            array.array("i", [descriptor.fileno()] * count))])
                        with self.assertRaises(audio_relay.RelayUncertain):
                            audio_relay._receive(receiver, 100, expected)

    def test_only_actual_matching_process_credentials_are_accepted(self):
        expected = (os.getpid(), os.getuid(), os.getgid())
        for matches in (False, True):
            with self.subTest(matches=matches):
                sender, receiver = socket.socketpair()
                with sender, receiver:
                    receiver.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
                    sender.sendall(b"one")
                    if matches:
                        self.assertEqual(audio_relay._receive(receiver, 10, expected), b"one")
                    else:
                        with self.assertRaises(audio_relay.RelayUncertain):
                            audio_relay._receive(receiver, 10, (expected[0] + 1, *expected[1:]))

    def test_wrong_connected_birth_receives_no_command_byte_and_client_is_reaped(self):
        with self._relay_world() as (relay, data):
            wrong = audio_relay.PulsePeer(os.getpid(), audio_relay._birth(os.getpid()) + 1, os.getuid())
            with self.assertRaises(audio_relay.RelayUncertain) as raised:
                relay.run(("unload-module", "1"), expected=wrong, seconds=10)
            self.assertFalse(raised.exception.forwarded)
            self.assertEqual(raised.exception.peer.pid, os.getpid())
        self.assertEqual(bytes(data), b"")

    def test_fixture_keeps_listener_open_until_a_delayed_accept_is_joined(self):
        accepting = threading.Event()
        joining = threading.Event()
        real_accept = socket.socket.accept
        real_join = threading.Thread.join
        server_threads = []

        def delayed_accept(listener):
            if str(listener.getsockname()).endswith("/upstream"):
                server_threads.append(threading.current_thread())
                accepting.set()
                if not joining.wait(timeout=10):
                    raise AssertionError("the fixture never joined its waiting server")
            return real_accept(listener)

        def join(thread, *args, **kwargs):
            if thread in server_threads:
                joining.set()
            return real_join(thread, *args, **kwargs)

        with mock.patch.object(socket.socket, "accept", delayed_accept), \
                mock.patch.object(threading.Thread, "join", join):
            with self._relay_world() as (relay, data):
                self.assertTrue(accepting.wait(timeout=10))
                wrong = audio_relay.PulsePeer(os.getpid(), audio_relay._birth(os.getpid()) + 1, os.getuid())
                with self.assertRaises(audio_relay.RelayUncertain) as raised:
                    relay.run(("unload-module", "1"), expected=wrong, seconds=10)
                self.assertFalse(raised.exception.forwarded)
        self.assertTrue(joining.is_set())
        self.assertEqual(len(server_threads), 1)
        self.assertFalse(server_threads[0].is_alive())
        self.assertEqual(bytes(data), b"")

    def test_real_multi_buffer_stream_and_actual_client_exit_complete_one_call(self):
        with self._relay_world() as (relay, data):
            result = relay.run(("info",), expected=None, seconds=10)
            self.assertEqual(result.stdout, "complete\n")
            self.assertEqual(result.peer, audio_relay.PulsePeer(
                os.getpid(), audio_relay._birth(os.getpid()), os.getuid()))
        self.assertEqual(bytes(data), PAYLOAD)

    def test_upstream_descriptor_refusal_preserves_forwarded_uncertainty_and_reaps_client(self):
        with self._assert_fds_unchanged():
            with self._relay_world(ancillary=True) as (relay, data):
                with self.assertRaisesRegex(audio_relay.RelayUncertain, "ancillary") as raised:
                    relay.run(("info",), expected=None, seconds=10)
                self.assertTrue(raised.exception.forwarded)
        self.assertEqual(bytes(data), PAYLOAD)

    def test_upstream_eof_retains_partial_command_uncertainty_without_reconnecting(self):
        with self._relay_world(eof=True) as (relay, data):
            with self.assertRaises(audio_relay.RelayUncertain) as raised:
                relay.run(("info",), expected=None, seconds=10)
            self.assertTrue(raised.exception.forwarded)
            self._assert_started_once(relay)
        self.assertGreater(len(data), 0)
        self.assertLess(len(data), len(PAYLOAD))

    def test_actual_partial_sends_preserve_every_byte_without_restarting_the_command(self):
        counts = []
        with self._relay_world() as (relay, data):
            with mock.patch.object(audio_relay, "socket", FragmentedTransport(counts)):
                result = relay.run(("info",), expected=None, seconds=10)
            self.assertEqual(result.stdout, "complete\n")
            self._assert_started_once(relay)
        self.assertTrue(any(offered > accepted > 0 for offered, accepted in counts))
        self.assertEqual(bytes(data), PAYLOAD)

    def test_cancellation_after_actual_upstream_reply_keeps_cancellation_and_reaps_the_child(self):
        receive = audio_relay._receive
        cancelled = []
        def interrupt_reply(stream, limit, credentials):
            value = receive(stream, limit, credentials)
            if value and credentials[0] == os.getpid():
                cancelled.append(True)
                raise KeyboardInterrupt("controlled cancellation after upstream admission")
            return value
        with self._relay_world() as (relay, data):
            with mock.patch.object(audio_relay, "_receive", interrupt_reply):
                with self.assertRaisesRegex(KeyboardInterrupt, "controlled cancellation"):
                    relay.run(("info",), expected=None, seconds=10)
            self.assertEqual(cancelled, [True])
            self._assert_started_once(relay)
        self.assertEqual(bytes(data), PAYLOAD)

    def test_final_bytes_are_bounded_after_the_real_child_appends_between_size_check_and_exit(self):
        for destination in ("stdout", "stderr"):
            with self.subTest(destination=destination):
                late = CLIENT.replace('print("complete")', r'''import select, sys
ready = Path(os.environ["PULSE_CLIENTCONFIG"]).with_name("final-ready")
staged = ready.with_name("final-ready.partial")
staged.write_bytes(b"ready")
staged.replace(ready)
if not select.select([int(os.environ["FINAL_RELEASE"])], [], [], 10)[0]:
    raise RuntimeError("final output was never released")
assert os.read(int(os.environ["FINAL_RELEASE"]), 1) == b"R"
getattr(sys, os.environ["FINAL_DESTINATION"]).buffer.write(b"x" * 262145)
getattr(sys, os.environ["FINAL_DESTINATION"]).buffer.flush()
''')
                original_popen = subprocess.Popen
                read_end, write_end = os.pipe()
                cutovers = []
                def spawn(*args, **kwargs):
                    environment = dict(kwargs["env"], FINAL_RELEASE=str(read_end), FINAL_DESTINATION=destination)
                    child = original_popen(*args, **dict(kwargs, env=environment, pass_fds=(read_end,)))
                    real_poll = child.poll
                    released = False
                    def poll():
                        nonlocal released
                        ready = Path(environment["PULSE_CLIENTCONFIG"]).with_name("final-ready")
                        if not released and ready.exists():
                            # run() has just inspected both real output files.
                            # The held child cannot write until this poll boundary.
                            released = True
                            cutovers.append(tuple(os.fstat(kwargs[name].fileno()).st_size
                                                  for name in ("stdout", "stderr")))
                            os.write(write_end, b"R")
                            child.wait(timeout=5)
                        return real_poll()
                    child.poll = poll
                    return child
                try:
                    with self._relay_world(client_source=late) as (relay, data):
                        with mock.patch.object(audio_relay.subprocess, "Popen", spawn):
                            with self.assertRaisesRegex(audio_relay.RelayUncertain, "bounded final reply") as raised:
                                relay.run(("info",), expected=None, seconds=10)
                        self.assertTrue(raised.exception.forwarded)
                        self.assertEqual(cutovers, [(0, 0)])
                        self._assert_started_once(relay)
                    self.assertEqual(bytes(data), PAYLOAD)
                finally:
                    os.close(read_end)
                    os.close(write_end)

    def test_connection_pidfd_rejects_exit_before_or_during_numeric_birth_read(self):
        original_birth = audio_relay._birth
        for during in (False, True):
            with self.subTest(during=during), connected_server() as (stream, child), self._assert_fds_unchanged():
                reads = []
                def birth(pid):
                    reads.append(pid)
                    self.assertTrue(during, "a dead connection must refuse before reading a numeric occupant")
                    value = original_birth(pid)
                    child.kill()
                    child.wait(timeout=5)
                    return value
                if not during:
                    child.kill()
                    child.wait(timeout=5)
                with mock.patch.object(audio_relay, "_birth", birth):
                    with self.assertRaises(audio_relay.RelayUncertain):
                        with audio_relay._upstream_peer(stream, None):
                            self.fail("an ended peer was admitted")
                self.assertEqual(reads, [child.pid] if during else [])

    def test_connection_pidfd_remains_live_bound_until_reply_admission(self):
        with connected_server() as (stream, child), self._assert_fds_unchanged():
            with audio_relay._upstream_peer(stream, None) as (peer, handle):
                self.assertEqual(peer.pid, child.pid)
                self.assertEqual(peer.start_ticks, audio_relay._birth(child.pid))
                audio_relay._peer_live(handle)
                child.kill()
                child.wait(timeout=5)
                with self.assertRaises(audio_relay.RelayUncertain):
                    audio_relay._peer_live(handle)

    def test_unsupported_connection_pidfd_refuses_without_forwarding_or_numeric_fallback(self):
        class UnsupportedSocket(FragmentedSocket):
            def getsockopt(self, level, option, *args):
                if level == socket.SOL_SOCKET and option == audio_relay.SO_PEERPIDFD:
                    raise OSError(errno.ENOPROTOOPT, "controlled unsupported peer descriptor")
                return self.stream.getsockopt(level, option, *args)
        class UnsupportedTransport(FragmentedTransport):
            def socket(self, *args, **kwargs):
                return UnsupportedSocket(socket.socket(*args, **kwargs), self.counts)
        real_open = os.pidfd_open

        def own_child_only(pid, *arguments):
            # The relay's own direct child is opened by its pid: unreaped, it keeps
            # that pid, so the number names nothing else. Any other pid would be
            # the numeric fallback for the peer this test forbids.
            child = relay.pending_child
            if child is not None and pid == child.pid:
                return real_open(pid, *arguments)
            raise AssertionError("numeric fallback")

        with self._relay_world() as (relay, data):
            with mock.patch.object(audio_relay, "socket", UnsupportedTransport([])), \
                    mock.patch.object(audio_relay.os, "pidfd_open", side_effect=own_child_only):
                with self.assertRaisesRegex(audio_relay.RelayUncertain, "cannot prove") as raised:
                    relay.run(("info",), expected=None, seconds=10)
            self.assertFalse(raised.exception.forwarded)
        self.assertEqual(bytes(data), b"")

    def test_abrupt_actor_death_ends_and_reaps_its_one_direct_pactl_child(self):
        # A separate fixture supervisor owns the subreaper setting. It can reap
        # the actor's direct child after abrupt actor death without changing
        # this unittest process or relying on an unrelated init's timing.
        supervisor = r'''
import ctypes, json, os, select, signal, socket, subprocess, sys
from pathlib import Path
root = Path(sys.argv[1])
libc = ctypes.CDLL(None, use_errno=True)
libc.prctl.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
libc.prctl.restype = ctypes.c_int
if libc.prctl(36, 1, 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), "fixture subreaper admission failed")
parent_body = "from vm_acceptance import audio_relay; import sys; " + \
    "audio_relay.PACTL_EXECUTABLE=sys.argv[1]; " + \
    "audio_relay.PactlRelay(sys.argv[2],sys.argv[3]).run(('info',),expected=None,seconds=10)"
actor = None
child = None
handle = None
reaped = False
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
    listener.bind(str(root / "native"))
    listener.listen(1)
    listener.settimeout(10)
    try:
        with (root / "actor-out").open("wb") as output, (root / "actor-error").open("wb") as errors:  # atomic-write: exempt the actor's captured stdout and stderr, written while it runs
            actor = subprocess.Popen((sys.executable, "-c", parent_body, str(root / "pactl"),
                str(root / "relay"), str(root / "native")), stdout=output, stderr=errors)
            with listener.accept()[0] as stream:
                stream.settimeout(10)
                actual = stream.recv(8192)
                if not actual:
                    raise AssertionError("the real pactl child never sent its command")
                rows = (root / "relay" / "pactl-starts").read_text().splitlines()
                if len(rows) != 1:
                    raise AssertionError("the actor replayed or did not start its client")
                child = int(rows[0])
                handle = os.pidfd_open(child)
                poll = select.poll()
                poll.register(handle, select.POLLIN)
                fields = Path(f"/proc/{child}/stat").read_text().rsplit(")", 1)[1].split()
                if int(fields[1]) != actor.pid or fields[0] in {"Z", "X", "x"} or poll.poll(0):
                    raise AssertionError("the streamed client was not the actor's live direct child")
                actor.kill()
                actor.wait(timeout=5)
                if not poll.poll(5000):
                    raise AssertionError("the direct client survived abrupt actor death")
                waited, status = os.waitpid(child, 0)
                reaped = True
                if waited != child or not os.WIFSIGNALED(status) or os.WTERMSIG(status) != signal.SIGKILL:
                    raise AssertionError("the client did not end through its parent-death signal")
                print(json.dumps({"commands": len(rows), "received": len(actual), "reaped": True}))
    finally:
        def retire(pid, descriptor, message):
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGKILL)
            except ProcessLookupError:
                pass
            poll = select.poll()
            poll.register(descriptor, select.POLLIN)
            if not poll.poll(5000):
                raise AssertionError(message)
            os.waitpid(pid, 0)

        if actor is not None:
            if actor.poll() is None:
                actor.kill()
            actor.wait(timeout=5)
        if handle is not None:
            try:
                if not reaped:
                    retire(child, handle, "the fixture could not retire its actual client")
            finally:
                os.close(handle)
        # This dedicated supervisor has no borrowed children. Recover even an
        # early assertion that precedes the client's record or pidfd admission.
        for text in Path(f"/proc/self/task/{os.getpid()}/children").read_text().split():
            remaining = int(text)
            descriptor = os.pidfd_open(remaining)
            try:
                fields = Path(f"/proc/{remaining}/stat").read_text().rsplit(")", 1)[1].split()
                if int(fields[1]) != os.getpid():
                    raise AssertionError("the fixture child changed its supervisor")
                retire(remaining, descriptor, "the supervisor could not retire its adopted fixture child")
            finally:
                os.close(descriptor)
'''
        held_client = r'''
import os, signal, socket
from pathlib import Path
with Path(os.environ["PULSE_CLIENTCONFIG"]).with_name("pactl-starts").open("a") as started:
    started.write(str(os.getpid()) + "\n")
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.connect(os.environ["PULSE_SERVER"].removeprefix("unix:"))
    stream.sendall(b"one-owned-client")
    # After this witness the client performs no socket operation. Closing the
    # actor's descriptors cannot make it exit independently of PDEATHSIG.
    signal.pause()
'''
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "relay").mkdir()
            _write_python_script(root / "pactl", held_client)
            environment = dict(os.environ, PYTHONPATH=str(Path(audio_relay.__file__).resolve().parent.parent))
            process = subprocess.Popen((sys.executable, "-c", supervisor, directory), env=environment,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
            try:
                output, errors = process.communicate(timeout=25)
                self.assertEqual(process.returncode, 0, errors)
                record = json.loads(output)
                self.assertEqual(record["commands"], 1)
                self.assertGreater(record["received"], 0)
                self.assertIs(record["reaped"], True)
            finally:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                process.communicate(timeout=5)

    def test_child_refuses_a_different_launcher_birth_before_executing_the_client(self):
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "executed"
            client = _write_python_script(
                Path(directory) / "client",
                f"from pathlib import Path\nPath({str(marker)!r}).touch()\n",
            )
            result = subprocess.run((sys.executable, "-c", audio_relay.PACTL_CHILD,
                str(os.getpid()), str(audio_relay._birth(os.getpid()) + 1),
                str(threading.get_native_id()), str(audio_relay._birth(threading.get_native_id())), str(client)),
                capture_output=True, text=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("exact launching actor", result.stderr)
            self.assertFalse(marker.exists())

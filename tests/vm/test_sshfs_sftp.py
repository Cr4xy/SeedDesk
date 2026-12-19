"""Real child/packet controls for the guest relay, not SSH or FUSE qualification."""
import hashlib
import errno
import io
import json
import os
from pathlib import Path
import select
import signal
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from vm_acceptance import sshfs_sftp as relay
import atomic_file
import directory_watch


SERVER = r'''
import json, os, pathlib, runpy, struct, sys
api = runpy.run_path(sys.argv[1], run_name='sftp_fixture_library')
read, write, string = api['read_packet'], api['write_packet'], api['string_at']
root, mode = pathlib.Path(sys.argv[2]), sys.argv[3]
born = root / f'server-birth.json.{os.getpid()}'
born.write_text(json.dumps(api['birth'](os.getpid())))
born.replace(root / 'server-birth.json')
handles = {}
try:
    while (packet := read(sys.stdin.buffer)) is not None:
        kind = packet[0]
        identity = packet[1:5]
        with (root / 'requests.jsonl').open('a') as log:
            log.write(json.dumps({'kind': kind, 'id': int.from_bytes(identity, 'big')}) + '\n')
        if kind == 1:
            reply = b'\2' + struct.pack('>I', 3)
        elif kind == 3:
            path, offset = string(packet, 5)
            flags = api['open_flags'](packet, offset)
            access = os.O_RDWR if flags & 3 == 3 else os.O_WRONLY if flags & 2 else os.O_RDONLY
            for portable, native in ((4, os.O_APPEND), (8, os.O_CREAT), (16, os.O_TRUNC), (32, os.O_EXCL)):
                if flags & portable:
                    access |= native
            fd = os.open(os.fsdecode(path), access, 0o600)
            number = next(value for value in range(len(handles) + 1) if struct.pack('>I', value) not in handles)
            handle = struct.pack('>I', number)
            handles[handle] = fd
            if mode == 'hold-open':
                (root / 'open-entered').touch()
                # The relay under test is in tests/vm/vm_acceptance/, beside
                # the watch that wakes this hold when it is released.
                sys.path.insert(0, str(pathlib.Path(sys.argv[1]).resolve().parents[1]))
                import directory_watch
                directory_watch.await_path(root / 'open-release', seconds=None)
            reply = b'\x66' + identity + struct.pack('>I', len(handle)) + handle
        elif kind == 6:
            found, start = string(packet, 5)
            offset, = struct.unpack_from('>Q', packet, start)
            value, _ = string(packet, start + 8)
            os.pwrite(handles[found], value, offset)
            reply = b'\x65' + (b'\0\0\0\0' if mode == 'wrong-request' else identity) + struct.pack('>I', 0)
        elif kind == 5:
            found, start = string(packet, 5)
            offset, size = struct.unpack_from('>QI', packet, start)
            value = os.pread(handles[found], size, offset)
            reply = b'\x67' + identity + struct.pack('>I', len(value)) + value
        elif kind == 4:
            found, _ = string(packet, 5)
            os.close(handles.pop(found))
            reply = b'\x65' + identity + struct.pack('>I', 4 if mode == 'bad-close' else 0)
        else:
            raise RuntimeError('unexpected request')
        write(sys.stdout.buffer, reply)
finally:
    for fd in handles.values():
        os.close(fd)
'''


def string(value):
    return struct.pack(">I", len(value)) + value


def _assert_fd_closed(test_case, descriptor):
    with test_case.assertRaises(OSError) as caught:
        os.fstat(descriptor)
    test_case.assertEqual(caught.exception.errno, errno.EBADF)


def _close_remaining_fds(descriptors, *, stat_fn=os.fstat, close_fn=os.close):
    for descriptor in descriptors:
        try:
            stat_fn(descriptor)
        except OSError as error:
            if error.errno != errno.EBADF:
                raise
        else:
            close_fn(descriptor)


class SshfsSftpContracts(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.program = str(Path(relay.__file__).resolve())
        self.server = self.root / "server.py"
        atomic_file.write_text(self.server, SERVER)
        # The armed folder is the root; File Explorer writes its copy there
        # under a hidden partial name.
        self.target = self.root / ".large.bin.seeddesk-partial"
        self.allocation = "a" * 32
        self.scope = {"unit": "controlled-peer", "invocation": "b" * 32,
                      "cgroup": relay.cgroup(os.getpid())}
        relay.arm(self.root, {"allocation": self.allocation, "stage": str(self.root),
                             "scope": self.scope, "fault": "stop"}, 10)

    def transfer_path(self, suffix):
        return self.root / f"transfer-{self.allocation}{suffix}"

    def read_json(self, path):
        return json.loads(path.read_text())

    def add_process_cleanup(self, child):
        def retire():
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)
            for stream in (child.stdin, child.stdout, child.stderr):
                if stream is not None:
                    stream.close()
        self.addCleanup(retire)

    def start(self, mode="ordinary", *, wait_open=True, flags=2 | 8 | 16, scope=None):
        child = subprocess.Popen([sys.executable, self.program, "relay", str(self.root),
                                  json.dumps(self.scope if scope is None else scope).encode().hex(),
                                  sys.executable, str(self.server), self.program, str(self.root), mode],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 start_new_session=True)
        def retire():
            if child.poll() is None:
                (self.root / "open-release").touch()
                path = self.transfer_path(".json")
                if path.exists():
                    record = self.read_json(path)
                    if record["held"] is not None:
                        self.release(record)
                child.stdin.close()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    # These controlled servers never detach; keep the group
                    # leader unreaped while independently ending its child.
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait(timeout=10)
            for stream in (child.stdin, child.stdout, child.stderr):
                stream.close()
        self.addCleanup(retire)
        relay.write_packet(child.stdin, b"\1" + struct.pack(">I", 3))
        self.assertEqual(self.reply(child), b"\2" + struct.pack(">I", 3))
        relay.write_packet(child.stdin, b"\3" + struct.pack(">I", 7) + string(os.fsencode(self.target))
                           + struct.pack(">II", flags, 0))
        if not wait_open:
            return child
        opened = self.reply(child)
        self.assertEqual(opened[0], 102)
        self.handle = relay.string_at(opened, 5)[0]
        return child

    def reply(self, child):
        self.assertTrue(select.select([child.stdout], [], [], 10)[0], "the relay did not reply")
        return relay.read_packet(child.stdout)

    def write(self, child, identity, offset, value):
        relay.write_packet(child.stdin, b"\6" + struct.pack(">I", identity) + string(self.handle)
                           + struct.pack(">Q", offset) + string(value))

    def write_ok(self, child, identity, offset, value):
        self.write(child, identity, offset, value)
        self.assertTrue(relay.successful_status(self.reply(child), identity))

    def open(self, child, identity, flags, *, attributes=b"\0\0\0\0", path=None):
        path = self.target if path is None else path
        relay.write_packet(child.stdin, b"\3" + struct.pack(">I", identity) + string(os.fsencode(path))
                           + struct.pack(">I", flags) + attributes)
        reply = self.reply(child)
        self.assertEqual(reply[0], 102)
        self.assertEqual(relay.request_id(reply), identity)
        return relay.string_at(reply, 5)[0]

    def read(self, child, identity, handle, expected):
        relay.write_packet(child.stdin, b"\5" + struct.pack(">I", identity) + string(handle)
                           + struct.pack(">QI", 0, len(expected)))
        reply = self.reply(child)
        self.assertEqual((reply[0], relay.request_id(reply)), (103, identity))
        self.assertEqual(relay.string_at(reply, 5)[0], expected)

    def close_handle(self, child, identity, handle):
        relay.write_packet(child.stdin, b"\4" + struct.pack(">I", identity) + string(handle))
        self.assertTrue(relay.successful_status(self.reply(child), identity))

    def finish_relay(self, child):
        server = self.read_json(self.root / "server-birth.json")
        child.stdin.close()
        self.assertEqual(child.wait(timeout=10), 0, child.stderr.read().decode())
        self.assertTrue(relay.retired(server))

    def rearm(self, number):
        self.allocation = format(number, "032x")
        relay.arm(self.root, {"allocation": self.allocation, "stage": str(self.root),
                             "scope": self.scope, "fault": "stop"}, 10)

    def record(self, predicate):
        path = self.transfer_path(".json")

        def published():
            try:
                value = self.read_json(path)
            except FileNotFoundError:
                return None
            return value if predicate(value) else None

        try:
            return directory_watch.wait_until(published, seconds=10, what="the exact transfer receipt",
                                              watching=(self.root,))
        except TimeoutError:
            self.fail("the exact transfer receipt was not published")

    def hold(self, child):
        self.write_ok(child, 8, 0, b"first")
        self.write(child, 9, 5, b"-inflight")
        return self.record(lambda item: item["held"] is not None)

    def complete_held_transfer(self, child):
        held = self.hold(child)
        self.release(held)
        self.reply(child)
        self.close(child)
        self.reply(child)
        return self.record(lambda item: item["closed"])

    def release(self, receipt, **changes):
        value = {"allocation": self.allocation, "owner": receipt["owner"],
                 "handle": receipt["handle"], "request": receipt["held"]["request"], **changes}
        relay.publish(self.transfer_path(".release"), value)

    def close(self, child):
        relay.write_packet(child.stdin, b"\4" + struct.pack(">I", 10) + string(self.handle))

    def helper(self, proc, *, location="fixture-location"):
        child = subprocess.Popen([sys.executable, "-c",
                                  "import signal; print('ready', flush=True); signal.pause()"],
                                 stdout=subprocess.PIPE, text=True)
        self.add_process_cleanup(child)
        self.assertTrue(select.select([child.stdout], [], [], 10)[0])
        self.assertEqual(child.stdout.readline(), "ready\n")
        entry = proc / str(child.pid)
        entry.mkdir(parents=True)
        # The process is real; only its purpose metadata is a controlled /proc
        # peer so these tests do not require an installed or mounted SSHFS.
        (entry / "exe").symlink_to("/usr/bin/sshfs")
        atomic_file.write_bytes(entry / "environ", b"SEEDDESK_SSH_LOCATION=" + location.encode() + b"\0")
        return child

    def test_helper_kill_pins_one_original_and_never_signals_a_second_match_or_other_location(self):
        proc = self.root / "proc"
        first = self.helper(proc)
        unrelated = self.helper(proc, location="another-location")
        first_birth = relay.birth(first.pid)
        second = self.helper(proc)
        with mock.patch.object(relay.signal, "pidfd_send_signal") as send, \
                self.assertRaisesRegex(RuntimeError, "exactly one SSHFS helper"):
            relay.helper_processes("fixture-location", kill=True, proc=proc)
        send.assert_not_called()
        self.assertIsNone(first.poll())
        self.assertIsNone(second.poll())
        atomic_file.write_bytes(proc / str(second.pid) / "environ", b"SEEDDESK_SSH_LOCATION=another-location\0")
        found = relay.helper_processes("fixture-location", kill=True, proc=proc)
        self.assertEqual(found, [first_birth])
        self.assertEqual(first.wait(timeout=10), -signal.SIGKILL)
        self.assertIsNone(second.poll())
        self.assertIsNone(unrelated.poll())

    def test_helper_birth_change_and_non_disappearance_read_error_cannot_become_kill_success(self):
        proc = self.root / "proc"
        child = self.helper(proc)
        identity = relay.birth(child.pid)
        with mock.patch.object(relay, "birth", side_effect=(identity, identity, {**identity, "birth": identity["birth"] + 1})), \
                mock.patch.object(relay.signal, "pidfd_send_signal") as send, \
                self.assertRaisesRegex(RuntimeError, "changed while pinning"):
            relay.helper_processes("fixture-location", kill=True, proc=proc)
        send.assert_not_called()
        with mock.patch.object(Path, "read_bytes", side_effect=PermissionError(errno.EACCES, "denied")), \
                mock.patch.object(relay.signal, "pidfd_send_signal") as send, self.assertRaises(PermissionError):
            relay.helper_processes("fixture-location", kill=True, proc=proc)
        send.assert_not_called()
        with mock.patch.object(relay.signal, "pidfd_send_signal", side_effect=ProcessLookupError(errno.ESRCH, "ended")), \
                self.assertRaises(ProcessLookupError):
            relay.helper_processes("fixture-location", kill=True, proc=proc)
        self.assertIsNone(child.poll())

    def test_namespace_entry_pins_the_descriptor_and_refuses_a_reused_terminal_before_setns(self):
        identity = relay.birth(os.getpid())
        opened = []
        original = os.open
        def open_namespace(*args, **kwargs):
            descriptor = original(*args, **kwargs)
            opened.append(descriptor)
            return descriptor
        library = mock.Mock()
        library.setns.return_value = 0
        with mock.patch.object(relay.os, "open", side_effect=open_namespace), \
                mock.patch.object(relay.ctypes, "CDLL", return_value=library):
            relay.enter_namespace(identity)
        library.setns.assert_called_once_with(opened[0], 0)
        _assert_fd_closed(self, opened[0])
        with mock.patch.object(relay.os, "open", side_effect=open_namespace), \
                mock.patch.object(relay, "birth", side_effect=(identity, {**identity, "birth": identity["birth"] + 1})), \
                mock.patch.object(relay.ctypes, "CDLL") as library, \
                self.assertRaisesRegex(RuntimeError, "changed during namespace entry"):
            relay.enter_namespace(identity)
        library.assert_not_called()
        _assert_fd_closed(self, opened[-1])
        with mock.patch.object(relay.os, "open") as opened_file, \
                self.assertRaisesRegex(RuntimeError, "not the retained process birth"):
            relay.enter_namespace({**identity, "birth": identity["birth"] + 1})
        opened_file.assert_not_called()

    def test_hold_requires_real_first_write_and_close_acknowledges_the_exact_admitted_suffix(self):
        child = self.start()
        held = self.hold(child)
        self.assertEqual(held["owner"], relay.birth(child.pid))
        self.assertEqual(held["path"], str(self.target))
        self.assertEqual(held["held"], {"request": 9, "offset": 5, "length": 9,
                                        "sha256": hashlib.sha256(b"-inflight").hexdigest()})
        self.assertEqual((held["forwarded_writes"], held["completed_writes"]), (1, 1))
        self.assertEqual(self.target.read_bytes(), b"first")
        self.assertFalse(select.select([child.stdout], [], [], 0)[0], "a held write replied early")
        self.release(held)
        self.assertTrue(relay.successful_status(self.reply(child), 9))
        self.close(child)
        self.assertTrue(relay.successful_status(self.reply(child), 10))
        final = self.record(lambda item: item["closed"])
        self.assertEqual((final["completed_writes"], final["completed_bytes"]), (2, 14))
        self.assertEqual(final["close_request"], 10)
        self.assertIsNone(final["held"])
        self.assertEqual(self.target.read_bytes(), b"first-inflight")
        child.stdin.close()
        self.assertEqual(child.wait(timeout=10), 0, child.stderr.read().decode())
        self.assertTrue(relay.retired(final["server"]), "the real server child was not reaped")

    def test_stale_release_cannot_forward_the_held_write_and_error_still_reaps_the_server(self):
        child = self.start()
        held = self.hold(child)
        self.release(held, request=10)
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertIn("release does not name", child.stderr.read().decode())
        self.assertEqual(self.target.read_bytes(), b"first")
        self.assertTrue(relay.retired(held["server"]))

    def test_a_reply_for_another_request_never_becomes_a_completed_write(self):
        child = self.start("wrong-request")
        self.write(child, 8, 0, b"first")
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertIn("reply names another request", child.stderr.read().decode())
        record = self.record(lambda item: item["forwarded_writes"] == 1)
        self.assertEqual(record["completed_writes"], 0)
        self.assertTrue(relay.retired(record["server"]))

    def test_failed_close_is_not_a_terminal_success(self):
        child = self.start("bad-close")
        held = self.hold(child)
        self.release(held)
        self.assertTrue(relay.successful_status(self.reply(child), 9))
        self.close(child)
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertIn("did not close successfully", child.stderr.read().decode())
        record = self.record(lambda item: item["completed_writes"] == 2)
        self.assertFalse(record["closed"])
        self.assertTrue(relay.retired(record["server"]))

    def test_stop_receipt_waits_for_the_exact_server_and_resume_preserves_its_real_reply(self):
        child = self.start()
        held = self.hold(child)
        self.assertTrue(held["server_stopped"])
        self.assertEqual(held["scope"], self.scope)
        state = Path(f"/proc/{held['server']['pid']}/stat").read_text().rsplit(")", 1)[1].split()[0]
        self.assertEqual(state, "T")
        result = subprocess.run([sys.executable, self.program, "resume", str(self.root), self.allocation],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(relay.successful_status(self.reply(child), 9))

    def test_same_size_rewrite_changes_the_content_digest(self):
        atomic_file.write_bytes(self.target, b"first")
        before = relay.digest(self.target)
        atomic_file.write_bytes(self.target, b"other")
        after = relay.digest(self.target)
        self.assertEqual(before["size"], after["size"])
        self.assertNotEqual(before["sha256"], after["sha256"])

    def test_reopen_is_sticky_even_when_the_fixture_prevents_its_write_and_bytes_stay_equal(self):
        child = self.start()
        terminal = self.complete_held_transfer(child)
        before = relay.digest(self.target)
        relay.write_packet(child.stdin, b"\3" + struct.pack(">I", 11) + string(os.fsencode(self.target))
                           + struct.pack(">II", 2, 0))
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertIn("reopened or replayed", child.stderr.read().decode())
        self.assertEqual(relay.digest(self.target), before)
        self.assertEqual(self.record(lambda item: item["closed"]), terminal)
        violation = self.read_json(self.transfer_path(".violation.json"))
        self.assertEqual(violation["allocation"], self.allocation)
        self.assertIn("reopened", violation["reason"])
        self.assertTrue(relay.retired(terminal["server"]))

    def test_only_a_hidden_partial_directly_in_the_armed_folder_spends_the_claim(self):
        for name in ("/a.b/.large.bin.seeddesk-partial", "/a.b/.large.bin.3.seeddesk-partial",
                     "/a.b/.x.seeddesk-partial"):
            with self.subTest(name=name):
                self.assertTrue(relay.hidden_partial("/a.b", name))
        for name in ("/a.b/large.bin", "/a.b/large.bin.seeddesk-partial", "/a.b/.seeddesk-partial",
                     "/a.b/..seeddesk-partial", "/a.b/.large.bin.seeddesk-partial/x",
                     "/a.b/.large.bin.seeddesk-partial.tmp", "/axb/.large.bin.seeddesk-partial",
                     "/a.b/sub/.large.bin.seeddesk-partial", "/a.b/.sub/large.bin.seeddesk-partial",
                     "/a.b/.large.bin.seeddesk-partial\n", "/a.b/.large\n.bin.seeddesk-partial"):
            with self.subTest(name=name):
                self.assertFalse(relay.hidden_partial("/a.b", name))
        with self.assertRaisesRegex(RuntimeError, "absolute destination folder"):
            relay.arm(self.root, {"allocation": self.allocation, "path": str(self.target),
                                  "scope": self.scope, "fault": "stop"}, 10)
        # A partial in a subfolder and the final name are written through the
        # real server unclaimed.
        nested = self.root / "sub" / self.target.name
        nested.parent.mkdir()
        partial, self.target = self.target, nested
        child = self.start()
        self.target, probe = partial, self.handle
        self.write_ok(child, 8, 0, b"probe")
        self.close_handle(child, 9, probe)
        final = self.open(child, 10, 2 | 8, path=self.root / "large.bin")
        self.close_handle(child, 11, final)
        claim = self.transfer_path(".claim.json")
        self.assertFalse(claim.exists())
        self.handle = self.open(child, 12, 2 | 8 | 16)
        self.write_ok(child, 13, 0, b"first")
        self.assertEqual(self.read_json(claim)["open_request"], 12)
        self.assertEqual(self.record(lambda value: value["completed_writes"] == 1)["path"], str(self.target))
        self.assertEqual(nested.read_bytes(), b"probe")
        self.close_handle(child, 14, self.handle)
        self.finish_relay(child)

    def test_read_only_open_before_the_writer_never_spends_its_claim(self):
        atomic_file.write_bytes(self.target, b"original")
        child = self.start(flags=1)
        reader = self.handle
        self.read(child, 8, reader, b"original")
        self.close_handle(child, 9, reader)
        claim = self.transfer_path(".claim.json")
        self.assertFalse(claim.exists())
        self.assertFalse(self.transfer_path(".json").exists())
        self.handle = self.open(child, 10, 2 | 16)
        self.write_ok(child, 11, 0, b"replacement")
        self.close_handle(child, 12, self.handle)
        self.assertEqual(self.read_json(claim)["open_request"], 10)
        self.assertEqual(self.record(lambda value: value["closed"])["completed_bytes"], 11)
        self.assertEqual(self.target.read_bytes(), b"replacement")
        self.finish_relay(child)

    def replacement_scope(self):
        return dict(self.scope, unit="replacement-listener", invocation="c" * 32)

    def test_replacement_listener_read_never_spends_the_original_write_claim(self):
        atomic_file.write_bytes(self.target, b"original")
        reader = self.start(flags=1, scope=self.replacement_scope())
        self.read(reader, 8, self.handle, b"original")
        self.close_handle(reader, 9, self.handle)
        claim = self.transfer_path(".claim.json")
        self.assertFalse(claim.exists())
        self.assertFalse(self.transfer_path(".json").exists())
        self.assertFalse(self.transfer_path(".violation.json").exists())
        self.finish_relay(reader)
        writer = self.start()
        self.write_ok(writer, 8, 0, b"replacement")
        self.close_handle(writer, 9, self.handle)
        self.assertEqual(self.read_json(claim)["scope"], self.scope)
        self.assertEqual(self.record(lambda value: value["closed"])["completed_bytes"], 11)
        self.finish_relay(writer)

    def test_replacement_listener_reads_preserve_live_and_closed_original_write_ledgers(self):
        for number, closed in enumerate((False, True), 300):
            with self.subTest(closed=closed):
                self.rearm(number)
                writer = self.start()
                writer_handle = self.handle
                self.write_ok(writer, 8, 0, b"first")
                if closed:
                    self.close_handle(writer, 9, writer_handle)
                original = self.record(lambda value: value["completed_writes"] == 1 and value["closed"] == closed)
                claim_path = self.transfer_path(".claim.json")
                claim = claim_path.read_bytes()
                reader = self.start(flags=1, scope=self.replacement_scope())
                self.read(reader, 8, self.handle, b"first")
                self.close_handle(reader, 9, self.handle)
                self.finish_relay(reader)
                self.assertEqual(self.record(lambda value: value["completed_writes"] == 1), original)
                self.assertEqual(claim_path.read_bytes(), claim)
                self.assertEqual(self.target.read_bytes(), b"first")
                self.assertFalse(self.transfer_path(".violation.json").exists())
                if not closed:
                    self.close_handle(writer, 10, writer_handle)
                writer.stdin.close()
                self.assertEqual(writer.wait(timeout=10), 0, writer.stderr.read().decode())
                self.assertTrue(relay.retired(original["server"]))

    def test_replacement_listener_mutating_open_refuses_before_claim_or_forward(self):
        for flags in (2, 3, 1 | 4, 1 | 8, 1 | 16, 1 | 32):
            with self.subTest(flags=flags):
                self.rearm(400 + flags)
                atomic_file.write_bytes(self.target, b"original")
                (self.root / "requests.jsonl").unlink(missing_ok=True)
                child = self.start(flags=flags, scope=self.replacement_scope(), wait_open=False)
                self.assertNotEqual(child.wait(timeout=10), 0)
                server = self.read_json(self.root / "server-birth.json")
                requests = [json.loads(line) for line in (self.root / "requests.jsonl").read_text().splitlines()]
                self.assertEqual(requests, [{"kind": 1, "id": 3}])
                self.assertFalse(self.transfer_path(".claim.json").exists())
                self.assertFalse(self.transfer_path(".json").exists())
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertIn("another listener allocation", failure["reason"])
                self.assertEqual(failure["request"], {"kind": 3, "id": 7, "pflags": flags,
                    "phase": "unclaimed", "listener_scope": self.replacement_scope(), "armed_scope": self.scope})
                self.assertEqual(self.target.read_bytes(), b"original")
                self.assertTrue(relay.retired(server))

    def test_replacement_listener_malformed_open_is_not_read_admission(self):
        for number, suffix in enumerate((b"\0\0\0", struct.pack(">II", 0, 0),
                                        struct.pack(">II", 1, 16), struct.pack(">II", 1, 0) + b"extra"), 500):
            with self.subTest(suffix=suffix):
                self.rearm(number)
                atomic_file.write_bytes(self.target, b"original")
                child = self.start(flags=1, scope=self.replacement_scope())
                server = self.read_json(self.root / "server-birth.json")
                requests = (self.root / "requests.jsonl").read_bytes()
                relay.write_packet(child.stdin, b"\3" + struct.pack(">I", 8) + string(os.fsencode(self.target)) + suffix)
                self.assertNotEqual(child.wait(timeout=10), 0)
                self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
                self.assertFalse(self.transfer_path(".claim.json").exists())
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertIn("SFTP OPEN", failure["reason"])
                self.assertEqual(failure["request"]["listener_scope"], self.replacement_scope())
                self.assertEqual(failure["request"]["armed_scope"], self.scope)
                self.assertEqual(self.target.read_bytes(), b"original")
                self.assertTrue(relay.retired(server))

    def test_replacement_listener_read_or_foreign_handle_cannot_write(self):
        for number, foreign in enumerate((False, True), 600):
            with self.subTest(foreign=foreign):
                self.rearm(number)
                atomic_file.write_bytes(self.target, b"original")
                child = self.start(flags=1, scope=self.replacement_scope())
                server = self.read_json(self.root / "server-birth.json")
                if foreign:
                    self.handle = b"foreign"
                requests = (self.root / "requests.jsonl").read_bytes()
                self.write(child, 8, 0, b"unadmitted")
                self.assertNotEqual(child.wait(timeout=10), 0)
                self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertIn("foreign" if foreign else "read-only", failure["reason"])
                self.assertFalse(self.transfer_path(".claim.json").exists())
                self.assertEqual(self.target.read_bytes(), b"original")
                self.assertTrue(relay.retired(server))

    def test_read_only_open_read_and_close_leave_live_and_closed_write_ledgers_unchanged(self):
        child = self.start()
        writer = self.handle
        self.write_ok(child, 8, 0, b"first")
        live = self.record(lambda value: value["completed_writes"] == 1)
        claim = self.transfer_path(".claim.json").read_bytes()
        reader = self.open(child, 9, 1)
        self.assertNotEqual(reader, writer)
        self.read(child, 10, reader, b"first")
        self.close_handle(child, 11, reader)
        self.assertEqual(self.record(lambda value: value["completed_writes"] == 1), live)
        self.close_handle(child, 12, writer)
        closed = self.record(lambda value: value["closed"])
        # The real server reuses a numeric handle after CLOSE. Its new read
        # lifetime must not rewrite the earlier transfer's close identity.
        attributes = struct.pack(">IQIIIIII", 0x8000000f, 5, 1, 2, 0o600, 3, 4, 1) + string(b"type") + string(b"value")
        reader = self.open(child, 13, 1, attributes=attributes)
        self.assertEqual(reader, writer)
        self.read(child, 14, reader, b"first")
        self.close_handle(child, 15, reader)
        self.assertEqual(self.record(lambda value: value["closed"]), closed)
        self.assertEqual(self.transfer_path(".claim.json").read_bytes(), claim)
        self.assertFalse(self.transfer_path(".violation.json").exists())
        self.finish_relay(child)

    def test_every_mutating_reopen_refuses_before_forwarding_and_retains_its_exact_flags(self):
        for flags in (2, 3, 1 | 4, 1 | 8, 1 | 16, 1 | 32):
            with self.subTest(flags=flags):
                self.rearm(flags)
                child = self.start()
                self.write_ok(child, 8, 0, b"first")
                self.close_handle(child, 9, self.handle)
                terminal = self.record(lambda value: value["closed"])
                requests = (self.root / "requests.jsonl").read_bytes()
                relay.write_packet(child.stdin, b"\3" + struct.pack(">I", 10) + string(os.fsencode(self.target))
                                   + struct.pack(">II", flags, 0))
                self.assertNotEqual(child.wait(timeout=10), 0)
                self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
                self.assertEqual(self.target.read_bytes(), b"first")
                self.assertEqual(self.record(lambda value: value["closed"]), terminal)
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertEqual(failure["request"], {"kind": 3, "id": 10, "pflags": flags,
                                                     "phase": "closed", "claim_exists": True})
                self.assertTrue(relay.retired(terminal["server"]))

    def test_malformed_open_never_claims_or_reaches_the_real_server(self):
        malformed = (b"\0\0\0", struct.pack(">II", 0, 0), struct.pack(">II", 64, 0),
                     struct.pack(">II", 1, 16), struct.pack(">II", 1, 1),
                     struct.pack(">III", 1, 0x80000000, 2) + string(b"only-one"),
                     struct.pack(">II", 1, 0) + b"trailing")
        for number, suffix in enumerate(malformed, 100):
            with self.subTest(suffix=suffix):
                self.rearm(number)
                atomic_file.write_bytes(self.target, b"original")
                child = self.start(flags=1)
                server = self.read_json(self.root / "server-birth.json")
                requests = (self.root / "requests.jsonl").read_bytes()
                relay.write_packet(child.stdin, b"\3" + struct.pack(">I", 8) + string(os.fsencode(self.target)) + suffix)
                self.assertNotEqual(child.wait(timeout=10), 0)
                self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
                self.assertFalse(self.transfer_path(".claim.json").exists())
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertEqual((failure["request"]["id"], failure["request"]["phase"]), (8, "unclaimed"))
                self.assertEqual(self.target.read_bytes(), b"original")
                self.assertTrue(relay.retired(server))

    def test_read_only_or_foreign_handles_cannot_write_the_armed_transfer(self):
        for number, foreign in enumerate((False, True), 200):
            with self.subTest(foreign=foreign):
                self.rearm(number)
                child = self.start()
                self.write_ok(child, 8, 0, b"first")
                record = self.record(lambda value: value["completed_writes"] == 1)
                self.handle = b"foreign-handle" if foreign else self.open(child, 9, 1)
                requests = (self.root / "requests.jsonl").read_bytes()
                self.write(child, 10, 5, b"unadmitted")
                self.assertNotEqual(child.wait(timeout=10), 0)
                self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
                self.assertEqual(self.target.read_bytes(), b"first")
                self.assertEqual(self.record(lambda value: value["completed_writes"] == 1), record)
                failure = self.read_json(self.transfer_path(".violation.json"))
                self.assertIn("foreign" if foreign else "read-only", failure["reason"])
                self.assertTrue(relay.retired(record["server"]))

    def test_read_only_round_trip_cannot_reset_the_original_writer_offset(self):
        child = self.start()
        self.write_ok(child, 8, 0, b"first")
        record = self.record(lambda value: value["completed_writes"] == 1)
        reader = self.open(child, 9, 1)
        self.read(child, 10, reader, b"first")
        self.close_handle(child, 11, reader)
        requests = (self.root / "requests.jsonl").read_bytes()
        self.write(child, 12, 0, b"replayed")
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertEqual((self.root / "requests.jsonl").read_bytes(), requests)
        self.assertEqual(self.target.read_bytes(), b"first")
        self.assertEqual(self.record(lambda value: value["completed_writes"] == 1), record)
        failure = self.read_json(self.transfer_path(".violation.json"))
        self.assertIn("repeated or skipped a write offset", failure["reason"])
        self.assertTrue(relay.retired(record["server"]))

    def test_write_to_a_closed_handle_is_sticky_even_without_a_new_open(self):
        child = self.start()
        terminal = self.complete_held_transfer(child)
        before = relay.digest(self.target)
        self.write(child, 11, 14, b"replayed")
        self.assertNotEqual(child.wait(timeout=10), 0)
        self.assertIn("closed transfer handle", child.stderr.read().decode())
        self.assertEqual(relay.digest(self.target), before)
        self.assertEqual(self.record(lambda item: item["closed"]), terminal)
        failure = self.read_json(self.transfer_path(".violation.json"))
        self.assertIn("closed transfer handle", failure["reason"])

    def _capture_spawned_servers(self):
        children = []
        original = subprocess.Popen
        def spawn(*args, **kwargs):
            child = original(*args, **kwargs)
            children.append(child)
            self.add_process_cleanup(child)
            return child
        return children, spawn

    def test_birth_failure_after_spawn_still_ends_and_reaps_the_real_server(self):
        children, spawn = self._capture_spawned_servers()
        with mock.patch.object(relay.subprocess, "Popen", spawn), \
                mock.patch.object(relay, "birth", side_effect=OSError("held birth failure")), \
                self.assertRaisesRegex(OSError, "held birth failure"):
            relay.relay(self.root, [sys.executable, "-c", "import signal; signal.pause()"], self.scope)
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(children[0].returncode, "the guard did not reap its real child")

    def test_open_publication_failure_still_reaps_the_real_server(self):
        incoming = io.BytesIO()
        relay.write_packet(incoming, b"\1" + struct.pack(">I", 3))
        relay.write_packet(incoming, b"\3" + struct.pack(">I", 7) + string(os.fsencode(self.target))
                           + struct.pack(">II", 2 | 8 | 16, 0))
        incoming.seek(0)
        children, spawn = self._capture_spawned_servers()
        with mock.patch.object(relay.subprocess, "Popen", spawn), \
                mock.patch.object(relay, "publish", side_effect=OSError("publication failed")), \
                self.assertRaisesRegex(OSError, "publication failed"):
            relay.relay(self.root, [sys.executable, str(self.server), self.program, str(self.root), "ordinary"],
                        self.scope, incoming, io.BytesIO())
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(children[0].returncode)
        self.assertTrue(self.transfer_path(".violation.json").exists())

    def test_competing_connection_cannot_admit_an_open_while_the_first_reply_is_held(self):
        first = self.start("hold-open", wait_open=False)
        directory_watch.await_path(self.root / "open-entered", seconds=10, what="the first real OPEN held")
        self.assertFalse(self.transfer_path(".json").exists())
        second = self.start(wait_open=False)
        self.assertNotEqual(second.wait(timeout=10), 0)
        self.assertIn("reopened or replayed", second.stderr.read().decode())
        claim = self.read_json(self.transfer_path(".claim.json"))
        self.assertEqual(claim["owner"], relay.birth(first.pid))
        violation = self.read_json(self.transfer_path(".violation.json"))
        self.assertEqual(violation["owner"]["pid"], second.pid)
        (self.root / "open-release").touch()
        self.assertEqual(self.reply(first)[0], 102)
        self.record(lambda item: item["owner"] == claim["owner"])

    def _assert_listener_readiness(self, script, args, check_ready, parse_bound, other_target, *, connect_message=None):
        child = subprocess.Popen([sys.executable, "-c", script, *args], stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.add_process_cleanup(child)
        target = parse_bound(child.stdout.readline().strip())
        identity = relay.birth(child.pid)
        self.assertFalse(check_ready(identity, target))
        child.stdin.write("listen\n")
        child.stdin.flush()
        self.assertEqual(child.stdout.readline().strip(), "listening")
        self.assertTrue(check_ready(identity, target))
        self.assertFalse(check_ready(identity, other_target(target)))
        child.stdin.write("finish\n")
        child.stdin.flush()
        self.assertEqual(child.stdout.readline().strip(), "False", connect_message)
        self.assertEqual(child.wait(timeout=10), 0)

    def test_listener_readiness_uses_its_socket_and_does_not_connect(self):
        script = r'''
import select, socket, sys
listener = socket.socket()
listener.bind(('127.0.0.1', 0))
print(listener.getsockname()[1], flush=True)
sys.stdin.readline()
listener.listen()
print('listening', flush=True)
sys.stdin.readline()
print(bool(select.select([listener], [], [], 0)[0]), flush=True)
'''
        self._assert_listener_readiness(
            script, (), relay.listener_ready, int, lambda port: port + 1,
            connect_message="readiness connected to the listener")

    def test_agent_socket_readiness_requires_the_retained_listener_without_connecting(self):
        script = r'''
import select, socket, sys
listener = socket.socket(socket.AF_UNIX)
listener.bind(sys.argv[1])
print('bound', flush=True)
sys.stdin.readline()
listener.listen()
print('listening', flush=True)
sys.stdin.readline()
print(bool(select.select([listener], [], [], 0)[0]), flush=True)
'''
        path = str(self.root / "agent.sock")
        def expect_bound(line):
            self.assertEqual(line, "bound")
            return path
        self._assert_listener_readiness(
            script, (path,), relay.unix_listener_ready, expect_bound, lambda value: value + "-other")

    def test_handle_retains_the_open_file_until_release_and_closes_before_its_result(self):
        atomic_file.write_text(self.target, "original")
        script = r'''
import json, pathlib, runpy, sys
api = runpy.run_path(sys.argv[1])
api['hold_handle'](pathlib.Path(sys.argv[2]), sys.argv[3],
                   lambda value: print(json.dumps(value), flush=True))
'''
        child = subprocess.Popen([sys.executable, "-c", script, self.program, str(self.root), str(self.target)],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.add_process_cleanup(child)
        self.assertTrue(select.select([child.stdout], [], [], 10)[0])
        self.assertEqual(json.loads(child.stdout.readline()), {"opened": str(self.target)})
        self.target.unlink()
        atomic_file.write_text(self.target, "replacement")
        (self.root / "handle-read").touch()
        self.assertTrue(select.select([child.stdout], [], [], 10)[0])
        self.assertEqual(json.loads(child.stdout.readline()),
                         {"closed": str(self.target), "result": {"bytes": "original"}})
        self.assertEqual(child.wait(timeout=10), 0, child.stderr.read())
        self.assertEqual(self.read_json(self.root / "handle-result.json"), {"bytes": "original"})


class SshfsHandleFailureContracts(unittest.TestCase):
    def _prepare_held_target(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        target = root / "held"
        atomic_file.write_text(target, "original")
        (root / "handle-read").touch()
        return root, target

    def failed_handle(self, *, read_error=None, close_error=None, publication_error=None,
                      broken_diagnostics=False):
        root, target = self._prepare_held_target()
        announcements, descriptors, closes, reads = [], [], [], []
        output = io.StringIO()
        real_open, real_close, real_read = os.open, os.close, os.pread

        def opened(path, flags):
            descriptor = real_open(path, flags)
            descriptors.append(descriptor)
            return descriptor

        def announce(value):
            announcements.append(value)
            if "opened" in value:
                # The later read must still use this retained inode, not
                # rediscover the replacement at the same path.
                self.assertEqual(os.fstat(descriptors[0]).st_ino, target.stat().st_ino)
                target.unlink()
                target.write_text("replacement")  # atomic-write: exempt os.open is patched here to count the relay's own descriptors

        def read(descriptor, size, offset):
            reads.append(real_read(descriptor, size, offset))
            if read_error is not None:
                raise read_error
            return reads[-1]

        def close(descriptor):
            closes.append(descriptor)
            real_close(descriptor)
            if close_error is not None:
                raise close_error

        def publication(path, result):
            self.assertEqual(path, root / "handle-result.json")
            _assert_fd_closed(self, descriptors[0])
            if publication_error is not None:
                raise publication_error
            self.fail("a failed close reached result publication")

        if broken_diagnostics:
            output = mock.Mock()
            output.write.side_effect = OSError(errno.ENOSPC, "controlled diagnostic failure")
        try:
            with mock.patch.dict(os.environ, {"SEEDDESK_VM_PROBE_ALLOCATION": "a" * 32}), \
                 mock.patch.object(relay.os, "open", side_effect=opened), \
                 mock.patch.object(relay.os, "pread", side_effect=read), \
                 mock.patch.object(relay.os, "close", side_effect=close), \
                 mock.patch.object(relay, "publish", side_effect=publication), \
                 mock.patch.object(relay.sys, "stderr", output):
                with self.assertRaises(OSError) as caught:
                    relay.hold_handle(root, str(target), announce)
            self.assertIs(caught.exception, read_error or close_error or publication_error)
            self.assertEqual(len(descriptors), 1)
            self.assertEqual(closes, descriptors, "close was replayed")
            self.assertEqual(reads, [b"original"])
            self.assertEqual(announcements, [{"opened": str(target)}])
            self.assertFalse((root / "handle-result.json").exists())
            _assert_fd_closed(self, descriptors[0])
        finally:
            _close_remaining_fds(descriptors, close_fn=real_close)
        if broken_diagnostics:
            output.write.assert_called_once()
            return None
        encoded = output.getvalue()
        self.assertLessEqual(len(encoded), 4097)
        self.assertEqual(len(encoded.splitlines()), 1)
        evidence = json.loads(encoded)
        self.assertEqual(evidence["allocation"], "a" * 32)
        self.assertEqual(evidence["holder"], relay.birth(os.getpid()))
        self.assertEqual(evidence["parent"], relay.birth(os.getppid()))
        self.assertEqual(evidence["kind"], "sshfs_handle_failure")
        self.assertNotIn(str(target), encoded)
        return evidence

    def test_read_error_stays_primary_when_single_close_also_fails(self):
        value = self.failed_handle(read_error=OSError(errno.EIO, "read failed"),
                                   close_error=OSError(errno.ENOTCONN, "close failed"))
        self.assertEqual(value["primary"], {"phase": "read", "error": "OSError", "errno": errno.EIO})
        self.assertEqual(value["read"], {"errno": errno.EIO})
        self.assertEqual(value["close"], {"error": "OSError", "errno": errno.ENOTCONN})
        self.assertEqual(value["publication"], "not_attempted")

    def test_read_error_and_returned_close_survive_failed_publication(self):
        value = self.failed_handle(read_error=OSError(errno.EIO, "read failed"),
                                   publication_error=OSError(errno.ENOSPC, "publish failed"))
        self.assertEqual(value["primary"]["phase"], "read")
        self.assertEqual(value["primary"]["errno"], errno.EIO)
        self.assertEqual(value["read"], {"errno": errno.EIO})
        self.assertEqual(value["close"], "returned")
        self.assertEqual(value["publication"]["errno"], errno.ENOSPC)

    def test_successful_old_read_is_retained_when_close_fails(self):
        value = self.failed_handle(close_error=OSError(errno.ENOTCONN, "close failed"))
        self.assertEqual(value["primary"]["phase"], "close")
        self.assertEqual(value["read"], {"bytes": "original"})
        self.assertEqual(value["close"]["errno"], errno.ENOTCONN)

    def test_successful_old_read_is_retained_when_publication_fails(self):
        value = self.failed_handle(publication_error=OSError(errno.ENOSPC, "publish failed"))
        self.assertEqual(value["primary"]["phase"], "publish")
        self.assertEqual(value["read"], {"bytes": "original"})
        self.assertEqual(value["close"], "returned")
        self.assertEqual(value["publication"]["errno"], errno.ENOSPC)

    def test_failed_diagnostics_cannot_mask_the_first_read_error(self):
        self.failed_handle(read_error=OSError(errno.EIO, "read failed"),
                           close_error=OSError(errno.ENOTCONN, "close failed"), broken_diagnostics=True)

    def test_read_error_with_successful_close_keeps_the_original_result_protocol(self):
        root, target = self._prepare_held_target()
        observed, announcements = [], []
        real_read = os.pread

        def failed_read(descriptor, size, offset):
            self.assertEqual(real_read(descriptor, size, offset), b"original")
            observed.append(descriptor)
            raise OSError(errno.EIO, "controlled remote read failure")

        output = io.StringIO()
        with mock.patch.object(relay.os, "pread", side_effect=failed_read), \
             mock.patch.object(relay.sys, "stderr", output):
            relay.hold_handle(root, str(target), announcements.append)
        self.assertEqual(announcements, [{"opened": str(target)},
                         {"closed": str(target), "result": {"errno": errno.EIO}}])
        self.assertEqual(json.loads((root / "handle-result.json").read_text()), {"errno": errno.EIO})
        self.assertEqual(output.getvalue(), "")
        _assert_fd_closed(self, observed[0])

    def eio_close(self, *, read_fails=True, close_retires=True, check_error=None):
        root, target = self._prepare_held_target()
        identity = target.stat()
        announcements, descriptors, closes, checks = [], [], [], []
        real_open, real_close, real_read, real_stat = os.open, os.close, os.pread, os.fstat
        read_error = OSError(errno.EIO, "controlled remote read failure")

        def opened(path, flags):
            descriptor = real_open(path, flags)
            descriptors.append(descriptor)
            return descriptor

        def read(descriptor, size, offset):
            self.assertEqual(real_read(descriptor, size, offset), b"original")
            if read_fails:
                raise read_error
            return b"original"

        def close(descriptor):
            closes.append(descriptor)
            if close_retires:
                real_close(descriptor)
            raise OSError(errno.EIO, "controlled close failure")

        def checked(descriptor):
            if closes:
                checks.append(descriptor)
                self.assertFalse((root / "handle-result.json").exists(), "publication preceded FD proof")
                if check_error is not None:
                    raise check_error
            return real_stat(descriptor)

        output = io.StringIO()
        try:
            with mock.patch.object(relay.os, "open", side_effect=opened), \
                 mock.patch.object(relay.os, "pread", side_effect=read), \
                 mock.patch.object(relay.os, "close", side_effect=close), \
                 mock.patch.object(relay.os, "fstat", side_effect=checked), \
                 mock.patch.object(relay.sys, "stderr", output):
                if close_retires and check_error is None:
                    relay.hold_handle(root, str(target), announcements.append)
                else:
                    with self.assertRaises(OSError) as caught:
                        relay.hold_handle(root, str(target), announcements.append)
                    self.assertIs(caught.exception, read_error)
            self.assertEqual(closes, descriptors)
            self.assertEqual(checks, descriptors, "the exact held descriptor was not checked once")
            evidence = json.loads(output.getvalue())
            self.assertEqual(evidence["descriptor"], {"device": identity.st_dev, "inode": identity.st_ino})
            result_path = root / "handle-result.json"
            if close_retires and check_error is None:
                expected = {"errno": errno.EIO} if read_fails else {"bytes": "original"}
                self.assertEqual(json.loads(result_path.read_text()), expected)
                self.assertEqual(announcements, [{"opened": str(target)},
                                 {"closed": str(target), "result": expected}])
                self.assertIsNone(evidence["primary"])
                self.assertEqual(evidence["close_check"], "absent")
                self.assertEqual(evidence["close"]["errno"], errno.EIO)
            else:
                self.assertFalse(result_path.exists())
                self.assertEqual(announcements, [{"opened": str(target)}])
                self.assertEqual(evidence["primary"]["phase"], "read")
                self.assertEqual(evidence["primary"]["errno"], errno.EIO)
            return evidence
        finally:
            # The test owns an intentionally still-open negative fixture
            # independently of the production helper's refused retirement.
            _close_remaining_fds(descriptors, stat_fn=real_stat, close_fn=real_close)

    def test_close_eio_requires_actual_same_descriptor_absence_before_invalidated_result(self):
        self.eio_close()

    def test_close_eio_with_live_descriptor_does_not_publish_or_retry_close(self):
        evidence = self.eio_close(close_retires=False)
        self.assertEqual(evidence["close_check"], "present")

    def test_close_eio_with_unavailable_descriptor_observation_remains_unresolved(self):
        evidence = self.eio_close(check_error=OSError(errno.EACCES, "controlled observation failure"))
        self.assertEqual(evidence["close_check"]["errno"], errno.EACCES)

    def test_successful_old_read_stays_bytes_after_proved_eio_close(self):
        evidence = self.eio_close(read_fails=False)
        self.assertEqual(evidence["read"], {"bytes": "original"})

import argparse
import contextlib
import importlib.util
import os
import signal
import socket
import stat
import subprocess
import tempfile
import threading
import unittest
import select
import sys
import uuid
from pathlib import Path
import atomic_file
from directory_watch import await_exit, wait_until
from host_pressure import dilated
from vm_acceptance.operation import Deadline


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/artifact-handoff.py"
SPEC = importlib.util.spec_from_file_location("seeddesk_artifact_handoff", SCRIPT)
HANDOFF = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(HANDOFF)


class ArtifactHandoffTests(unittest.TestCase):
    ARTIFACT_NAMES = (
        "seeddesk",
        "seeddeskctl",
        "seeddesk-desktop",
        "seeddesk-mutator",
        "seeddesk-merge-manager",
        "future-application",
        "another-output",
    )

    def release_tree(self, root: Path) -> Path:
        release = root / "release"
        release.mkdir()
        for name in self.ARTIFACT_NAMES:
            path = release / name
            atomic_file.write_bytes(path, (name + "-exact-bytes").encode("ascii"))
            path.chmod(0o500)
        atomic_file.write_text(release / "seeddesk-desktop.d", "not executable\n")
        (release / "deps").mkdir()
        return release

    @contextlib.contextmanager
    def owned_process(self, command, **kwargs):
        process = subprocess.Popen(command, **kwargs)
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=dilated(30))
                except subprocess.TimeoutExpired:
                    process.kill()
            process.wait(timeout=dilated(30))

    def server_command(self, address, credential, release, quarantine):
        return [sys.executable, str(SCRIPT), 'server', '--socket', address,
                '--credential', credential, '--expected-uid', str(os.geteuid()),
                '--source-directory', str(release), '--destination-directory', str(quarantine)]

    def test_a_ready_descriptor_hears_the_server_listen_and_then_its_end(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            release = self.release_tree(root)
            quarantine = root / 'quarantine'
            quarantine.mkdir()
            credential = uuid.uuid4().hex
            address = '@seeddesk-artifact-test-' + uuid.uuid4().hex
            heard, said = os.pipe()
            try:
                with self.owned_process(self.server_command(address, credential, release, quarantine)
                                        + ['--ready-fd', str(said)], pass_fds=(said,)) as server:
                    os.close(said)
                    said = None
                    deadline = Deadline.after(30)
                    message = bytearray()
                    while True:
                        deadline.check('waiting for the artifact server readiness descriptor')
                        self.assertTrue(select.select([heard], [], [], deadline.remaining)[0],
                                        'artifact server readiness hung')
                        block = os.read(heard, 4096)
                        if not block:
                            break
                        message.extend(block)
                    self.assertEqual(message, b'ready\n')
                    HANDOFF.request(argparse.Namespace(socket=address, credential=credential))
                    self.assertEqual(server.wait(timeout=deadline.remaining), 0)
            finally:
                os.close(heard)
                if said is not None:
                    os.close(said)

    def test_one_shot_server_freezes_all_release_artifacts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            release = self.release_tree(root)
            quarantine = root / 'quarantine'
            quarantine.mkdir()
            credential = uuid.uuid4().hex
            address = '@seeddesk-artifact-test-' + uuid.uuid4().hex
            ready = root / 'ready'
            with self.owned_process(self.server_command(address, credential, release, quarantine)
                                    + ['--ready-file', str(ready)]) as server:
                deadline = Deadline.after(30)
                wait_until(lambda: ready.exists() or server.poll() is not None,
                           watching=(root,), exits=(server.pid,), seconds=deadline.remaining,
                           what='artifact server readiness')
                self.assertTrue(ready.exists(), 'artifact server exited before readiness')
                HANDOFF.request(argparse.Namespace(socket=address, credential=credential))
                self.assertEqual(server.wait(timeout=deadline.remaining), 0)
            for name in self.ARTIFACT_NAMES:
                frozen = quarantine / name
                self.assertEqual(frozen.read_bytes(), (name + '-exact-bytes').encode())
                self.assertTrue(stat.S_ISREG(frozen.stat().st_mode))
                self.assertEqual(stat.S_IMODE(frozen.stat().st_mode), 0o555)
            self.assertEqual(sorted(path.name for path in quarantine.iterdir()), sorted(self.ARTIFACT_NAMES))

    def test_freeze_takes_executable_regular_outputs_without_following_links(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            release = self.release_tree(root)
            quarantine = root / "quarantine"
            quarantine.mkdir()
            linked = release / "linked-output"
            linked.symlink_to(release / self.ARTIFACT_NAMES[0])
            HANDOFF.freeze_release(release, quarantine)
            self.assertFalse((quarantine / linked.name).exists())
            self.assertFalse((quarantine / "seeddesk-desktop.d").exists())
            self.assertFalse((quarantine / "deps").exists())

    def test_client_keeps_one_release_directory_descriptor_alive(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            release = self.release_tree(root)
            descriptor = os.open(release, os.O_RDONLY | os.O_DIRECTORY)
            credential = uuid.uuid4().hex
            address = "@seeddesk-artifact-directory-test-" + uuid.uuid4().hex
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(HANDOFF.socket_address(address))
            listener.listen(1)

            helper = """import array, importlib.util, socket, sys
spec = importlib.util.spec_from_file_location('handoff', sys.argv[1])
handoff = importlib.util.module_from_spec(spec)
spec.loader.exec_module(handoff)
listener = socket.socket(fileno=int(sys.argv[2]))
connection, _ = listener.accept()
with connection:
    handoff.receive_bounded(connection)
    connection.sendmsg([b'bundle\\n'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [int(sys.argv[3])]))])
listener.close()
"""
            keeper = None
            try:
                with self.owned_process([sys.executable, '-c', helper, str(SCRIPT),
                                         str(listener.fileno()), str(descriptor)],
                                        pass_fds=(listener.fileno(), descriptor)) as server:
                    deadline = Deadline.after(30)
                    output = subprocess.run(
                        [sys.executable, str(SCRIPT), 'client', '--socket', address,
                         '--credential', credential], check=True, text=True, capture_output=True,
                        timeout=deadline.remaining)
                    protocol, path = output.stdout.splitlines()
                    keeper = int(path.split('/')[2])
                    self.assertEqual(server.wait(timeout=deadline.remaining), 0)
                    self.assertEqual(protocol, 'bundle-v2')
                    self.assertEqual((Path(path) / 'future-application').read_bytes(),
                                     b'future-application-exact-bytes')
            finally:
                listener.close()
                os.close(descriptor)
                if keeper is not None:
                    os.kill(keeper, signal.SIGTERM)
                    self.assertTrue(await_exit(keeper, seconds=dilated(30)))

    def test_a_gate_that_built_no_runtime_says_so_and_waits_for_the_acknowledgement(self):
        def answered(reply: bytes) -> tuple[subprocess.CompletedProcess, bytes]:
            credential = uuid.uuid4().hex
            address = "@seeddesk-artifact-deferred-test-" + uuid.uuid4().hex
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(HANDOFF.socket_address(address))
            listener.listen(1)
            received: list[bytes] = []

            def serve() -> None:
                connection, _ = listener.accept()
                with connection:
                    received.append(HANDOFF.receive_bounded(connection))
                    if reply:
                        connection.sendall(reply)

            server = threading.Thread(target=serve, daemon=True)
            server.start()
            try:
                result = subprocess.run(
                    [sys.executable, str(SCRIPT), 'client', '--socket', address, '--credential', credential,
                     '--deferred'], text=True, capture_output=True, timeout=dilated(60))
                server.join(timeout=dilated(30))
                self.assertFalse(server.is_alive())
            finally:
                listener.close()
            self.assertEqual(received, [HANDOFF.PROTOCOL_MAGIC + b" " + credential.encode() + b" deferred\n"])
            return result, received[0]

        result, _ = answered(b"deferred\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "", "a deferred runtime hands no descriptor over")
        # A caller that does not know the request answers nothing: the gate
        # fails rather than pass with no runtime its caller expected.
        result, _ = answered(b"")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not acknowledge the deferred runtime", result.stderr)

    def test_artifact_size_sanity_bound_matches_generation_bound_and_refusal_flushes_stderr(self):
        self.assertEqual(HANDOFF.MAX_ARTIFACT_BYTES, 16 * 1024 * 1024 * 1024)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            release = self.release_tree(root)
            quarantine = root / "quarantine"
            quarantine.mkdir()
            saved = HANDOFF.MAX_ARTIFACT_BYTES
            HANDOFF.MAX_ARTIFACT_BYTES = 8
            try:
                with self.assertRaisesRegex(RuntimeError, r"exceeds 8 bytes"):
                    HANDOFF.freeze_release(release, quarantine)
            finally:
                HANDOFF.MAX_ARTIFACT_BYTES = saved

            # Verify the server flushes its failure to stderr before the client
            # observes EOF on the handoff socket.
            credential = uuid.uuid4().hex
            address = "@seeddesk-artifact-fail-test-" + uuid.uuid4().hex
            ready = root / "ready"
            nonempty = root / "nonempty-quarantine"
            nonempty.mkdir()
            atomic_file.write_text(nonempty / "existing", "occupied\n")
            with self.owned_process(
                self.server_command(address, credential, release, nonempty)
                + ["--ready-file", str(ready)],
                stderr=subprocess.PIPE,
                text=True,
            ) as server:
                deadline = Deadline.after(30)
                wait_until(lambda: ready.exists() or server.poll() is not None,
                           watching=(root,), exits=(server.pid,), seconds=deadline.remaining,
                           what="artifact server readiness")
                self.assertTrue(ready.exists())
                with self.assertRaisesRegex(RuntimeError, "did not acknowledge the snapshot"):
                    HANDOFF.request(argparse.Namespace(socket=address, credential=credential))
                _stdout, stderr = server.communicate(timeout=deadline.remaining)
                self.assertNotEqual(server.returncode, 0)
                self.assertIn("artifact quarantine must start empty", stderr)
